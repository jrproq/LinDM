use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use gtk4::gdk;
use gtk4::gio::{self, ApplicationFlags, ApplicationHoldGuard};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CallbackAction, CheckButton,
    CssProvider, DrawingArea, Entry, EventControllerKey, GestureClick, Grid, HeaderBar, Label,
    ListBox, ListBoxRow, Orientation, PolicyType, PopoverMenu, ProgressBar, PropagationPhase,
    Revealer, RevealerTransitionType, ScrolledWindow, SearchEntry, SelectionMode, Separator,
    Shortcut, ShortcutController, ShortcutScope, ShortcutTrigger, SizeGroup, SizeGroupMode,
    ToggleButton, Window, WindowGroup,
};
pub use lindm_client::{
    apply_never_show_completion_dialog, clipboard_download_url, format_pairing_banner_label,
    persist_disable_completion_dialog, PairingQueue,
};
use lindm_client::{
    format_bytes, format_bytes_precise, format_eta, format_eta_verbose, format_exact_bytes,
    format_progress_window_title, format_speed_precise, format_status_label, segment_fraction,
    CreateDownloadRequest, DaemonClient, DaemonEndpoint, DaemonEvent, DownloadItem,
    DownloadTableModel, DownloadView, PairingRequest,
};
use lindm_core::{validate_download_url, PersistedStatus, SegmentSnapshot, Settings};
use tokio::sync::{mpsc, watch};

use crate::settings_dialog::{open_settings_dialog, SettingsTab};
use crate::tray::{
    open_http_url, open_with_default_app, send_completion_notification, spawn_tray, LindmTray,
    TrayCommand,
};

const APP_ID: &str = "io.github.lindm.ui";
const PAIRING_APPROVE_DELAY: Duration = Duration::from_millis(500);
const PAIRING_BANNER_TTL: Duration = Duration::from_secs(120);
const LINUX_UPDATE_COMMAND: &str =
    "curl -fsSL https://raw.githubusercontent.com/jrproq/LinDM/main/install.sh | bash";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SelectionSummary {
    pub total: usize,
    pub pausable: usize,
    pub resumable: usize,
    pub completed: usize,
    pub completed_present: usize,
    pub single_openable: bool,
    pub single_redownloadable: bool,
}

impl SelectionSummary {
    pub fn from_views(views: &[&DownloadView]) -> Self {
        let mut s = Self {
            total: views.len(),
            ..Self::default()
        };
        for v in views {
            match v.item.status {
                PersistedStatus::Downloading | PersistedStatus::Queued => s.pausable += 1,
                PersistedStatus::Paused | PersistedStatus::Failed => s.resumable += 1,
                PersistedStatus::Completed => {
                    s.completed += 1;
                    if !v.item.file_missing {
                        s.completed_present += 1;
                    }
                }
            }
        }
        s.single_openable = s.total == 1 && s.completed_present == 1;
        s.single_redownloadable = s.total == 1 && s.completed == 1;
        s
    }
}

pub fn snapshot_completed_ids(views: &[&DownloadView]) -> HashSet<String> {
    views
        .iter()
        .filter(|v| v.item.status == PersistedStatus::Completed && !v.item.file_missing)
        .map(|v| v.item.id.clone())
        .collect()
}

pub fn isolate_window_in_group(win: &Window) -> WindowGroup {
    let group = WindowGroup::new();
    group.add_window(win);
    group
}

pub fn detect_newly_started_ids(
    was_initialized: bool,
    prev_ids: &HashSet<String>,
    incoming: &[DownloadItem],
) -> Vec<String> {
    if !was_initialized {
        return Vec::new();
    }
    incoming
        .iter()
        .filter(|item| {
            !prev_ids.contains(&item.id)
                && matches!(
                    item.status,
                    PersistedStatus::Downloading | PersistedStatus::Queued
                )
        })
        .map(|item| item.id.clone())
        .collect()
}

// Unhides, unminimizes, and re-presents once mapped so X11/Wayland WMs raise
// newly spawned or background windows over a foreground browser.
fn bring_window_to_front(win: &impl IsA<Window>) {
    let win: &Window = win.upcast_ref();
    win.set_visible(true);
    win.unminimize();
    win.present();
    let win_idle = win.clone();
    glib::idle_add_local_once(move || {
        if win_idle.is_visible() {
            win_idle.unminimize();
            win_idle.present();
        }
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoveMode {
    RemoveFromList,
    DeleteFileKeepHistory,
    RemoveAndDeleteFile,
}

pub fn should_delete_file_for(
    id: &str,
    delete_disk: bool,
    completed_snapshot: &HashSet<String>,
) -> bool {
    delete_disk && completed_snapshot.contains(id)
}

pub(crate) fn attach_escape_close(dialog: &Window) {
    let sc = ShortcutController::new();
    sc.set_scope(ShortcutScope::Local);
    let dlg = dialog.clone();
    sc.add_shortcut(Shortcut::new(
        ShortcutTrigger::parse_string("Escape"),
        Some(CallbackAction::new(move |_, _| {
            dlg.close();
            glib::Propagation::Stop
        })),
    ));
    dialog.add_controller(sc);
}

fn is_editable_focused(window: &ApplicationWindow) -> bool {
    GtkWindowExt::focus(window).is_some_and(|w| w.is::<gtk4::Editable>())
}

fn matches_filter(view: &DownloadView, query_lower: &str) -> bool {
    query_lower.is_empty()
        || view.item.filename.to_lowercase().contains(query_lower)
        || view.item.url.to_lowercase().contains(query_lower)
}

fn count_label(base: &str, count: usize, total: usize) -> String {
    if total > 1 && count > 0 {
        format!("{base} ({count})")
    } else {
        base.to_string()
    }
}

fn format_batch_status(verb: &str, ok: usize, failed: usize, suffix: &str) -> String {
    let noun = if ok == 1 { "download" } else { "downloads" };
    match (ok, failed) {
        (0, f) => format!("{verb} failed ({f} failed)"),
        (n, 0) => format!("{verb} {n} {noun}{suffix}"),
        (n, f) => format!("{verb} {n} {noun}{suffix} ({f} failed)"),
    }
}

const COMPACT_CSS: &str = r#"
.lindm-search-bar {
    padding: 6px 10px;
    border-bottom: 1px solid @borders;
}
.lindm-table-header {
    padding: 6px 10px;
    border-bottom: 1px solid @borders;
    background-color: alpha(currentColor, 0.04);
    font-weight: 600;
    font-size: 0.9em;
}
.lindm-row {
    padding: 5px 10px;
    border-bottom: 1px solid alpha(@borders, 0.5);
}
.lindm-numeric {
    font-variant-numeric: tabular-nums;
}
.lindm-progress trough,
.lindm-progress progress {
    min-height: 6px;
    border-radius: 3px;
}
.lindm-seg-progress trough,
.lindm-seg-progress progress {
    min-height: 8px;
    border-radius: 3px;
}
.lindm-drawer {
    background-color: alpha(currentColor, 0.03);
    border-top: 1px solid @borders;
    padding: 8px 12px;
}
.lindm-status-bar {
    padding: 4px 10px;
    border-top: 1px solid @borders;
    font-size: 0.85em;
}
.lindm-pair-bar {
    padding: 8px 12px;
    border-bottom: 1px solid @borders;
    background-color: alpha(@accent_bg_color, 0.12);
}
.lindm-update-bar {
    padding: 8px 12px;
    border-bottom: 1px solid @borders;
    background-color: alpha(@accent_bg_color, 0.08);
}
.lindm-pair-code {
    font-family: monospace;
    font-weight: 700;
    font-variant-numeric: tabular-nums;
    letter-spacing: 0.08em;
}
.lindm-kv-key {
    font-weight: 600;
}
.lindm-mono {
    font-family: monospace;
    font-variant-numeric: tabular-nums;
}
.lindm-prop-title {
    font-weight: 700;
    font-size: 1.05em;
}
"#;

pub fn run_ui(endpoint: DaemonEndpoint, non_unique: bool) -> anyhow::Result<i32> {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?,
    );

    let flags = if non_unique {
        ApplicationFlags::NON_UNIQUE
    } else {
        ApplicationFlags::FLAGS_NONE
    };
    let app = Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();

    let state_slot: Rc<RefCell<Option<Rc<UiController>>>> = Rc::new(RefCell::new(None));
    let state_activate = state_slot.clone();
    let rt_activate = rt.clone();

    app.connect_activate(move |gtk_app| {
        if let Some(existing) = state_activate.borrow().as_ref() {
            bring_window_to_front(&existing.window);
            return;
        }

        install_css();
        let controller = UiController::new(gtk_app, endpoint.clone(), rt_activate.clone());
        controller.start_backend();
        controller.window.present();
        *state_activate.borrow_mut() = Some(controller);
    });

    let exit_code = app.run_with_args::<&str>(&[]);
    Ok(exit_code.into())
}

fn install_css() {
    let provider = CssProvider::new();
    provider.load_from_data(COMPACT_CSS);
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

struct ColumnGroups {
    size: SizeGroup,
    progress: SizeGroup,
    speed: SizeGroup,
    eta: SizeGroup,
    connections: SizeGroup,
}

impl ColumnGroups {
    fn new() -> Self {
        Self {
            size: SizeGroup::new(SizeGroupMode::Horizontal),
            progress: SizeGroup::new(SizeGroupMode::Horizontal),
            speed: SizeGroup::new(SizeGroupMode::Horizontal),
            eta: SizeGroup::new(SizeGroupMode::Horizontal),
            connections: SizeGroup::new(SizeGroupMode::Horizontal),
        }
    }
}

struct DownloadRowWidgets {
    row: ListBoxRow,
    filename: Label,
    size: Label,
    progress_bar: ProgressBar,
    status: Label,
    speed: Label,
    eta: Label,
    connections: Label,
    last_filename: RefCell<String>,
    last_dest_path: RefCell<PathBuf>,
    last_error_tip: RefCell<Option<String>>,
}

struct SegmentRowWidgets {
    container: GtkBox,
    id_label: Label,
    range_label: Label,
    progress_bar: ProgressBar,
    detail_label: Label,
}

#[derive(Clone)]
struct ProgressWindowState {
    window: Window,
    _window_group: WindowGroup,
    url_label: Label,
    status_label: Label,
    size_label: Label,
    downloaded_label: Label,
    speed_label: Label,
    eta_label: Label,
    resumable_label: Label,
    progress_bar: ProgressBar,
    segments_label: Label,
    segment_strip: DrawingArea,
    segments_data: Rc<RefCell<(Vec<SegmentSnapshot>, Option<u64>)>>,
    pause_resume_btn: Button,
    current_status: Rc<Cell<PersistedStatus>>,
}

struct UiController {
    app: Application,
    hold_guard: RefCell<Option<ApplicationHoldGuard>>,
    window: ApplicationWindow,
    endpoint: DaemonEndpoint,
    rt: Arc<tokio::runtime::Runtime>,
    client: RefCell<Option<DaemonClient>>,
    tray_handle: RefCell<Option<ksni::Handle<LindmTray>>>,
    tray_active_tx: RefCell<Option<watch::Sender<usize>>>,
    refresh_in_flight: Cell<bool>,
    model: RefCell<DownloadTableModel>,
    settings: RefCell<Settings>,
    selected_ids: RefCell<Vec<String>>,

    search_revealer: Revealer,
    search_entry: SearchEntry,
    cols: ColumnGroups,
    list_box: ListBox,
    empty_label: Label,
    row_widgets: RefCell<HashMap<String, DownloadRowWidgets>>,

    add_btn: Button,
    pause_btn: Button,
    resume_btn: Button,
    delete_btn: Button,
    details_btn: ToggleButton,
    settings_btn: Button,
    about_btn: Button,

    drawer_revealer: Revealer,
    drawer_title: Label,
    drawer_subtitle: Label,
    segment_box: GtkBox,
    segment_rows: RefCell<Vec<SegmentRowWidgets>>,

    pair_revealer: Revealer,
    pair_label: Label,
    pair_code_label: Label,
    pair_approve_btn: Button,
    pair_deny_btn: Button,
    pairing_queue: RefCell<PairingQueue>,
    pairing_in_flight: Cell<bool>,
    pairing_delay_source: RefCell<Option<glib::SourceId>>,
    pairing_expiry_source: RefCell<Option<glib::SourceId>>,

    update_revealer: Revealer,
    update_label: Label,
    update_copy_btn: Button,
    update_release_btn: Button,
    update_dismiss_btn: Button,
    pending_update: RefCell<Option<(String, String)>>,
    startup_update_checked: Cell<bool>,

    status_label: Label,
    connection_label: Label,
    progress_windows: RefCell<HashMap<String, ProgressWindowState>>,
    settings_dialog: RefCell<Option<(Window, gtk4::Notebook)>>,
    add_url_dialog: RefCell<Option<Window>>,
    delete_dialog: RefCell<Option<Window>>,
    properties_dialog: RefCell<Option<Window>>,
}

impl UiController {
    fn new(
        app: &Application,
        endpoint: DaemonEndpoint,
        rt: Arc<tokio::runtime::Runtime>,
    ) -> Rc<Self> {
        let window = ApplicationWindow::builder()
            .application(app)
            .title("lindm")
            .default_width(880)
            .default_height(520)
            .build();

        let header = HeaderBar::new();
        header.set_show_title_buttons(true);

        let add_btn = Button::with_label("Add URL");
        add_btn.add_css_class("suggested-action");
        let pause_btn = Button::with_label("Pause");
        let resume_btn = Button::with_label("Resume");
        let delete_btn = Button::with_label("Delete");
        delete_btn.add_css_class("destructive-action");

        pause_btn.set_sensitive(false);
        resume_btn.set_sensitive(false);
        delete_btn.set_sensitive(false);

        let left_tools = GtkBox::new(Orientation::Horizontal, 6);
        left_tools.append(&add_btn);
        left_tools.append(&pause_btn);
        left_tools.append(&resume_btn);
        left_tools.append(&delete_btn);
        header.pack_start(&left_tools);

        let details_btn = ToggleButton::with_label("Segments");
        let settings_btn = Button::with_label("Settings");
        let about_btn = Button::with_label("About");
        let right_tools = GtkBox::new(Orientation::Horizontal, 6);
        right_tools.append(&details_btn);
        right_tools.append(&settings_btn);
        right_tools.append(&about_btn);
        header.pack_end(&right_tools);

        window.set_titlebar(Some(&header));

        let root = GtkBox::new(Orientation::Vertical, 0);

        let pair_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(150)
            .reveal_child(false)
            .build();

        let pair_bar = GtkBox::new(Orientation::Horizontal, 10);
        pair_bar.add_css_class("lindm-pair-bar");

        let pair_label = Label::new(None);
        pair_label.set_halign(Align::Start);
        pair_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        let pair_code_label = Label::new(None);
        pair_code_label.add_css_class("lindm-pair-code");
        pair_code_label.set_hexpand(true);
        pair_code_label.set_halign(Align::Start);

        let pair_deny_btn = Button::with_label("Deny");
        let pair_approve_btn = Button::with_label("Approve");
        pair_approve_btn.add_css_class("suggested-action");

        pair_bar.append(&pair_label);
        pair_bar.append(&pair_code_label);
        pair_bar.append(&pair_deny_btn);
        pair_bar.append(&pair_approve_btn);
        pair_revealer.set_child(Some(&pair_bar));
        root.append(&pair_revealer);

        let update_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(150)
            .reveal_child(false)
            .build();

        let update_bar = GtkBox::new(Orientation::Horizontal, 8);
        update_bar.add_css_class("lindm-update-bar");

        let update_label = Label::new(None);
        update_label.set_halign(Align::Start);
        update_label.set_hexpand(true);
        update_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        let update_copy_btn = Button::with_label("Copy Update Command");
        update_copy_btn.add_css_class("suggested-action");
        let update_release_btn = Button::with_label("Release Notes");
        let update_dismiss_btn = Button::with_label("Dismiss");
        update_dismiss_btn.add_css_class("flat");

        update_bar.append(&update_label);
        update_bar.append(&update_copy_btn);
        update_bar.append(&update_release_btn);
        update_bar.append(&update_dismiss_btn);
        update_revealer.set_child(Some(&update_bar));
        root.append(&update_revealer);

        let search_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(120)
            .reveal_child(false)
            .build();
        let search_bar = GtkBox::new(Orientation::Horizontal, 6);
        search_bar.add_css_class("lindm-search-bar");
        let search_entry = SearchEntry::builder()
            .placeholder_text("Filter by filename or URL…")
            .hexpand(true)
            .build();
        search_bar.append(&search_entry);
        search_revealer.set_child(Some(&search_bar));
        root.append(&search_revealer);

        let cols = ColumnGroups::new();
        let table_header = build_table_header(&cols);
        root.append(&table_header);

        let list_box = ListBox::new();
        list_box.set_selection_mode(SelectionMode::Multiple);
        list_box.set_activate_on_single_click(false);

        let empty_label = Label::new(Some(
            "No downloads yet. Click \"Add URL\" to start a download.",
        ));
        empty_label.add_css_class("dim-label");
        empty_label.set_margin_top(28);
        empty_label.set_margin_bottom(28);
        list_box.set_placeholder(Some(&empty_label));

        let table_scroller = ScrolledWindow::builder()
            .vexpand(true)
            .hexpand(true)
            .hscrollbar_policy(PolicyType::Never)
            .child(&list_box)
            .build();
        root.append(&table_scroller);

        let drawer_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideUp)
            .transition_duration(150)
            .reveal_child(false)
            .build();

        let drawer_box = GtkBox::new(Orientation::Vertical, 6);
        drawer_box.add_css_class("lindm-drawer");

        let drawer_head = GtkBox::new(Orientation::Horizontal, 8);
        let drawer_title = Label::new(Some("Connection Segments"));
        drawer_title.set_halign(Align::Start);
        drawer_title.set_hexpand(true);
        drawer_title.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);

        let drawer_close = Button::with_label("Hide");
        drawer_close.add_css_class("flat");
        drawer_head.append(&drawer_title);
        drawer_head.append(&drawer_close);
        drawer_box.append(&drawer_head);

        let drawer_subtitle = Label::new(Some("Select a download to see active connections."));
        drawer_subtitle.set_halign(Align::Start);
        drawer_subtitle.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        drawer_subtitle.add_css_class("dim-label");
        drawer_box.append(&drawer_subtitle);

        let segment_box = GtkBox::new(Orientation::Vertical, 5);
        let seg_scroller = ScrolledWindow::builder()
            .min_content_height(130)
            .max_content_height(210)
            .hscrollbar_policy(PolicyType::Never)
            .child(&segment_box)
            .build();
        drawer_box.append(&seg_scroller);

        drawer_revealer.set_child(Some(&drawer_box));
        root.append(&drawer_revealer);

        let status_bar = GtkBox::new(Orientation::Horizontal, 8);
        status_bar.add_css_class("lindm-status-bar");
        let status_label = Label::new(Some("Connecting to LinDM…"));
        status_label.set_halign(Align::Start);
        status_label.set_hexpand(true);
        status_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        status_label.add_css_class("dim-label");

        let connection_label = Label::new(Some(&format!("127.0.0.1:{}", endpoint.port)));
        connection_label.add_css_class("dim-label");
        connection_label.add_css_class("lindm-numeric");

        status_bar.append(&status_label);
        status_bar.append(&connection_label);
        root.append(&status_bar);

        window.set_child(Some(&root));

        let (tray_active_tx, _tray_active_rx) = watch::channel(0usize);

        let controller = Rc::new(Self {
            app: app.clone(),
            hold_guard: RefCell::new(Some(app.hold())),
            window: window.clone(),
            endpoint,
            rt,
            client: RefCell::new(None),
            tray_handle: RefCell::new(None),
            tray_active_tx: RefCell::new(Some(tray_active_tx)),
            refresh_in_flight: Cell::new(false),
            model: RefCell::new(DownloadTableModel::default()),
            settings: RefCell::new(Settings::default()),
            selected_ids: RefCell::new(Vec::new()),
            search_revealer,
            search_entry,
            cols,
            list_box,
            empty_label,
            row_widgets: RefCell::new(HashMap::new()),
            add_btn,
            pause_btn,
            resume_btn,
            delete_btn,
            details_btn: details_btn.clone(),
            settings_btn,
            about_btn,
            drawer_revealer: drawer_revealer.clone(),
            drawer_title,
            drawer_subtitle,
            segment_box,
            segment_rows: RefCell::new(Vec::new()),
            pair_revealer,
            pair_label,
            pair_code_label,
            pair_approve_btn,
            pair_deny_btn,
            pairing_queue: RefCell::new(PairingQueue::default()),
            pairing_in_flight: Cell::new(false),
            pairing_delay_source: RefCell::new(None),
            pairing_expiry_source: RefCell::new(None),
            update_revealer,
            update_label,
            update_copy_btn,
            update_release_btn,
            update_dismiss_btn,
            pending_update: RefCell::new(None),
            startup_update_checked: Cell::new(false),
            status_label,
            connection_label,
            progress_windows: RefCell::new(HashMap::new()),
            settings_dialog: RefCell::new(None),
            add_url_dialog: RefCell::new(None),
            delete_dialog: RefCell::new(None),
            properties_dialog: RefCell::new(None),
        });

        controller.wire_signals(&drawer_close);
        controller
    }

    fn wire_signals(self: &Rc<Self>, drawer_close: &Button) {
        {
            let ctrl = self.clone();
            self.window.connect_close_request(move |win| {
                if ctrl.tray_handle.borrow().is_some() {
                    win.set_visible(false);
                    glib::Propagation::Stop
                } else {
                    let _ = ctrl.hold_guard.borrow_mut().take();
                    glib::Propagation::Proceed
                }
            });
        }

        {
            let ctrl = self.clone();
            self.list_box.connect_selected_rows_changed(move |lb| {
                let ids: Vec<String> = lb
                    .selected_rows()
                    .into_iter()
                    .filter_map(|r| {
                        let name = r.widget_name();
                        (!name.is_empty()).then(|| name.to_string())
                    })
                    .collect();
                *ctrl.selected_ids.borrow_mut() = ids;
                ctrl.refresh_toolbar_sensitivity();
                ctrl.refresh_drawer();
            });
        }

        {
            let ctrl = self.clone();
            self.list_box.connect_row_activated(move |_, row| {
                let id = row.widget_name().to_string();
                if !id.is_empty() {
                    ctrl.open_properties_dialog(&id);
                }
            });
        }

        {
            let ctrl = self.clone();
            self.search_entry
                .connect_search_changed(move |_| ctrl.apply_search_filter());
        }

        {
            let ctrl = self.clone();
            self.details_btn.connect_toggled(move |btn| {
                ctrl.drawer_revealer.set_reveal_child(btn.is_active());
                if btn.is_active() {
                    ctrl.refresh_drawer();
                }
            });
        }
        {
            let details_btn = self.details_btn.clone();
            drawer_close.connect_clicked(move |_| {
                details_btn.set_active(false);
            });
        }

        {
            let ctrl = self.clone();
            self.add_btn
                .connect_clicked(move |_| ctrl.open_add_url_dialog(None));
        }
        {
            let ctrl = self.clone();
            self.pause_btn
                .connect_clicked(move |_| ctrl.run_batch_action(true));
        }
        {
            let ctrl = self.clone();
            self.resume_btn
                .connect_clicked(move |_| ctrl.run_batch_action(false));
        }
        {
            let ctrl = self.clone();
            self.delete_btn.connect_clicked(move |_| {
                ctrl.open_delete_confirm_dialog(RemoveMode::RemoveFromList)
            });
        }
        {
            let ctrl = self.clone();
            self.settings_btn
                .connect_clicked(move |_| ctrl.open_settings_on_tab(SettingsTab::General));
        }
        {
            let ctrl = self.clone();
            self.about_btn
                .connect_clicked(move |_| ctrl.open_settings_on_tab(SettingsTab::About));
        }
        {
            let ctrl = self.clone();
            self.update_copy_btn.connect_clicked(move |btn| {
                if let Some(display) = gdk::Display::default() {
                    display.clipboard().set_text(LINUX_UPDATE_COMMAND);
                    btn.set_label("Copied");
                    ctrl.status_label
                        .set_text("Update command copied to clipboard");
                    let btn_reset = btn.clone();
                    glib::timeout_add_local_once(Duration::from_secs(2), move || {
                        btn_reset.set_label("Copy Update Command");
                    });
                }
            });
        }
        {
            let ctrl = self.clone();
            self.update_release_btn.connect_clicked(move |_| {
                if let Some((_, url)) = ctrl.pending_update.borrow().as_ref() {
                    open_external_url(url);
                }
            });
        }
        {
            let ctrl = self.clone();
            self.update_dismiss_btn
                .connect_clicked(move |_| ctrl.dismiss_update_banner());
        }
        {
            let ctrl = self.clone();
            self.pair_approve_btn
                .connect_clicked(move |_| ctrl.respond_to_pairing(true));
        }
        {
            let ctrl = self.clone();
            self.pair_deny_btn
                .connect_clicked(move |_| ctrl.respond_to_pairing(false));
        }

        self.wire_context_menu();
        self.wire_shortcuts();
    }

    fn wire_context_menu(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let add_act = |name: &str, f: fn(&Rc<Self>)| {
            let act = gio::SimpleAction::new(name, None);
            let ctrl = self.clone();
            act.connect_activate(move |_, _| f(&ctrl));
            group.add_action(&act);
            act
        };
        let act_pause = add_act("pause", |c| c.run_batch_action(true));
        let act_resume = add_act("resume", |c| c.run_batch_action(false));
        let act_open_file = add_act("open_file", |c| c.open_selected_path(false));
        let act_open_folder = add_act("open_folder", |c| c.open_selected_path(true));
        let act_copy_url = add_act("copy_url", |c| c.copy_selected_url());
        let act_redownload = add_act("redownload", |c| c.redownload_selected());
        let act_properties = add_act("properties", |c| c.open_selected_properties());
        let act_inspect = add_act("inspect_segments", |c| {
            c.details_btn.set_active(true);
            c.drawer_revealer.set_reveal_child(true);
            c.refresh_drawer();
        });
        let act_remove_list = add_act("remove_list", |c| {
            c.open_delete_confirm_dialog(RemoveMode::RemoveFromList)
        });
        let act_delete_file_only = add_act("delete_file_only", |c| {
            c.open_delete_confirm_dialog(RemoveMode::DeleteFileKeepHistory)
        });
        let act_remove_and_delete = add_act("remove_and_delete", |c| {
            c.open_delete_confirm_dialog(RemoveMode::RemoveAndDeleteFile)
        });
        self.list_box.insert_action_group("row", Some(&group));

        let menu = gio::Menu::new();
        for section in [
            &[("Pause", "row.pause"), ("Resume", "row.resume")][..],
            &[
                ("Open File", "row.open_file"),
                ("Open Folder", "row.open_folder"),
                ("Copy URL", "row.copy_url"),
                ("Redownload", "row.redownload"),
                ("Inspect Segments", "row.inspect_segments"),
                ("Properties", "row.properties"),
            ],
            &[
                ("Remove from list", "row.remove_list"),
                ("Delete file (keep in history)", "row.delete_file_only"),
                ("Remove from list & delete file", "row.remove_and_delete"),
            ],
        ] {
            let sub = gio::Menu::new();
            for &(label, action) in section {
                sub.append(Some(label), Some(action));
            }
            menu.append_section(None, &sub);
        }

        let popover = PopoverMenu::from_model(Some(&menu));
        popover.set_parent(&self.list_box);
        popover.set_has_arrow(false);
        let pop_destroy = popover.clone();
        self.list_box
            .connect_destroy(move |_| pop_destroy.unparent());

        let click = GestureClick::new();
        click.set_button(3);
        let ctrl = self.clone();
        click.connect_pressed(move |_, _, x, y| {
            let Some(row) = ctrl.list_box.row_at_y(y as i32) else {
                return;
            };
            if !row.is_selected() {
                ctrl.list_box.unselect_all();
                ctrl.list_box.select_row(Some(&row));
            }
            let s = ctrl.selection_summary();
            let single = s.total == 1;
            act_pause.set_enabled(s.pausable > 0);
            act_resume.set_enabled(s.resumable > 0);
            act_open_file.set_enabled(s.single_openable);
            act_open_folder.set_enabled(single);
            act_copy_url.set_enabled(single);
            act_redownload.set_enabled(s.single_redownloadable);
            act_inspect.set_enabled(single);
            act_properties.set_enabled(single);
            act_remove_list.set_enabled(s.total > 0);
            act_delete_file_only.set_enabled(s.completed_present > 0);
            act_remove_and_delete.set_enabled(s.completed_present > 0);
            popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.popup();
        });
        self.list_box.add_controller(click);
    }

    fn wire_shortcuts(self: &Rc<Self>) {
        let sc = ShortcutController::new();
        sc.set_scope(ShortcutScope::Local);
        sc.set_propagation_phase(PropagationPhase::Bubble);

        let add = |trigger: &str, skip_editable: bool, f: fn(&Rc<Self>)| {
            let ctrl = self.clone();
            sc.add_shortcut(Shortcut::new(
                ShortcutTrigger::parse_string(trigger),
                Some(CallbackAction::new(move |_, _| {
                    if skip_editable && is_editable_focused(&ctrl.window) {
                        return glib::Propagation::Proceed;
                    }
                    f(&ctrl);
                    glib::Propagation::Stop
                })),
            ));
        };

        add("<Control>n", false, |c| c.open_add_url_dialog(None));
        add("<Control>v", true, |c| c.paste_url_from_clipboard());
        add("<Control>f", false, |c| {
            c.search_revealer.set_reveal_child(true);
            c.search_entry.grab_focus();
        });
        add("<Control>a", true, |c| c.select_all_visible());
        add("<Control><Shift>a", true, |c| c.list_box.unselect_all());
        add("<Control>o", true, |c| {
            if c.selected_ids.borrow().len() == 1 {
                c.open_selected_path(true);
            }
        });
        add("Delete", true, |c| {
            if !c.selected_ids.borrow().is_empty() {
                c.open_delete_confirm_dialog(RemoveMode::RemoveFromList);
            }
        });
        add("<Shift>Delete", true, |c| {
            if !c.selected_ids.borrow().is_empty() {
                c.open_delete_confirm_dialog(RemoveMode::RemoveAndDeleteFile);
            }
        });
        add("<Control>comma", false, |c| c.open_settings());
        add("<Control>q", false, |c| c.quit_ui());

        let c = self.clone();
        sc.add_shortcut(Shortcut::new(
            ShortcutTrigger::parse_string("Escape"),
            Some(CallbackAction::new(move |_, _| {
                if c.search_revealer.reveals_child() {
                    c.search_entry.set_text("");
                    c.search_revealer.set_reveal_child(false);
                    c.list_box.grab_focus();
                } else if !c.selected_ids.borrow().is_empty() {
                    c.list_box.unselect_all();
                } else if c.details_btn.is_active() {
                    c.details_btn.set_active(false);
                } else {
                    return glib::Propagation::Proceed;
                }
                glib::Propagation::Stop
            })),
        ));
        self.window.add_controller(sc);

        let key_ctrl = EventControllerKey::new();
        key_ctrl.set_propagation_phase(PropagationPhase::Capture);
        let c = self.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            if key != gdk::Key::space
                || !mods.is_empty()
                || GtkWindowExt::focus(&c.window)
                    .is_some_and(|w| w.is::<gtk4::Editable>() || w.is::<Button>())
            {
                return glib::Propagation::Proceed;
            }
            let s = c.selection_summary();
            if s.pausable > 0 {
                c.run_batch_action(true);
            } else if s.resumable > 0 {
                c.run_batch_action(false);
            }
            glib::Propagation::Stop
        });
        self.list_box.add_controller(key_ctrl);
    }

    fn quit_ui(&self) {
        let _ = self.tray_active_tx.borrow_mut().take();
        if let Some(handle) = self.tray_handle.borrow_mut().take() {
            self.rt.spawn(async move {
                handle.shutdown().await;
            });
        }
        let _ = self.hold_guard.borrow_mut().take();
        self.app.quit();
    }

    fn paste_url_from_clipboard(self: &Rc<Self>) {
        let Some(display) = gdk::Display::default() else {
            return;
        };
        let ctrl = self.clone();
        display
            .clipboard()
            .read_text_async(gio::Cancellable::NONE, move |res| {
                if let Ok(Some(text)) = res {
                    if let Some(url) = clipboard_download_url(&text) {
                        ctrl.open_add_url_dialog(Some(url));
                    }
                }
            });
    }

    fn open_selected_path(&self, open_folder: bool) {
        let ids = self.selected_ids.borrow();
        if ids.len() != 1 {
            return;
        }
        let Some(item) = self.model.borrow().get(&ids[0]).map(|v| v.item.clone()) else {
            return;
        };
        if !open_folder && (item.status != PersistedStatus::Completed || item.file_missing) {
            return;
        }
        let path = if open_folder {
            item.dest_path
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or(item.dest_path)
        } else {
            item.dest_path
        };
        self.rt.spawn(async move {
            open_with_default_app(&path).await;
        });
    }

    fn copy_selected_url(&self) {
        let ids = self.selected_ids.borrow();
        if ids.len() != 1 {
            return;
        }
        let Some(url) = self.model.borrow().get(&ids[0]).map(|v| v.item.url.clone()) else {
            return;
        };
        if let Some(display) = gdk::Display::default() {
            display.clipboard().set_text(&url);
            self.status_label.set_text("URL copied to clipboard");
        }
    }

    fn redownload_selected(self: &Rc<Self>) {
        let item = {
            let ids = self.selected_ids.borrow();
            if ids.len() != 1 {
                return;
            }
            self.model.borrow().get(&ids[0]).map(|v| v.item.clone())
        };
        let Some(item) = item else {
            return;
        };
        let Some(client) = self.client.borrow().clone() else {
            self.status_label.set_text("Not connected to LinDM.");
            return;
        };
        let req = CreateDownloadRequest {
            url: item.url,
            filename: Some(item.filename),
            referer: item.referer,
            category: item.category,
            ..Default::default()
        };
        let (ctrl, rt) = (self.clone(), self.rt.clone());
        glib::MainContext::default().spawn_local(async move {
            let res = rt
                .spawn(async move { client.create_download(&req).await })
                .await;
            match res {
                Ok(Ok(created)) => {
                    let id = created.id.clone();
                    let started_active = created.status != PersistedStatus::Completed;
                    let completed = ctrl.model.borrow_mut().upsert_item(created);
                    ctrl.rebuild_or_update_table();
                    if let Some(done_item) = completed {
                        ctrl.on_download_completed(&done_item);
                    } else if started_active && ctrl.settings.borrow().general.show_progress_window
                    {
                        ctrl.open_or_focus_progress_window(&id);
                    }
                    ctrl.status_label.set_text("Redownload started");
                }
                Ok(Err(err)) => ctrl
                    .status_label
                    .set_text(&format!("Redownload failed: {err}")),
                Err(err) => ctrl
                    .status_label
                    .set_text(&format!("Redownload task failed: {err}")),
            }
        });
    }

    fn apply_search_filter(&self) {
        let query = self.search_entry.text().trim().to_lowercase();
        let model = self.model.borrow();
        let widgets = self.row_widgets.borrow();
        for (id, w) in widgets.iter() {
            let visible = model.get(id).is_some_and(|v| matches_filter(v, &query));
            w.row.set_visible(visible);
            if !visible && w.row.is_selected() {
                self.list_box.unselect_row(&w.row);
            }
        }
    }

    fn select_all_visible(&self) {
        for w in self.row_widgets.borrow().values() {
            if w.row.is_visible() {
                self.list_box.select_row(Some(&w.row));
            }
        }
    }

    fn selection_summary(&self) -> SelectionSummary {
        let ids = self.selected_ids.borrow();
        let model = self.model.borrow();
        let views: Vec<&DownloadView> = ids.iter().filter_map(|id| model.get(id)).collect();
        SelectionSummary::from_views(&views)
    }

    fn start_backend(self: &Rc<Self>) {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<DaemonEvent>();
        let (tray_tx, mut tray_rx) = mpsc::unbounded_channel::<TrayCommand>();

        let ctrl_init = self.clone();
        let endpoint = self.endpoint.clone();
        let rt_init = self.rt.clone();

        glib::MainContext::default().spawn_local(async move {
            let tray_handle = rt_init
                .spawn(async move { spawn_tray(tray_tx).await })
                .await
                .ok()
                .flatten();
            if let Some(handle) = tray_handle.clone() {
                let rx = ctrl_init
                    .tray_active_tx
                    .borrow()
                    .as_ref()
                    .map(watch::Sender::subscribe);
                if let Some(mut rx) = rx {
                    ctrl_init.rt.spawn(async move {
                        let initial = *rx.borrow_and_update();
                        if initial > 0 {
                            handle
                                .update(move |tray: &mut LindmTray| {
                                    tray.set_active_downloads(initial);
                                })
                                .await;
                        }
                        while rx.changed().await.is_ok() {
                            let active = *rx.borrow_and_update();
                            handle
                                .update(move |tray: &mut LindmTray| {
                                    tray.set_active_downloads(active);
                                })
                                .await;
                        }
                    });
                }
            }
            *ctrl_init.tray_handle.borrow_mut() = tray_handle;

            let connect_endpoint = endpoint.clone();
            let connect_res = rt_init
                .spawn(async move { DaemonClient::connect_or_spawn(connect_endpoint).await })
                .await;

            let initial_client = match connect_res {
                Ok(Ok(client)) => {
                    *ctrl_init.client.borrow_mut() = Some(client.clone());
                    ctrl_init.status_label.set_text("Connected");
                    ctrl_init.connection_label.set_text(&format!(
                        "Connected • 127.0.0.1:{}",
                        ctrl_init.endpoint.port
                    ));
                    Some(client)
                }
                Ok(Err(err)) => {
                    ctrl_init.connection_label.set_text("Reconnecting…");
                    ctrl_init
                        .status_label
                        .set_text(&format!("Could not connect to LinDM: {err}; retrying…"));
                    None
                }
                Err(err) => {
                    ctrl_init.connection_label.set_text("Reconnecting…");
                    ctrl_init
                        .status_label
                        .set_text(&format!("Startup task error: {err}; retrying…"));
                    None
                }
            };

            ctrl_init.rt.spawn(async move {
                DaemonClient::run_events_loop_from_endpoint(endpoint, initial_client, event_tx)
                    .await;
            });
        });

        let ctrl_events = self.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Some(ev) = event_rx.recv().await {
                ctrl_events.handle_daemon_event(ev);
            }
        });

        let ctrl_tray = self.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Some(cmd) = tray_rx.recv().await {
                ctrl_tray.handle_tray_command(cmd);
            }
        });
    }

    fn handle_tray_command(self: &Rc<Self>, cmd: TrayCommand) {
        match cmd {
            TrayCommand::ToggleWindow => {
                if self.window.is_visible() {
                    self.window.set_visible(false);
                } else {
                    bring_window_to_front(&self.window);
                }
            }
            TrayCommand::ShowAddUrl => {
                bring_window_to_front(&self.window);
                self.open_add_url_dialog(None);
            }
            TrayCommand::ShowSettings => {
                bring_window_to_front(&self.window);
                self.open_settings();
            }
            TrayCommand::QuitUi => self.quit_ui(),
        }
    }

    fn handle_daemon_event(self: &Rc<Self>, ev: DaemonEvent) {
        match ev {
            DaemonEvent::Connected => {
                self.connection_label
                    .set_text(&format!("Connected • 127.0.0.1:{}", self.endpoint.port));
                self.status_label.set_text("Connected");
            }
            DaemonEvent::ClientUpdated(client) => {
                *self.client.borrow_mut() = Some(client);
            }
            DaemonEvent::Disconnected(reason) => {
                self.connection_label.set_text("Reconnecting…");
                self.status_label
                    .set_text(&format!("Disconnected from LinDM ({reason}); retrying…"));
            }
            DaemonEvent::DownloadsLoaded(items) => {
                let (was_initialized, prev_ids): (bool, HashSet<String>) = {
                    let model = self.model.borrow();
                    (
                        model.is_initialized(),
                        model.iter().map(|v| v.item.id.clone()).collect(),
                    )
                };
                let newly_started = detect_newly_started_ids(was_initialized, &prev_ids, &items);
                let newly_completed = self.model.borrow_mut().sync_downloads(items);
                self.rebuild_or_update_table();
                self.sync_all_progress_windows();
                if self.settings.borrow().general.show_progress_window {
                    for id in newly_started {
                        self.open_or_focus_progress_window(&id);
                    }
                }
                for completed in newly_completed {
                    self.on_download_completed(&completed);
                }
            }
            DaemonEvent::Progress(frame) => {
                let (prev_status, needs_refresh, newly_completed, next_status) = {
                    let mut model = self.model.borrow_mut();
                    let prev = model.get(&frame.download_id).map(|v| v.item.status);
                    let (needs_refresh, newly_completed) = model.apply_progress(&frame);
                    let next = model.get(&frame.download_id).map(|v| v.item.status);
                    (prev, needs_refresh, newly_completed, next)
                };
                if frame.status == "cancelled" {
                    self.close_progress_window(&frame.download_id);
                    self.remove_row_widget(&frame.download_id);
                } else if needs_refresh {
                    self.refresh_downloads_async();
                } else {
                    self.update_single_row(&frame.download_id, prev_status != next_status);
                    self.update_progress_window(&frame.download_id);
                }
                if let Some(completed) = newly_completed {
                    self.on_download_completed(&completed);
                }
                self.sync_tray_badge();
            }
            DaemonEvent::SettingsLoaded(settings) => {
                let should_check =
                    !self.startup_update_checked.get() && settings.general.check_updates_on_startup;
                *self.settings.borrow_mut() = settings;
                if should_check {
                    self.startup_update_checked.set(true);
                    self.run_startup_update_check();
                }
            }
            DaemonEvent::PairingRequested(req) => {
                self.show_pairing_request(req);
            }
            DaemonEvent::Shutdown => {
                self.quit_ui();
            }
        }
    }

    fn show_pairing_request(self: &Rc<Self>, req: PairingRequest) {
        let now = Instant::now();
        let immediate = self.pairing_queue.borrow_mut().enqueue(req, now);
        if let Some(active_req) = immediate {
            bring_window_to_front(&self.window);
            self.present_pairing_banner(active_req, PAIRING_BANNER_TTL);
        }
    }

    fn cancel_pairing_timers(&self) {
        if let Some(id) = self.pairing_delay_source.borrow_mut().take() {
            id.remove();
        }
        if let Some(id) = self.pairing_expiry_source.borrow_mut().take() {
            id.remove();
        }
    }

    fn present_pairing_banner(self: &Rc<Self>, req: PairingRequest, ttl: Duration) {
        self.cancel_pairing_timers();
        self.pair_label.set_text(&format_pairing_banner_label(&req));
        self.pair_code_label.set_text(&req.code);
        self.pair_approve_btn.set_sensitive(false);
        self.pair_deny_btn.set_sensitive(true);
        self.pair_revealer.set_reveal_child(true);
        self.status_label.set_text(&if req.origin.is_empty() {
            format!(
                "Connection requested by {} (code {})",
                req.client_name, req.code
            )
        } else {
            format!(
                "Connection requested by {} ({}, code {})",
                req.client_name, req.origin, req.code
            )
        });

        let ctrl_delay = self.clone();
        let expected_id = req.request_id.clone();
        let delay_id = glib::timeout_add_local_once(PAIRING_APPROVE_DELAY, move || {
            *ctrl_delay.pairing_delay_source.borrow_mut() = None;
            if !ctrl_delay.pairing_in_flight.get()
                && ctrl_delay.pairing_queue.borrow().active_id() == Some(expected_id.as_str())
            {
                ctrl_delay.pair_approve_btn.set_sensitive(true);
            }
        });
        *self.pairing_delay_source.borrow_mut() = Some(delay_id);

        let ctrl_exp = self.clone();
        let exp_req_id = req.request_id;
        let expiry_id = glib::timeout_add_local_once(ttl, move || {
            *ctrl_exp.pairing_expiry_source.borrow_mut() = None;
            if ctrl_exp.pairing_in_flight.get() {
                return;
            }
            let next = ctrl_exp.pairing_queue.borrow_mut().expire_active_and_next(
                &exp_req_id,
                Instant::now(),
                PAIRING_BANNER_TTL,
            );
            if let Some(next_opt) = next {
                ctrl_exp.cancel_pairing_timers();
                if let Some((next_req, remaining)) = next_opt {
                    ctrl_exp.present_pairing_banner(next_req, remaining);
                } else {
                    ctrl_exp.pair_revealer.set_reveal_child(false);
                    ctrl_exp.status_label.set_text("Connection request expired");
                }
            }
        });
        *self.pairing_expiry_source.borrow_mut() = Some(expiry_id);
    }

    fn advance_pairing_queue(self: &Rc<Self>) {
        self.cancel_pairing_timers();
        let next = self
            .pairing_queue
            .borrow_mut()
            .finish_active_and_next(Instant::now(), PAIRING_BANNER_TTL);
        if let Some((next_req, remaining)) = next {
            self.present_pairing_banner(next_req, remaining);
        } else {
            self.pair_revealer.set_reveal_child(false);
        }
    }

    fn respond_to_pairing(self: &Rc<Self>, approve: bool) {
        if self.pairing_in_flight.get() {
            return;
        }
        let Some(request_id) = self
            .pairing_queue
            .borrow()
            .active_id()
            .map(ToOwned::to_owned)
        else {
            self.pair_revealer.set_reveal_child(false);
            return;
        };
        let Some(client) = self.client.borrow().clone() else {
            self.advance_pairing_queue();
            return;
        };

        self.pairing_in_flight.set(true);
        self.cancel_pairing_timers();
        self.pair_approve_btn.set_sensitive(false);
        self.pair_deny_btn.set_sensitive(false);

        let ctrl = self.clone();
        let rt = self.rt.clone();
        glib::MainContext::default().spawn_local(async move {
            let res = rt
                .spawn(async move {
                    if approve {
                        client.approve_pairing(&request_id).await
                    } else {
                        client.deny_pairing(&request_id).await
                    }
                })
                .await;

            ctrl.pairing_in_flight.set(false);
            match res {
                Ok(Ok(())) => {
                    ctrl.status_label.set_text(if approve {
                        "Browser extension connected"
                    } else {
                        "Connection request denied"
                    });
                }
                Ok(Err(err)) => ctrl
                    .status_label
                    .set_text(&format!("Connection update failed: {err}")),
                Err(err) => ctrl
                    .status_label
                    .set_text(&format!("Connection update failed: {err}")),
            }
            ctrl.advance_pairing_queue();
        });
    }

    fn refresh_downloads_async(self: &Rc<Self>) {
        if self.refresh_in_flight.get() {
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        self.refresh_in_flight.set(true);
        let rt = self.rt.clone();
        let ctrl = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let res = rt.spawn(async move { client.list_downloads().await }).await;
            ctrl.refresh_in_flight.set(false);
            if let Ok(Ok(items)) = res {
                ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(items));
            }
        });
    }

    fn rebuild_or_update_table(&self) {
        let model = self.model.borrow();
        let valid_ids: HashSet<&str> = model.iter().map(|v| v.item.id.as_str()).collect();
        let stale: Vec<String> = self
            .row_widgets
            .borrow()
            .keys()
            .filter(|id| !valid_ids.contains(id.as_str()))
            .cloned()
            .collect();
        drop(model);

        for id in stale {
            self.remove_row_widget(&id);
        }

        let is_empty = {
            let model = self.model.borrow();
            for (idx, view) in model.iter().enumerate() {
                if !self.row_widgets.borrow().contains_key(&view.item.id) {
                    let widgets = create_download_row(&self.cols, view);
                    self.list_box.insert(&widgets.row, idx as i32);
                    self.row_widgets
                        .borrow_mut()
                        .insert(view.item.id.clone(), widgets);
                } else if let Some(widgets) = self.row_widgets.borrow().get(&view.item.id) {
                    apply_view_to_row(widgets, view);
                }
            }
            model.is_empty()
        };

        self.apply_search_filter();
        self.empty_label.set_visible(is_empty);
        self.refresh_toolbar_sensitivity();
        self.refresh_drawer();
        self.sync_tray_badge();
    }

    fn update_single_row(&self, id: &str, status_changed: bool) {
        let model = self.model.borrow();
        let Some(view) = model.get(id) else {
            return;
        };
        if let Some(widgets) = self.row_widgets.borrow().get(id) {
            apply_view_to_row(widgets, view);
        }
        drop(model);

        if self.selected_ids.borrow().iter().any(|s| s == id) {
            if status_changed {
                self.refresh_toolbar_sensitivity();
            }
            self.refresh_drawer();
        }
    }

    fn remove_row_widget(&self, id: &str) {
        if let Some(widgets) = self.row_widgets.borrow_mut().remove(id) {
            self.list_box.remove(&widgets.row);
        }
        self.selected_ids.borrow_mut().retain(|s| s != id);
        self.empty_label.set_visible(self.model.borrow().is_empty());
        self.refresh_toolbar_sensitivity();
        self.refresh_drawer();
        self.sync_tray_badge();
    }

    fn refresh_toolbar_sensitivity(&self) {
        let s = self.selection_summary();
        self.pause_btn
            .set_label(&count_label("Pause", s.pausable, s.total));
        self.resume_btn
            .set_label(&count_label("Resume", s.resumable, s.total));
        self.delete_btn
            .set_label(&count_label("Delete", s.total, s.total));
        self.pause_btn.set_sensitive(s.pausable > 0);
        self.resume_btn.set_sensitive(s.resumable > 0);
        self.delete_btn.set_sensitive(s.total > 0);
    }

    fn refresh_drawer(&self) {
        if !self.drawer_revealer.reveals_child() {
            return;
        }

        let ids = self.selected_ids.borrow();
        if ids.len() > 1 {
            self.drawer_title.set_text("Connection Segments");
            self.drawer_subtitle.set_text(&format!(
                "{} downloads selected. Select a single download to inspect segments.",
                ids.len()
            ));
            self.clear_segment_rows();
            return;
        }
        let selected_id = ids.first().cloned();
        drop(ids);

        let model = self.model.borrow();
        let Some(view) = selected_id.as_deref().and_then(|id| model.get(id)) else {
            drop(model);
            self.drawer_title.set_text("Connection Segments");
            self.drawer_subtitle
                .set_text("Select a download to see active connections.");
            self.clear_segment_rows();
            return;
        };

        let seg_count = view.item.segments.len();
        self.drawer_title.set_text(&format!(
            "{} ({} segment{})",
            view.item.filename,
            seg_count,
            if seg_count == 1 { "" } else { "s" }
        ));
        let subtitle = match (view.item.status, view.item.last_error.as_deref()) {
            (PersistedStatus::Failed, Some(err)) => format!("Error: {err}"),
            _ => format!("{}  →  {}", view.item.url, view.item.dest_path.display()),
        };
        self.drawer_subtitle.set_text(&subtitle);

        let mut rows = self.segment_rows.borrow_mut();
        while rows.len() > seg_count {
            if let Some(extra) = rows.pop() {
                self.segment_box.remove(&extra.container);
            }
        }
        while rows.len() < seg_count {
            let seg_row = create_segment_row();
            self.segment_box.append(&seg_row.container);
            rows.push(seg_row);
        }

        for (widget, seg) in rows.iter().zip(view.item.segments.iter()) {
            apply_segment_to_row(widget, seg);
        }
    }

    fn clear_segment_rows(&self) {
        let mut rows = self.segment_rows.borrow_mut();
        for seg_row in rows.drain(..) {
            self.segment_box.remove(&seg_row.container);
        }
    }

    fn sync_tray_badge(&self) {
        let active = self.model.borrow().active_count();
        if let Some(tx) = self.tray_active_tx.borrow().as_ref() {
            tx.send_if_modified(|current| {
                if *current == active {
                    false
                } else {
                    *current = active;
                    true
                }
            });
        }
    }

    fn open_add_url_dialog(self: &Rc<Self>, initial_url: Option<String>) {
        if let Some(existing) = self.add_url_dialog.borrow().as_ref() {
            existing.present();
            return;
        }
        let dialog = Window::builder()
            .title("Add Download URL")
            .transient_for(&self.window)
            .modal(true)
            .default_width(500)
            .resizable(false)
            .build();

        let root = GtkBox::new(Orientation::Vertical, 10);
        root.set_margin_top(12);
        root.set_margin_bottom(12);
        root.set_margin_start(12);
        root.set_margin_end(12);

        let grid = Grid::new();
        grid.set_row_spacing(8);
        grid.set_column_spacing(10);

        let url_entry = Entry::builder()
            .placeholder_text("https://example.com/file.iso")
            .hexpand(true)
            .build();
        if let Some(url) = initial_url {
            url_entry.set_text(&url);
        }
        let filename_entry = Entry::builder()
            .placeholder_text("Optional filename override")
            .hexpand(true)
            .build();
        let referer_entry = Entry::builder()
            .placeholder_text("Optional HTTP Referer")
            .hexpand(true)
            .build();
        let checksum_entry = Entry::builder()
            .placeholder_text("Optional sha256:... or sha512:...")
            .hexpand(true)
            .build();

        let url_lbl = Label::new(Some("URL:"));
        url_lbl.set_halign(Align::End);
        let file_lbl = Label::new(Some("Save as:"));
        file_lbl.set_halign(Align::End);
        let ref_lbl = Label::new(Some("Referer:"));
        ref_lbl.set_halign(Align::End);
        let checksum_lbl = Label::new(Some("Checksum (SHA-256 / SHA-512):"));
        checksum_lbl.set_halign(Align::End);

        grid.attach(&url_lbl, 0, 0, 1, 1);
        grid.attach(&url_entry, 1, 0, 1, 1);
        grid.attach(&file_lbl, 0, 1, 1, 1);
        grid.attach(&filename_entry, 1, 1, 1, 1);
        grid.attach(&ref_lbl, 0, 2, 1, 1);
        grid.attach(&referer_entry, 1, 2, 1, 1);
        grid.attach(&checksum_lbl, 0, 3, 1, 1);
        grid.attach(&checksum_entry, 1, 3, 1, 1);
        root.append(&grid);

        let err_label = Label::new(None);
        err_label.set_halign(Align::Start);
        err_label.set_wrap(true);
        err_label.add_css_class("error");
        root.append(&err_label);

        let buttons = GtkBox::new(Orientation::Horizontal, 8);
        buttons.set_halign(Align::End);
        let cancel_btn = Button::with_label("Cancel");
        let start_btn = Button::with_label("Download");
        start_btn.add_css_class("suggested-action");
        buttons.append(&cancel_btn);
        buttons.append(&start_btn);
        root.append(&buttons);

        dialog.set_child(Some(&root));

        let dlg_cancel = dialog.clone();
        cancel_btn.connect_clicked(move |_| dlg_cancel.close());

        let ctrl = self.clone();
        let dlg_submit = dialog.clone();
        let url_submit = url_entry.clone();
        let start_submit = start_btn.clone();
        let submit_action = Rc::new(move || {
            let raw_url = url_submit.text().trim().to_string();
            if let Err(err) = validate_download_url(&raw_url) {
                err_label.set_text(&err.to_string());
                return;
            }
            let Some(client) = ctrl.client.borrow().clone() else {
                err_label.set_text("Not connected to LinDM yet.");
                return;
            };

            let filename = non_empty_trimmed(&filename_entry.text());
            let referer = non_empty_trimmed(&referer_entry.text());
            let checksum = non_empty_trimmed(&checksum_entry.text());
            let req = CreateDownloadRequest {
                url: raw_url,
                filename,
                referer,
                checksum,
                ..Default::default()
            };

            start_submit.set_sensitive(false);
            err_label.set_text("Starting download…");

            let rt = ctrl.rt.clone();
            let ctrl_done = ctrl.clone();
            let dlg_done = dlg_submit.clone();
            let err_done = err_label.clone();
            let btn_done = start_submit.clone();

            glib::MainContext::default().spawn_local(async move {
                let res = rt
                    .spawn(async move { client.create_download(&req).await })
                    .await;
                match res {
                    Ok(Ok(item)) => {
                        let id = item.id.clone();
                        let started_active = item.status != PersistedStatus::Completed;
                        let completed = ctrl_done.model.borrow_mut().upsert_item(item);
                        ctrl_done.rebuild_or_update_table();
                        ctrl_done.list_box.unselect_all();
                        if let Some(row_widgets) = ctrl_done.row_widgets.borrow().get(&id) {
                            ctrl_done.list_box.select_row(Some(&row_widgets.row));
                        }
                        if let Some(done_item) = completed {
                            ctrl_done.on_download_completed(&done_item);
                        } else if started_active
                            && ctrl_done.settings.borrow().general.show_progress_window
                        {
                            ctrl_done.open_or_focus_progress_window(&id);
                        }
                        ctrl_done.status_label.set_text("Download started");
                        dlg_done.close();
                    }
                    Ok(Err(err)) => {
                        err_done.set_text(&err.to_string());
                        btn_done.set_sensitive(true);
                    }
                    Err(err) => {
                        err_done.set_text(&format!("Request failed: {err}"));
                        btn_done.set_sensitive(true);
                    }
                }
            });
        });

        let submit_enter = submit_action.clone();
        url_entry.connect_activate(move |_| submit_enter());
        let submit_btn = submit_action.clone();
        start_btn.connect_clicked(move |_| submit_btn());
        let ctrl_close = self.clone();
        dialog.connect_close_request(move |_| {
            *ctrl_close.add_url_dialog.borrow_mut() = None;
            glib::Propagation::Proceed
        });
        *self.add_url_dialog.borrow_mut() = Some(dialog.clone());
        attach_escape_close(&dialog);
        dialog.present();
    }

    fn open_delete_confirm_dialog(self: &Rc<Self>, initial_mode: RemoveMode) {
        if let Some(existing) = self.delete_dialog.borrow().as_ref() {
            existing.present();
            return;
        }
        let (ids, completed_ids, single_name, summary) = {
            let selected = self.selected_ids.borrow();
            let model = self.model.borrow();
            let views: Vec<&DownloadView> =
                selected.iter().filter_map(|id| model.get(id)).collect();
            if views.is_empty() {
                return;
            }
            let summary = SelectionSummary::from_views(&views);
            let completed_ids = snapshot_completed_ids(&views);
            let single_name = (views.len() == 1).then(|| views[0].item.filename.clone());
            (
                views.iter().map(|v| v.item.id.clone()).collect::<Vec<_>>(),
                completed_ids,
                single_name,
                summary,
            )
        };

        let can_delete_disk = summary.completed_present > 0;
        let effective_mode = if can_delete_disk {
            initial_mode
        } else {
            RemoveMode::RemoveFromList
        };

        let dialog = Window::builder()
            .title(if effective_mode == RemoveMode::DeleteFileKeepHistory {
                "Delete File"
            } else {
                "Remove Downloads"
            })
            .transient_for(&self.window)
            .modal(true)
            .default_width(440)
            .resizable(false)
            .build();

        let root = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .margin_top(14)
            .margin_bottom(14)
            .margin_start(14)
            .margin_end(14)
            .build();

        let heading_text = single_name.map_or_else(
            || format!("Manage {} selected downloads?", summary.total),
            |name| format!("Manage \"{name}\"?"),
        );
        let heading = Label::builder()
            .label(&heading_text)
            .halign(Align::Start)
            .wrap(true)
            .build();
        root.append(&heading);

        if summary.total > 1 {
            let parts: Vec<String> = [
                (summary.pausable, "active/queued"),
                (summary.resumable, "paused/failed"),
                (summary.completed, "completed"),
            ]
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, label)| format!("{n} {label}"))
            .collect();
            let detail = Label::builder()
                .label(parts.join(" • "))
                .halign(Align::Start)
                .build();
            detail.add_css_class("dim-label");
            root.append(&detail);
        }

        let selected_mode = Rc::new(Cell::new(effective_mode));
        let rb_remove_list = CheckButton::with_label("Remove from list (keep file on disk)");
        let rb_delete_file_only = CheckButton::with_label("Delete file (keep in history)");
        let rb_remove_and_delete = CheckButton::with_label("Remove from list & delete file");
        rb_delete_file_only.set_group(Some(&rb_remove_list));
        rb_remove_and_delete.set_group(Some(&rb_remove_list));
        match effective_mode {
            RemoveMode::RemoveFromList => rb_remove_list.set_active(true),
            RemoveMode::DeleteFileKeepHistory => rb_delete_file_only.set_active(true),
            RemoveMode::RemoveAndDeleteFile => rb_remove_and_delete.set_active(true),
        }
        if can_delete_disk {
            root.append(&rb_remove_list);
            root.append(&rb_delete_file_only);
            root.append(&rb_remove_and_delete);
        }

        let warning_text_for = |mode: RemoveMode| -> &'static str {
            match mode {
                RemoveMode::RemoveFromList => "",
                RemoveMode::DeleteFileKeepHistory => {
                    "Permanent: completed file(s) will be deleted from disk. History entries remain marked File missing."
                }
                RemoveMode::RemoveAndDeleteFile => {
                    "Permanent: history entries will be removed and completed file(s) will be deleted from disk."
                }
            }
        };
        let confirm_label_for = |mode: RemoveMode| -> &'static str {
            match mode {
                RemoveMode::RemoveFromList => "Remove from list",
                RemoveMode::DeleteFileKeepHistory => "Delete file",
                RemoveMode::RemoveAndDeleteFile => "Remove & delete file",
            }
        };

        let warn_lbl = Label::builder()
            .label(warning_text_for(effective_mode))
            .halign(Align::Start)
            .wrap(true)
            .visible(effective_mode != RemoveMode::RemoveFromList)
            .build();
        warn_lbl.add_css_class("error");
        root.append(&warn_lbl);

        let buttons = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .halign(Align::End)
            .build();
        let cancel_btn = Button::with_label("Cancel");
        let confirm_btn = Button::with_label(confirm_label_for(effective_mode));
        confirm_btn.add_css_class("destructive-action");
        buttons.append(&cancel_btn);
        buttons.append(&confirm_btn);
        root.append(&buttons);
        dialog.set_child(Some(&root));

        let wire_mode = |rb: &CheckButton, mode: RemoveMode| {
            let mode_cell = selected_mode.clone();
            let warn = warn_lbl.clone();
            let confirm = confirm_btn.clone();
            rb.connect_toggled(move |btn| {
                if btn.is_active() {
                    mode_cell.set(mode);
                    let txt = warning_text_for(mode);
                    warn.set_text(txt);
                    warn.set_visible(!txt.is_empty());
                    confirm.set_label(confirm_label_for(mode));
                }
            });
        };
        wire_mode(&rb_remove_list, RemoveMode::RemoveFromList);
        wire_mode(&rb_delete_file_only, RemoveMode::DeleteFileKeepHistory);
        wire_mode(&rb_remove_and_delete, RemoveMode::RemoveAndDeleteFile);

        let dlg_cancel = dialog.clone();
        cancel_btn.connect_clicked(move |_| dlg_cancel.close());
        let (ctrl, dlg_confirm, mode_confirm) =
            (self.clone(), dialog.clone(), selected_mode.clone());
        confirm_btn.connect_clicked(move |_| {
            let mode = mode_confirm.get();
            dlg_confirm.close();
            match mode {
                RemoveMode::RemoveFromList => {
                    let targets: Vec<(String, bool)> =
                        ids.iter().map(|id| (id.clone(), false)).collect();
                    ctrl.execute_delete_selected(targets);
                }
                RemoveMode::DeleteFileKeepHistory => {
                    let file_ids: Vec<String> = ids
                        .iter()
                        .filter(|id| completed_ids.contains(*id))
                        .cloned()
                        .collect();
                    ctrl.execute_delete_files_only(file_ids);
                }
                RemoveMode::RemoveAndDeleteFile => {
                    let targets: Vec<(String, bool)> = ids
                        .iter()
                        .map(|id| (id.clone(), should_delete_file_for(id, true, &completed_ids)))
                        .collect();
                    ctrl.execute_delete_selected(targets);
                }
            }
        });

        let ctrl_close = self.clone();
        dialog.connect_close_request(move |_| {
            *ctrl_close.delete_dialog.borrow_mut() = None;
            glib::Propagation::Proceed
        });
        *self.delete_dialog.borrow_mut() = Some(dialog.clone());
        attach_escape_close(&dialog);
        dialog.present();
        cancel_btn.grab_focus();
    }

    fn run_batch_action(self: &Rc<Self>, pause: bool) {
        let ids: Vec<String> = {
            let model = self.model.borrow();
            self.selected_ids
                .borrow()
                .iter()
                .filter(|id| {
                    model.get(id).is_some_and(|v| {
                        matches!(
                            (pause, v.item.status),
                            (true, PersistedStatus::Downloading | PersistedStatus::Queued)
                                | (false, PersistedStatus::Paused | PersistedStatus::Failed)
                        )
                    })
                })
                .cloned()
                .collect()
        };
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        let (ctrl, rt, verb) = (
            self.clone(),
            self.rt.clone(),
            if pause { "Paused" } else { "Resumed" },
        );
        glib::MainContext::default().spawn_local(async move {
            let res = rt
                .spawn(async move {
                    futures_util::stream::iter(ids)
                        .map(|id| {
                            let c = client.clone();
                            async move {
                                if pause {
                                    c.pause_download(&id).await
                                } else {
                                    c.resume_download(&id).await
                                }
                            }
                        })
                        .buffer_unordered(4)
                        .collect::<Vec<_>>()
                        .await
                })
                .await;
            match res {
                Ok(outcomes) => {
                    let (mut ok, mut failed) = (0, 0);
                    for outcome in outcomes {
                        match outcome {
                            Ok(item) => {
                                ctrl.model.borrow_mut().upsert_item(item);
                                ok += 1;
                            }
                            Err(_) => failed += 1,
                        }
                    }
                    ctrl.rebuild_or_update_table();
                    ctrl.status_label
                        .set_text(&format_batch_status(verb, ok, failed, ""));
                }
                Err(err) => ctrl
                    .status_label
                    .set_text(&format!("{verb} task failed: {err}")),
            }
        });
    }

    fn execute_delete_selected(self: &Rc<Self>, targets: Vec<(String, bool)>) {
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        if targets.is_empty() {
            return;
        }
        let (ctrl, rt) = (self.clone(), self.rt.clone());
        glib::MainContext::default().spawn_local(async move {
            let res = rt
                .spawn(async move {
                    futures_util::stream::iter(targets)
                        .map(|(id, delete_file)| {
                            let c = client.clone();
                            async move {
                                (
                                    id.clone(),
                                    c.cancel_download_with_options(&id, delete_file).await,
                                )
                            }
                        })
                        .buffer_unordered(4)
                        .collect::<Vec<_>>()
                        .await
                })
                .await;
            match res {
                Ok(outcomes) => {
                    let (mut ok, mut failed, mut deleted_files) = (0, 0, 0);
                    for (id, outcome) in outcomes {
                        match outcome {
                            Ok(resp) => {
                                ctrl.model.borrow_mut().remove(&id);
                                ctrl.remove_row_widget(&id);
                                ctrl.close_progress_window(&id);
                                ok += 1;
                                deleted_files += usize::from(resp.deleted_from_disk);
                            }
                            Err(_) => failed += 1,
                        }
                    }
                    let suffix = if deleted_files > 0 {
                        format!(
                            " ({deleted_files} file{} deleted from disk)",
                            if deleted_files == 1 { "" } else { "s" }
                        )
                    } else {
                        String::new()
                    };
                    ctrl.status_label
                        .set_text(&format_batch_status("Removed", ok, failed, &suffix));
                }
                Err(err) => ctrl
                    .status_label
                    .set_text(&format!("Delete task failed: {err}")),
            }
        });
    }

    fn execute_delete_files_only(self: &Rc<Self>, ids: Vec<String>) {
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        let (ctrl, rt) = (self.clone(), self.rt.clone());
        glib::MainContext::default().spawn_local(async move {
            let res = rt
                .spawn(async move {
                    futures_util::stream::iter(ids)
                        .map(|id| {
                            let c = client.clone();
                            async move { c.delete_download_file(&id).await }
                        })
                        .buffer_unordered(4)
                        .collect::<Vec<_>>()
                        .await
                })
                .await;
            match res {
                Ok(outcomes) => {
                    let (mut ok, mut failed) = (0, 0);
                    for outcome in outcomes {
                        match outcome {
                            Ok(item) => {
                                ctrl.model.borrow_mut().upsert_item(item);
                                ok += 1;
                            }
                            Err(_) => failed += 1,
                        }
                    }
                    ctrl.rebuild_or_update_table();
                    ctrl.status_label.set_text(&format_batch_status(
                        "Deleted file for",
                        ok,
                        failed,
                        " (kept in history)",
                    ));
                }
                Err(err) => ctrl
                    .status_label
                    .set_text(&format!("Delete file task failed: {err}")),
            }
        });
    }

    fn open_settings(self: &Rc<Self>) {
        self.open_settings_on_tab(SettingsTab::General);
    }

    fn open_settings_on_tab(self: &Rc<Self>, tab: SettingsTab) {
        if let Some((existing, notebook)) = self.settings_dialog.borrow().as_ref() {
            notebook.set_current_page(Some(tab.page_index()));
            existing.present();
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            self.status_label
                .set_text("Wait until LinDM is connected before opening Settings.");
            return;
        };
        let current = self.settings.borrow().clone();
        let ctrl = self.clone();
        let (dialog, notebook) = open_settings_dialog(
            self.window.upcast_ref::<Window>(),
            client,
            self.rt.clone(),
            current,
            tab,
            move |saved| {
                *ctrl.settings.borrow_mut() = saved;
                ctrl.status_label.set_text("Settings saved");
            },
        );
        let ctrl_close = self.clone();
        dialog.connect_close_request(move |_| {
            *ctrl_close.settings_dialog.borrow_mut() = None;
            glib::Propagation::Proceed
        });
        *self.settings_dialog.borrow_mut() = Some((dialog, notebook));
    }

    fn run_startup_update_check(self: &Rc<Self>) {
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        let rt = self.rt.clone();
        glib::MainContext::default().spawn_local(async move {
            let res = rt
                .spawn(async move { client.check_updates(false).await })
                .await;
            if let Ok(Ok(info)) = res {
                if info.update_available {
                    if let Some(latest) = info.latest_version {
                        let dismissed = ctrl
                            .settings
                            .borrow()
                            .general
                            .dismissed_update_version
                            .clone();
                        if dismissed.as_deref() != Some(latest.as_str()) {
                            ctrl.update_label
                                .set_text(&format!("LinDM v{latest} is available."));
                            *ctrl.pending_update.borrow_mut() = Some((latest, info.release_url));
                            ctrl.update_revealer.set_reveal_child(true);
                        }
                    }
                }
            }
        });
    }

    fn dismiss_update_banner(self: &Rc<Self>) {
        self.update_revealer.set_reveal_child(false);
        let Some((version, _)) = self.pending_update.borrow_mut().take() else {
            return;
        };
        self.settings.borrow_mut().general.dismissed_update_version = Some(version.clone());
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let fallback = self.settings.borrow().clone();
        let ctrl = self.clone();
        let rt = self.rt.clone();
        glib::MainContext::default().spawn_local(async move {
            let res = rt
                .spawn(async move {
                    let mut updated = client.get_settings().await.unwrap_or(fallback);
                    updated.general.dismissed_update_version = Some(version);
                    client.update_settings(&updated).await
                })
                .await;
            if let Ok(Ok(saved)) = res {
                *ctrl.settings.borrow_mut() = saved;
            }
        });
    }

    fn disable_completion_dialog(self: &Rc<Self>) {
        let updated = {
            let mut cached = self.settings.borrow_mut();
            if !apply_never_show_completion_dialog(&mut cached, true) {
                return;
            }
            cached.clone()
        };
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        let rt = self.rt.clone();
        glib::MainContext::default().spawn_local(async move {
            let res = rt
                .spawn(async move { persist_disable_completion_dialog(&client, updated).await })
                .await;
            match res {
                Ok(Ok(saved)) => {
                    *ctrl.settings.borrow_mut() = saved;
                }
                Ok(Err(err)) => {
                    ctrl.status_label.set_text(&format!(
                        "Failed to save completion dialog preference: {err}"
                    ));
                }
                Err(err) => {
                    ctrl.status_label
                        .set_text(&format!("Settings task failed: {err}"));
                }
            }
        });
    }

    fn on_download_completed(self: &Rc<Self>, item: &DownloadItem) {
        self.close_progress_window(&item.id);
        let filename = item.filename.clone();
        let dest_path = item.dest_path.clone();
        self.rt.spawn(async move {
            send_completion_notification(&filename, &dest_path).await;
        });
        self.status_label
            .set_text(&format!("Completed: {}", item.filename));

        if self.settings.borrow().general.show_completion_dialog {
            let ctrl = self.clone();
            show_completion_dialog(
                self.window.upcast_ref::<Window>(),
                item,
                self.rt.clone(),
                move || ctrl.disable_completion_dialog(),
            );
        }
    }

    fn open_or_focus_progress_window(self: &Rc<Self>, id: &str) {
        if let Some(existing) = self.progress_windows.borrow().get(id).cloned() {
            if let Some(view) = self.model.borrow().get(id) {
                apply_view_to_progress_window(&existing, view);
            }
            bring_window_to_front(&existing.window);
            return;
        }
        let Some(view) = self.model.borrow().get(id).cloned() else {
            return;
        };

        let win = Window::builder()
            .application(&self.app)
            .title(format_progress_window_title(&view))
            .default_width(510)
            .resizable(false)
            .build();
        let window_group = isolate_window_in_group(&win);

        let root = GtkBox::new(Orientation::Vertical, 10);
        root.set_margin_top(14);
        root.set_margin_bottom(14);
        root.set_margin_start(14);
        root.set_margin_end(14);

        let grid = Grid::new();
        grid.set_row_spacing(6);
        grid.set_column_spacing(12);

        let url_row = GtkBox::new(Orientation::Horizontal, 6);
        url_row.set_hexpand(true);
        let url_label = Label::new(Some(&view.item.url));
        url_label.set_halign(Align::Start);
        url_label.set_hexpand(true);
        url_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        url_label.set_tooltip_text(Some(&view.item.url));
        let copy_url_btn = Button::with_label("Copy");
        copy_url_btn.add_css_class("flat");
        url_row.append(&url_label);
        url_row.append(&copy_url_btn);

        let make_val_label = |mono: bool| {
            let lbl = Label::new(None);
            lbl.set_halign(Align::Start);
            lbl.set_hexpand(true);
            lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            if mono {
                lbl.add_css_class("lindm-mono");
            }
            lbl
        };

        let status_label = make_val_label(false);
        let size_label = make_val_label(true);
        let downloaded_label = make_val_label(true);
        let speed_label = make_val_label(true);
        let eta_label = make_val_label(true);
        let resumable_label = make_val_label(false);

        attach_kv_row(&grid, 0, "Download URL:", &url_row);
        attach_kv_row(&grid, 1, "Status:", &status_label);
        attach_kv_row(&grid, 2, "File Size:", &size_label);
        attach_kv_row(&grid, 3, "Downloaded:", &downloaded_label);
        attach_kv_row(&grid, 4, "Speed:", &speed_label);
        attach_kv_row(&grid, 5, "Remaining Time:", &eta_label);
        attach_kv_row(&grid, 6, "Resumable:", &resumable_label);
        root.append(&grid);

        let progress_bar = ProgressBar::new();
        progress_bar.add_css_class("lindm-seg-progress");
        progress_bar.set_hexpand(true);
        root.append(&progress_bar);

        let segments_label = Label::new(Some("Segments: 0"));
        segments_label.set_halign(Align::Start);
        segments_label.add_css_class("dim-label");
        segments_label.add_css_class("lindm-numeric");
        root.append(&segments_label);

        let segments_data: Rc<RefCell<(Vec<SegmentSnapshot>, Option<u64>)>> = Rc::new(
            RefCell::new((view.item.segments.clone(), view.item.total_bytes)),
        );
        let segment_strip = DrawingArea::new();
        segment_strip.set_content_height(14);
        segment_strip.set_hexpand(true);
        let strip_data = segments_data.clone();
        segment_strip.set_draw_func(move |_, cr, width, height| {
            let (ref segs, total_opt) = *strip_data.borrow();
            let w = f64::from(width.max(1));
            let h = f64::from(height.max(1));
            cr.set_source_rgba(0.5, 0.5, 0.5, 0.2);
            cr.rectangle(0.0, 0.0, w, h);
            let _ = cr.fill();

            if !segs.is_empty() {
                let total_span = total_opt
                    .filter(|&t| t > 0)
                    .or_else(|| segs.iter().map(|s| s.end_byte).max().filter(|&m| m > 0));
                let seg_count = segs.len() as f64;
                for (i, seg) in segs.iter().enumerate() {
                    let (x0, span_w) = match total_span {
                        Some(total) if seg.end_byte > seg.start_byte => {
                            let sx = (seg.start_byte as f64 / total as f64) * w;
                            let sw = ((seg.end_byte - seg.start_byte) as f64 / total as f64) * w;
                            (sx, sw)
                        }
                        _ => ((i as f64 / seg_count) * w, w / seg_count),
                    };
                    let frac = segment_fraction(seg);
                    let fill_w = (span_w * frac).max(0.0);
                    if seg.completed {
                        cr.set_source_rgba(0.18, 0.62, 0.36, 0.92);
                    } else {
                        cr.set_source_rgba(0.21, 0.52, 0.89, 0.92);
                    }
                    if fill_w > 0.0 {
                        cr.rectangle(x0, 0.0, fill_w, h);
                        let _ = cr.fill();
                    }
                    if i > 0 {
                        cr.set_source_rgba(0.0, 0.0, 0.0, 0.25);
                        cr.set_line_width(1.0);
                        cr.move_to(x0, 0.0);
                        cr.line_to(x0, h);
                        let _ = cr.stroke();
                    }
                }
            }

            cr.set_source_rgba(0.5, 0.5, 0.5, 0.45);
            cr.set_line_width(1.0);
            cr.rectangle(0.5, 0.5, (w - 1.0).max(0.0), (h - 1.0).max(0.0));
            let _ = cr.stroke();
        });
        root.append(&segment_strip);

        root.append(&Separator::new(Orientation::Horizontal));

        let actions = GtkBox::new(Orientation::Horizontal, 8);
        actions.set_halign(Align::End);
        let pause_resume_btn = Button::with_label("Pause");
        let cancel_btn = Button::with_label("Cancel");
        cancel_btn.add_css_class("destructive-action");
        actions.append(&pause_resume_btn);
        actions.append(&cancel_btn);
        root.append(&actions);

        win.set_child(Some(&root));

        let current_status = Rc::new(Cell::new(view.item.status));
        let state = ProgressWindowState {
            window: win.clone(),
            _window_group: window_group,
            url_label: url_label.clone(),
            status_label,
            size_label,
            downloaded_label,
            speed_label,
            eta_label,
            resumable_label,
            progress_bar,
            segments_label,
            segment_strip,
            segments_data,
            pause_resume_btn: pause_resume_btn.clone(),
            current_status: current_status.clone(),
        };
        apply_view_to_progress_window(&state, &view);

        {
            let url_lbl = url_label.clone();
            let ctrl = self.clone();
            copy_url_btn.connect_clicked(move |_| {
                if let Some(display) = gdk::Display::default() {
                    display.clipboard().set_text(&url_lbl.text());
                    ctrl.status_label.set_text("URL copied to clipboard");
                }
            });
        }

        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            let status_cell = current_status.clone();
            pause_resume_btn.connect_clicked(move |_| {
                let pause = matches!(
                    status_cell.get(),
                    PersistedStatus::Downloading | PersistedStatus::Queued
                );
                ctrl.run_single_pause_resume(&dl_id, pause);
            });
        }

        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            let win_cancel = win.clone();
            cancel_btn.connect_clicked(move |_| {
                win_cancel.close();
                ctrl.execute_delete_selected(vec![(dl_id.clone(), false)]);
            });
        }

        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            win.connect_close_request(move |_| {
                ctrl.progress_windows.borrow_mut().remove(&dl_id);
                glib::Propagation::Proceed
            });
        }

        attach_escape_close(&win);
        self.progress_windows
            .borrow_mut()
            .insert(id.to_string(), state);
        bring_window_to_front(&win);
    }

    fn update_progress_window(&self, id: &str) {
        let state = self.progress_windows.borrow().get(id).cloned();
        let Some(state) = state else {
            return;
        };
        if let Some(view) = self.model.borrow().get(id) {
            apply_view_to_progress_window(&state, view);
        }
    }

    fn sync_all_progress_windows(&self) {
        let open_ids: Vec<String> = self.progress_windows.borrow().keys().cloned().collect();
        for id in open_ids {
            let view_opt = self.model.borrow().get(&id).cloned();
            match view_opt {
                Some(view) if view.item.status != PersistedStatus::Completed => {
                    if let Some(state) = self.progress_windows.borrow().get(&id).cloned() {
                        apply_view_to_progress_window(&state, &view);
                    }
                }
                _ => {
                    self.close_progress_window(&id);
                }
            }
        }
    }

    fn close_progress_window(&self, id: &str) {
        if let Some(state) = self.progress_windows.borrow_mut().remove(id) {
            state.window.close();
        }
    }

    fn run_single_pause_resume(self: &Rc<Self>, id: &str, pause: bool) {
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let dl_id = id.to_string();
        let ctrl = self.clone();
        let rt = self.rt.clone();
        glib::MainContext::default().spawn_local(async move {
            let res = rt
                .spawn(async move {
                    if pause {
                        client.pause_download(&dl_id).await
                    } else {
                        client.resume_download(&dl_id).await
                    }
                })
                .await;
            if let Ok(Ok(item)) = res {
                let updated_id = item.id.clone();
                let completed = ctrl.model.borrow_mut().upsert_item(item);
                ctrl.rebuild_or_update_table();
                ctrl.update_progress_window(&updated_id);
                if let Some(done) = completed {
                    ctrl.on_download_completed(&done);
                }
            }
        });
    }

    fn open_selected_properties(self: &Rc<Self>) {
        let id = {
            let ids = self.selected_ids.borrow();
            if ids.len() != 1 {
                return;
            }
            ids[0].clone()
        };
        self.open_properties_dialog(&id);
    }

    fn open_properties_dialog(self: &Rc<Self>, id: &str) {
        if let Some(existing) = self.properties_dialog.borrow().as_ref() {
            existing.present();
            return;
        }
        let Some(view) = self.model.borrow().get(id).cloned() else {
            return;
        };
        let item = view.item;

        let dialog = Window::builder()
            .title("Download Properties")
            .transient_for(&self.window)
            .modal(true)
            .default_width(540)
            .resizable(true)
            .build();

        let root = GtkBox::new(Orientation::Vertical, 10);
        root.set_margin_top(14);
        root.set_margin_bottom(14);
        root.set_margin_start(14);
        root.set_margin_end(14);

        let header_lbl = Label::new(Some(&item.filename));
        header_lbl.set_halign(Align::Start);
        header_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        header_lbl.set_tooltip_text(Some(&item.filename));
        header_lbl.add_css_class("lindm-prop-title");
        root.append(&header_lbl);
        root.append(&Separator::new(Orientation::Horizontal));

        let grid = Grid::new();
        grid.set_row_spacing(8);
        grid.set_column_spacing(12);

        let size_text = match item.total_bytes {
            Some(total) => format_exact_bytes(total),
            None if item.downloaded_bytes > 0 => {
                format!(
                    "Unknown ({} downloaded)",
                    format_exact_bytes(item.downloaded_bytes)
                )
            }
            None => "Unknown".to_string(),
        };
        let size_lbl = Label::new(Some(&size_text));
        size_lbl.set_halign(Align::Start);
        size_lbl.set_selectable(true);
        size_lbl.add_css_class("lindm-mono");

        let status_box = GtkBox::new(Orientation::Vertical, 2);
        let status_text = match item.status {
            PersistedStatus::Completed if item.file_missing => "File missing",
            PersistedStatus::Completed => "Completed",
            PersistedStatus::Downloading => "Downloading",
            PersistedStatus::Queued => "Queued",
            PersistedStatus::Paused => "Paused",
            PersistedStatus::Failed => "Failed",
        };
        let status_lbl = Label::new(Some(status_text));
        if item.status == PersistedStatus::Completed && item.file_missing {
            status_lbl.add_css_class("warning");
        }
        status_lbl.set_halign(Align::Start);
        status_box.append(&status_lbl);
        if item.status == PersistedStatus::Failed {
            if let Some(err) = &item.last_error {
                let err_lbl = Label::new(Some(err));
                err_lbl.set_halign(Align::Start);
                err_lbl.set_wrap(true);
                err_lbl.add_css_class("error");
                status_box.append(&err_lbl);
            }
        }

        let saved_row = GtkBox::new(Orientation::Horizontal, 6);
        saved_row.set_hexpand(true);
        let saved_entry = Entry::new();
        saved_entry.set_text(&item.dest_path.to_string_lossy());
        saved_entry.set_editable(false);
        saved_entry.set_hexpand(true);
        let open_folder_btn = Button::with_label("Open Folder");
        saved_row.append(&saved_entry);
        saved_row.append(&open_folder_btn);
        if item.status == PersistedStatus::Completed {
            let open_file_btn = Button::with_label("Open File");
            open_file_btn.set_sensitive(!item.file_missing);
            let file_path = item.dest_path.clone();
            let rt_file = self.rt.clone();
            open_file_btn.connect_clicked(move |_| {
                let path = file_path.clone();
                rt_file.spawn(async move {
                    open_with_default_app(&path).await;
                });
            });
            saved_row.append(&open_file_btn);
        }
        {
            let folder_path = item
                .dest_path
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| item.dest_path.clone());
            let rt_folder = self.rt.clone();
            open_folder_btn.connect_clicked(move |_| {
                let path = folder_path.clone();
                rt_folder.spawn(async move {
                    open_with_default_app(&path).await;
                });
            });
        }

        let mut row_idx = 0;
        attach_kv_row(&grid, row_idx, "File Size:", &size_lbl);
        row_idx += 1;
        attach_kv_row(&grid, row_idx, "Status:", &status_box);
        row_idx += 1;
        attach_kv_row(&grid, row_idx, "Saved To:", &saved_row);
        row_idx += 1;

        if let Some(temp_path) = &item.temp_path {
            let temp_entry = Entry::new();
            temp_entry.set_text(&temp_path.to_string_lossy());
            temp_entry.set_editable(false);
            temp_entry.set_hexpand(true);
            attach_kv_row(&grid, row_idx, "Temp Path:", &temp_entry);
            row_idx += 1;
        }

        let url_editable = matches!(
            item.status,
            PersistedStatus::Paused | PersistedStatus::Failed
        );
        let url_row = GtkBox::new(Orientation::Horizontal, 6);
        url_row.set_hexpand(true);
        let url_entry = Entry::new();
        url_entry.set_text(&item.url);
        url_entry.set_editable(url_editable);
        url_entry.set_hexpand(true);
        url_row.append(&url_entry);
        if !url_editable {
            let copy_btn = Button::with_label("Copy");
            let url_copy = item.url.clone();
            let ctrl_copy = self.clone();
            copy_btn.connect_clicked(move |_| {
                if let Some(display) = gdk::Display::default() {
                    display.clipboard().set_text(&url_copy);
                    ctrl_copy.status_label.set_text("URL copied to clipboard");
                }
            });
            url_row.append(&copy_btn);
        }
        attach_kv_row(&grid, row_idx, "URL:", &url_row);
        row_idx += 1;

        let url_err_lbl = Label::new(None);
        url_err_lbl.set_halign(Align::Start);
        url_err_lbl.set_wrap(true);
        url_err_lbl.add_css_class("error");
        url_err_lbl.set_visible(false);
        if url_editable {
            grid.attach(&url_err_lbl, 1, row_idx, 1, 1);
            row_idx += 1;
        }

        let referer_val = item
            .referer
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let referer_row = GtkBox::new(Orientation::Horizontal, 6);
        referer_row.set_hexpand(true);
        let referer_entry = Entry::new();
        referer_entry.set_text(referer_val.unwrap_or("-"));
        referer_entry.set_editable(false);
        referer_entry.set_hexpand(true);
        referer_row.append(&referer_entry);
        if let Some(ref_url) = referer_val {
            if validate_download_url(ref_url).is_ok() {
                let show_page_btn = Button::with_label("Show Page");
                let ref_owned = ref_url.to_string();
                let rt_ref = self.rt.clone();
                show_page_btn.connect_clicked(move |_| {
                    let target = ref_owned.clone();
                    rt_ref.spawn(async move {
                        open_http_url(&target).await;
                    });
                });
                referer_row.append(&show_page_btn);
            }
        }
        attach_kv_row(&grid, row_idx, "Page URL:", &referer_row);
        row_idx += 1;

        let added_lbl = Label::new(Some(&format_local_timestamp(item.created_at)));
        added_lbl.set_halign(Align::Start);
        added_lbl.add_css_class("lindm-mono");
        attach_kv_row(&grid, row_idx, "Added On:", &added_lbl);
        row_idx += 1;

        let updated_lbl = Label::new(Some(&format_local_timestamp(item.updated_at)));
        updated_lbl.set_halign(Align::Start);
        updated_lbl.add_css_class("lindm-mono");
        attach_kv_row(&grid, row_idx, "Last Try / Updated:", &updated_lbl);

        root.append(&grid);
        root.append(&Separator::new(Orientation::Horizontal));

        let footer = GtkBox::new(Orientation::Horizontal, 8);
        footer.set_halign(Align::End);

        let save_btn = Button::with_label("Save");
        save_btn.add_css_class("suggested-action");
        if url_editable {
            save_btn.set_sensitive(false);
            footer.append(&save_btn);

            let orig_url = item.url.clone();
            let err_lbl_chg = url_err_lbl.clone();
            let save_btn_chg = save_btn.clone();
            url_entry.connect_changed(move |entry| {
                let text = entry.text().trim().to_string();
                if text == orig_url {
                    err_lbl_chg.set_visible(false);
                    save_btn_chg.set_sensitive(false);
                } else if let Err(err) = validate_download_url(&text) {
                    err_lbl_chg.set_text(&err.to_string());
                    err_lbl_chg.set_visible(true);
                    save_btn_chg.set_sensitive(false);
                } else {
                    err_lbl_chg.set_visible(false);
                    save_btn_chg.set_sensitive(true);
                }
            });

            let ctrl_save = self.clone();
            let dl_id = item.id.clone();
            let entry_save = url_entry.clone();
            let err_save = url_err_lbl.clone();
            let dlg_save = dialog.clone();
            let save_btn_click = save_btn.clone();
            save_btn.connect_clicked(move |_| {
                let new_url = entry_save.text().trim().to_string();
                if let Err(err) = validate_download_url(&new_url) {
                    err_save.set_text(&err.to_string());
                    err_save.set_visible(true);
                    return;
                }
                let Some(client) = ctrl_save.client.borrow().clone() else {
                    err_save.set_text("Not connected to LinDM.");
                    err_save.set_visible(true);
                    return;
                };
                save_btn_click.set_sensitive(false);
                let rt_save = ctrl_save.rt.clone();
                let ctrl_done = ctrl_save.clone();
                let dl_id_req = dl_id.clone();
                let err_done = err_save.clone();
                let dlg_done = dlg_save.clone();
                let btn_done = save_btn_click.clone();
                glib::MainContext::default().spawn_local(async move {
                    let res = rt_save
                        .spawn(
                            async move { client.update_download_url(&dl_id_req, &new_url).await },
                        )
                        .await;
                    match res {
                        Ok(Ok(updated)) => {
                            let updated_id = updated.id.clone();
                            ctrl_done.model.borrow_mut().upsert_item(updated);
                            ctrl_done.rebuild_or_update_table();
                            ctrl_done.update_progress_window(&updated_id);
                            ctrl_done.status_label.set_text("Download URL updated");
                            dlg_done.close();
                        }
                        Ok(Err(err)) => {
                            err_done.set_text(&err.to_string());
                            err_done.set_visible(true);
                            btn_done.set_sensitive(true);
                        }
                        Err(err) => {
                            err_done.set_text(&format!("Update task failed: {err}"));
                            err_done.set_visible(true);
                            btn_done.set_sensitive(true);
                        }
                    }
                });
            });
        }

        let ok_btn = Button::with_label("OK");
        let dlg_ok = dialog.clone();
        ok_btn.connect_clicked(move |_| dlg_ok.close());
        footer.append(&ok_btn);
        root.append(&footer);

        let ctrl_close = self.clone();
        dialog.connect_close_request(move |_| {
            *ctrl_close.properties_dialog.borrow_mut() = None;
            glib::Propagation::Proceed
        });
        *self.properties_dialog.borrow_mut() = Some(dialog.clone());
        dialog.set_child(Some(&root));
        attach_escape_close(&dialog);
        dialog.present();
    }
}

fn attach_kv_row(grid: &Grid, row: i32, key: &str, widget: &impl IsA<gtk4::Widget>) {
    let key_lbl = Label::new(Some(key));
    key_lbl.set_halign(Align::End);
    key_lbl.set_valign(Align::Start);
    key_lbl.add_css_class("lindm-kv-key");
    key_lbl.add_css_class("dim-label");
    grid.attach(&key_lbl, 0, row, 1, 1);
    grid.attach(widget, 1, row, 1, 1);
}

fn apply_view_to_progress_window(state: &ProgressWindowState, view: &DownloadView) {
    state
        .window
        .set_title(Some(&format_progress_window_title(view)));
    state.url_label.set_text(&view.item.url);
    state.url_label.set_tooltip_text(Some(&view.item.url));

    let status_text = if view.verifying {
        "Verifying...".to_string()
    } else {
        match view.item.status {
            PersistedStatus::Downloading => "Downloading...".to_string(),
            PersistedStatus::Queued => "Queued".to_string(),
            PersistedStatus::Paused => "Paused".to_string(),
            PersistedStatus::Completed => "Completed".to_string(),
            PersistedStatus::Failed => match &view.item.last_error {
                Some(err) => format!("Error: {err}"),
                None => "Error".to_string(),
            },
        }
    };
    state.status_label.set_text(&status_text);

    let size_text = match view.item.total_bytes {
        Some(total) => format_bytes_precise(total),
        None => "Unknown".to_string(),
    };
    state.size_label.set_text(&size_text);

    let downloaded_text = match view.progress_fraction() {
        Some(frac) => format!(
            "{} ({:.2}%)",
            format_bytes_precise(view.item.downloaded_bytes),
            (frac * 100.0).clamp(0.0, 100.0)
        ),
        None => format_bytes_precise(view.item.downloaded_bytes),
    };
    state.downloaded_label.set_text(&downloaded_text);

    let speed_text = if view.item.status == PersistedStatus::Downloading {
        format_speed_precise(view.speed_bps)
    } else {
        "-".to_string()
    };
    state.speed_label.set_text(&speed_text);

    let eta_text = if view.item.status == PersistedStatus::Downloading {
        format_eta_verbose(view.eta_seconds)
    } else {
        "-".to_string()
    };
    state.eta_label.set_text(&eta_text);

    state
        .resumable_label
        .set_text(if view.item.resumable { "Yes" } else { "No" });

    match view.progress_fraction() {
        Some(frac) => state.progress_bar.set_fraction(frac),
        None => state.progress_bar.pulse(),
    }

    state
        .segments_label
        .set_text(&format!("Segments: {}", view.item.segments.len()));
    *state.segments_data.borrow_mut() = (view.item.segments.clone(), view.item.total_bytes);
    state.segment_strip.queue_draw();

    state.current_status.set(view.item.status);
    match view.item.status {
        PersistedStatus::Downloading | PersistedStatus::Queued => {
            state.pause_resume_btn.set_label("Pause");
            state.pause_resume_btn.set_sensitive(true);
        }
        PersistedStatus::Paused | PersistedStatus::Failed => {
            state.pause_resume_btn.set_label("Resume");
            state.pause_resume_btn.set_sensitive(true);
        }
        PersistedStatus::Completed => {
            state.pause_resume_btn.set_label("Completed");
            state.pause_resume_btn.set_sensitive(false);
        }
    }
}

fn format_local_timestamp(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "-".to_string();
    }
    if let Ok(dt) = glib::DateTime::from_unix_local(unix_secs) {
        if let Ok(formatted) = dt.format("%Y-%m-%d %H:%M:%S") {
            return formatted.to_string();
        }
    }
    lindm_client::format_timestamp_utc(unix_secs)
}

fn build_table_header(cols: &ColumnGroups) -> GtkBox {
    let header = GtkBox::new(Orientation::Horizontal, 10);
    header.add_css_class("lindm-table-header");

    let name_lbl = Label::new(Some("Filename"));
    name_lbl.set_halign(Align::Start);
    name_lbl.set_hexpand(true);

    let size_lbl = Label::new(Some("Size"));
    size_lbl.set_halign(Align::End);
    size_lbl.set_width_chars(10);
    cols.size.add_widget(&size_lbl);

    let progress_lbl = Label::new(Some("Status / Progress"));
    progress_lbl.set_halign(Align::Start);
    progress_lbl.set_width_chars(20);
    cols.progress.add_widget(&progress_lbl);

    let speed_lbl = Label::new(Some("Speed"));
    speed_lbl.set_halign(Align::End);
    speed_lbl.set_width_chars(11);
    cols.speed.add_widget(&speed_lbl);

    let eta_lbl = Label::new(Some("ETA"));
    eta_lbl.set_halign(Align::End);
    eta_lbl.set_width_chars(8);
    cols.eta.add_widget(&eta_lbl);

    let conn_lbl = Label::new(Some("Conns"));
    conn_lbl.set_halign(Align::End);
    conn_lbl.set_width_chars(6);
    cols.connections.add_widget(&conn_lbl);

    header.append(&name_lbl);
    header.append(&size_lbl);
    header.append(&progress_lbl);
    header.append(&speed_lbl);
    header.append(&eta_lbl);
    header.append(&conn_lbl);
    header
}

fn create_download_row(cols: &ColumnGroups, view: &DownloadView) -> DownloadRowWidgets {
    let row = ListBoxRow::new();
    row.set_widget_name(&view.item.id);
    row.add_css_class("lindm-row");

    let container = GtkBox::new(Orientation::Horizontal, 10);

    let filename = Label::new(None);
    filename.set_halign(Align::Start);
    filename.set_hexpand(true);
    filename.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);

    let size = Label::new(None);
    size.set_halign(Align::End);
    size.add_css_class("lindm-numeric");
    cols.size.add_widget(&size);

    let progress_cell = GtkBox::new(Orientation::Vertical, 2);
    progress_cell.set_valign(Align::Center);
    let progress_bar = ProgressBar::new();
    progress_bar.add_css_class("lindm-progress");
    let status = Label::new(None);
    status.set_halign(Align::Start);
    status.add_css_class("dim-label");
    status.add_css_class("lindm-numeric");
    progress_cell.append(&progress_bar);
    progress_cell.append(&status);
    cols.progress.add_widget(&progress_cell);

    let speed = Label::new(None);
    speed.set_halign(Align::End);
    speed.add_css_class("lindm-numeric");
    cols.speed.add_widget(&speed);

    let eta = Label::new(None);
    eta.set_halign(Align::End);
    eta.add_css_class("lindm-numeric");
    cols.eta.add_widget(&eta);

    let connections = Label::new(None);
    connections.set_halign(Align::End);
    connections.add_css_class("lindm-numeric");
    cols.connections.add_widget(&connections);

    container.append(&filename);
    container.append(&size);
    container.append(&progress_cell);
    container.append(&speed);
    container.append(&eta);
    container.append(&connections);

    row.set_child(Some(&container));

    let widgets = DownloadRowWidgets {
        row,
        filename,
        size,
        progress_bar,
        status,
        speed,
        eta,
        connections,
        last_filename: RefCell::new(String::new()),
        last_dest_path: RefCell::new(PathBuf::new()),
        last_error_tip: RefCell::new(None),
    };
    apply_view_to_row(&widgets, view);
    widgets
}

fn apply_view_to_row(w: &DownloadRowWidgets, view: &DownloadView) {
    {
        let mut last_name = w.last_filename.borrow_mut();
        if *last_name != view.item.filename {
            w.filename.set_text(&view.item.filename);
            last_name.clone_from(&view.item.filename);
        }
    }
    {
        let mut last_dest = w.last_dest_path.borrow_mut();
        if *last_dest != view.item.dest_path {
            w.filename
                .set_tooltip_text(Some(&view.item.dest_path.to_string_lossy()));
            last_dest.clone_from(&view.item.dest_path);
        }
    }

    let size_text = match view.item.total_bytes {
        Some(total) => format_bytes(total),
        None if view.item.downloaded_bytes > 0 => format_bytes(view.item.downloaded_bytes),
        None => "Unknown".to_string(),
    };
    w.size.set_text(&size_text);

    match view.progress_fraction() {
        Some(frac) => w.progress_bar.set_fraction(frac),
        None => w.progress_bar.pulse(),
    }
    w.status.set_text(&format_status_label(view));
    if view.item.status == PersistedStatus::Completed && view.item.file_missing {
        w.status.add_css_class("warning");
    } else {
        w.status.remove_css_class("warning");
    }
    let error_tip = (view.item.status == PersistedStatus::Failed)
        .then_some(view.item.last_error.as_deref())
        .flatten();
    {
        let mut last_tip = w.last_error_tip.borrow_mut();
        if last_tip.as_deref() != error_tip {
            w.row.set_tooltip_text(error_tip);
            w.status.set_tooltip_text(error_tip);
            *last_tip = error_tip.map(ToOwned::to_owned);
        }
    }

    let speed_text = if view.item.status == PersistedStatus::Downloading {
        format_speed_precise(view.speed_bps)
    } else {
        "-".to_string()
    };
    w.speed.set_text(&speed_text);

    let eta_text = if view.item.status == PersistedStatus::Downloading {
        if view.eta_seconds.is_some() {
            format_eta(view.eta_seconds)
        } else {
            "-".to_string()
        }
    } else {
        "-".to_string()
    };
    w.eta.set_text(&eta_text);

    let conn_text = if view.item.status == PersistedStatus::Downloading {
        let active = view.active_connections();
        let total = view.item.segments.len().max(active);
        format!("{active}/{total}")
    } else if !view.item.segments.is_empty() {
        format!("0/{}", view.item.segments.len())
    } else {
        "-".to_string()
    };
    w.connections.set_text(&conn_text);
}

fn create_segment_row() -> SegmentRowWidgets {
    let container = GtkBox::new(Orientation::Horizontal, 8);
    container.set_valign(Align::Center);

    let id_label = Label::new(None);
    id_label.set_halign(Align::Start);
    id_label.set_width_chars(8);
    id_label.add_css_class("lindm-numeric");

    let range_label = Label::new(None);
    range_label.set_halign(Align::Start);
    range_label.set_width_chars(22);
    range_label.add_css_class("dim-label");
    range_label.add_css_class("lindm-numeric");

    let progress_bar = ProgressBar::new();
    progress_bar.set_hexpand(true);
    progress_bar.set_valign(Align::Center);
    progress_bar.add_css_class("lindm-seg-progress");

    let detail_label = Label::new(None);
    detail_label.set_halign(Align::End);
    detail_label.set_width_chars(16);
    detail_label.add_css_class("lindm-numeric");

    container.append(&id_label);
    container.append(&range_label);
    container.append(&progress_bar);
    container.append(&detail_label);

    SegmentRowWidgets {
        container,
        id_label,
        range_label,
        progress_bar,
        detail_label,
    }
}

fn apply_segment_to_row(w: &SegmentRowWidgets, seg: &SegmentSnapshot) {
    w.id_label
        .set_text(&format!("Conn #{}", seg.segment_id + 1));

    let range_text = if seg.end_byte > seg.start_byte {
        format!(
            "{} – {}",
            format_bytes(seg.start_byte),
            format_bytes(seg.end_byte)
        )
    } else {
        format!("{} – stream", format_bytes(seg.start_byte))
    };
    w.range_label.set_text(&range_text);

    let frac = segment_fraction(seg);
    w.progress_bar.set_fraction(frac);

    let done = seg.written_byte.saturating_sub(seg.start_byte);
    let detail = if seg.completed {
        format!("{} • Done", format_bytes(done))
    } else if seg.end_byte > seg.start_byte {
        format!("{:.0}% ({})", frac * 100.0, format_bytes(done))
    } else {
        format!("{} • Active", format_bytes(done))
    };
    w.detail_label.set_text(&detail);
}

fn show_completion_dialog<F>(
    parent: &Window,
    item: &DownloadItem,
    rt: Arc<tokio::runtime::Runtime>,
    on_never_show: F,
) where
    F: Fn() + 'static,
{
    let dialog = Window::builder()
        .title("Download Complete")
        .transient_for(parent)
        .modal(false)
        .default_width(420)
        .resizable(false)
        .build();

    let root = GtkBox::new(Orientation::Vertical, 10);
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);

    let title = Label::new(Some(&item.filename));
    title.set_halign(Align::Start);
    title.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);

    let size_info = item
        .total_bytes
        .or(Some(item.downloaded_bytes))
        .map(format_bytes)
        .unwrap_or_else(|| "Unknown size".to_string());
    let detail = Label::new(Some(&format!(
        "{size_info} • Saved to {}",
        item.dest_path.display()
    )));
    detail.set_halign(Align::Start);
    detail.set_wrap(true);
    detail.add_css_class("dim-label");

    let never_show_cb = CheckButton::with_label("Never show this again");
    never_show_cb.set_halign(Align::Start);

    root.append(&title);
    root.append(&detail);
    root.append(&never_show_cb);
    root.append(&Separator::new(Orientation::Horizontal));

    let actions = GtkBox::new(Orientation::Horizontal, 8);
    actions.set_halign(Align::End);

    let open_file_btn = Button::with_label("Open File");
    open_file_btn.add_css_class("suggested-action");
    let open_folder_btn = Button::with_label("Open Folder");
    let close_btn = Button::with_label("Close");

    actions.append(&open_file_btn);
    actions.append(&open_folder_btn);
    actions.append(&close_btn);
    root.append(&actions);

    dialog.set_child(Some(&root));

    let handled_close = Cell::new(false);
    let cb_close = never_show_cb.clone();
    dialog.connect_close_request(move |_| {
        if !handled_close.replace(true) && cb_close.is_active() {
            on_never_show();
        }
        glib::Propagation::Proceed
    });

    let file_path = item.dest_path.clone();
    let dlg_open_file = dialog.clone();
    let rt_file = rt.clone();
    open_file_btn.connect_clicked(move |_| {
        let path = file_path.clone();
        rt_file.spawn(async move {
            open_with_default_app(&path).await;
        });
        dlg_open_file.close();
    });

    let folder_path = item
        .dest_path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| item.dest_path.clone());
    let dlg_open_folder = dialog.clone();
    open_folder_btn.connect_clicked(move |_| {
        let path = folder_path.clone();
        rt.spawn(async move {
            open_with_default_app(&path).await;
        });
        dlg_open_folder.close();
    });

    let dlg_close = dialog.clone();
    close_btn.connect_clicked(move |_| dlg_close.close());

    attach_escape_close(&dialog);
    dialog.present();
}

fn non_empty_trimmed(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn open_external_url(raw_url: &str) {
    let trimmed = raw_url.trim();
    if validate_download_url(trimmed).is_err() {
        return;
    }
    let _ = std::process::Command::new("xdg-open")
        .arg(trimmed)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}
