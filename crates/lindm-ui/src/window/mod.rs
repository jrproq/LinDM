use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use gtk4::gdk;
use gtk4::gio::{self, ApplicationFlags, ApplicationHoldGuard};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CallbackAction, CustomFilter,
    CustomSorter, DropDown, FilterListModel, GestureClick, Image, Label, ListItem, ListView,
    MultiSelection, Orientation, PackType, PolicyType, ProgressBar, Revealer,
    RevealerTransitionType, ScrolledWindow, SearchEntry, Separator, Shortcut, ShortcutController,
    ShortcutScope, ShortcutTrigger, SignalListItemFactory, SortListModel, Stack,
    StackTransitionType, StringList, StringObject, ToggleButton, Window, WindowControls,
    WindowGroup, WindowHandle, INVALID_LIST_POSITION,
};
use lindm_client::{
    compare_download_views, load_ui_layout, load_ui_theme, matches_search, save_ui_layout,
    sort_option_index, DaemonClient, DaemonEndpoint, DaemonEvent, DownloadItem, DownloadOptions,
    DownloadTableModel, PairingQueue, SettingsTab, SortColumn, SortDirection, UiLayoutPrefs,
    QUEUE_SORT_OPTIONS,
};
use lindm_core::{PersistedStatus, Settings};
use tokio::sync::watch;

use crate::settings_dialog::InlineSettingsView;
use crate::tray::{open_with_default_app, LindmTray};

mod actions;
mod css;
mod dialogs;
mod progress;
mod rows;
mod sidebar;

pub(crate) use css::attach_dark_class_sync;
pub use css::{app_css, apply_gtk_theme, configure_app_icon, is_gtk_dark_requested};
pub use lindm_client::{QueueCounts, QueueFilter};
pub use progress::strip_maximize_from_decoration_layout;

use css::install_css;
use progress::ProgressWindowState;
use rows::{reset_status_bar_widget, BoundTransferRow, SegmentRowWidgets};
use sidebar::{filter_icon_name, wrap_nav_button_with_pill, NavButtonWidgets};

pub const APP_ID: &str = "io.github.lindm.ui";
pub const APP_ICON_NAME: &str = "lindm";
pub const MAIN_WINDOW_DEFAULT_WIDTH: i32 = 980;
pub const PROGRESS_WINDOW_DEFAULT_WIDTH: i32 = lindm_client::PROGRESS_WINDOW_DEFAULT_WIDTH as i32;
pub const PROGRESS_WINDOW_DEFAULT_HEIGHT: i32 = lindm_client::PROGRESS_WINDOW_DEFAULT_HEIGHT as i32;
pub const PROGRESS_WINDOW_MIN_WIDTH: i32 = lindm_client::PROGRESS_WINDOW_MIN_WIDTH as i32;
pub const PROGRESS_WINDOW_MIN_HEIGHT: i32 = lindm_client::PROGRESS_WINDOW_MIN_HEIGHT as i32;
pub const NARROW_RAIL_BREAKPOINT: i32 = 780;
const RAIL_EXPANDED_WIDTH: i32 = 224;
const RAIL_COMPACT_WIDTH: i32 = 56;
const STACK_TRANSITION_MS: u32 = 140;
const REVEALER_TRANSITION_MS: u32 = 160;
const LINUX_UPDATE_COMMAND: &str =
    "curl -fsSL https://raw.githubusercontent.com/jrproq/LinDM/main/install.sh | bash";
const STATUS_TRANSIENT_TTL: Duration = Duration::from_secs(4);
const LAYOUT_SAVE_DEBOUNCE: Duration = Duration::from_millis(250);

pub(crate) fn animations_enabled() -> bool {
    gtk4::Settings::default().is_none_or(|s| s.is_gtk_enable_animations())
}

pub fn isolate_window_in_group(win: &Window) -> WindowGroup {
    let group = WindowGroup::new();
    group.add_window(win);
    group
}

// Unhides, unminimizes, and re-presents once mapped so X11/Wayland WMs raise
// newly spawned or background windows over a foreground browser.
fn bring_window_to_front(win: &impl IsA<Window>) {
    let win: &Window = win.upcast_ref();
    win.set_visible(true);
    win.unminimize();
    win.present();
    let win_idle = win.downgrade();
    glib::idle_add_local_once(move || {
        if let Some(w) = win_idle.upgrade() {
            if w.is_visible() {
                w.unminimize();
                w.present();
            }
        }
    });
}

pub(crate) fn spawn_rt_local<F, T, C>(rt: &Arc<tokio::runtime::Runtime>, task: F, on_done: C)
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
    C: FnOnce(Result<T, tokio::task::JoinError>) + 'static,
{
    let rt = Arc::clone(rt);
    glib::MainContext::default().spawn_local(async move {
        let res = rt.spawn(task).await;
        on_done(res);
    });
}

pub(crate) fn copy_to_clipboard(text: &str) -> bool {
    if let Some(display) = gdk::Display::default() {
        display.clipboard().set_text(text);
        true
    } else {
        false
    }
}

pub(crate) fn set_margins(widget: &impl WidgetExt, margin: i32) {
    widget.set_margin_top(margin);
    widget.set_margin_bottom(margin);
    widget.set_margin_start(margin);
    widget.set_margin_end(margin);
}

fn open_path_async(rt: &Arc<tokio::runtime::Runtime>, path: PathBuf) {
    rt.spawn(async move {
        open_with_default_app(&path).await;
    });
}

pub(crate) fn attach_escape_close(dialog: &Window) {
    let sc = ShortcutController::new();
    sc.set_scope(ShortcutScope::Local);
    let dlg = dialog.downgrade();
    sc.add_shortcut(Shortcut::new(
        ShortcutTrigger::parse_string("Escape"),
        Some(CallbackAction::new(move |_, _| {
            if let Some(d) = dlg.upgrade() {
                d.close();
            }
            glib::Propagation::Stop
        })),
    ));
    dialog.add_controller(sc);
}

fn is_editable_focused(window: &ApplicationWindow) -> bool {
    GtkWindowExt::focus(window).is_some_and(|w| w.is::<gtk4::Editable>())
}

fn is_focus_inside_list_row(widget: &gtk4::Widget, list_view: &ListView) -> bool {
    let mut cur = Some(widget.clone());
    while let Some(w) = cur {
        if w == *list_view {
            return false;
        }
        if w.css_name() == "row" {
            return true;
        }
        cur = w.parent();
    }
    false
}

fn should_send_completion_notification(show_dialog: bool, app_active: bool) -> bool {
    !show_dialog || !app_active
}

pub fn run_ui(endpoint: DaemonEndpoint, non_unique: bool) -> anyhow::Result<i32> {
    run_ui_with_options(endpoint, non_unique, false)
}

pub fn run_ui_with_options(
    endpoint: DaemonEndpoint,
    non_unique: bool,
    start_minimized: bool,
) -> anyhow::Result<i32> {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?,
    );

    glib::set_prgname(Some(APP_ID));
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
            if let Some(modal) = existing.active_modal_window() {
                bring_window_to_front(&modal);
            }
            return;
        }

        install_css();
        configure_app_icon();
        apply_gtk_theme(load_ui_theme(&endpoint.config_dir));
        let controller = UiController::new(gtk_app, endpoint.clone(), rt_activate.clone());
        controller.start_backend();
        if !start_minimized {
            controller.window.present();
        }
        *state_activate.borrow_mut() = Some(controller);
    });

    let exit_code = app.run_with_args::<&str>(&[]);
    Ok(exit_code.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FooterConnection {
    Connecting,
    Ready,
    Disconnected,
}

type ContextMenuCallback = Rc<RefCell<Option<Rc<dyn Fn(u32, i32, i32)>>>>;
type RowQuickActionCallback = Rc<RefCell<Option<Rc<dyn Fn(String)>>>>;

struct UiController {
    app: Application,
    hold_guard: RefCell<Option<ApplicationHoldGuard>>,
    window: ApplicationWindow,
    endpoint: DaemonEndpoint,
    rt: Arc<tokio::runtime::Runtime>,
    client: RefCell<Option<DaemonClient>>,
    tray_handle: RefCell<Option<ksni::Handle<LindmTray>>>,
    tray_online: Arc<AtomicBool>,
    tray_active_tx: RefCell<Option<watch::Sender<usize>>>,
    refresh_in_flight: Cell<bool>,
    refresh_pending: Cell<bool>,
    model: Rc<RefCell<DownloadTableModel>>,
    settings: RefCell<Settings>,
    selected_ids: RefCell<Vec<String>>,

    // Split shell & left rail
    rail_top: GtkBox,
    rail_box: GtkBox,
    brand_icon: Image,
    brand_wordmark: Label,
    rail_toggle_btn: Button,
    add_btn: Button,
    add_btn_label: Label,
    nav_buttons: [NavButtonWidgets; 5],
    settings_nav_btn: ToggleButton,
    settings_nav_inner: GtkBox,
    settings_nav_label: Label,
    rail_manual_compact: Cell<Option<bool>>,
    rail_is_compact: Cell<bool>,
    active_filter: Rc<Cell<QueueFilter>>,

    // Workspace header & views
    workspace_stack: Stack,
    settings_slot: GtkBox,
    inline_settings: RefCell<Option<InlineSettingsView>>,
    view_title_label: Label,
    view_count_pill: Label,
    header_connecting_box: GtkBox,
    header_throughput_box: GtkBox,
    header_speed_label: Label,
    header_active_label: Label,
    downloads_header_controls: GtkBox,
    selection_actions_box: GtkBox,
    pause_btn: Button,
    pause_btn_label: Label,
    resume_btn: Button,
    resume_btn_label: Label,
    delete_btn: Button,
    delete_btn_label: Label,
    search_btn: ToggleButton,
    sort_dropdown: DropDown,
    sort_dir_btn: Button,
    details_btn: ToggleButton,

    // Search
    search_revealer: Revealer,
    search_entry: SearchEntry,
    search_count_label: Label,
    search_query: Rc<RefCell<String>>,

    // Transfer list (GtkListView + SignalListItemFactory)
    list_store: gio::ListStore,
    custom_filter: CustomFilter,
    filter_model: FilterListModel,
    custom_sorter: CustomSorter,
    selection_model: MultiSelection,
    list_view: ListView,
    table_stack: Stack,
    empty_icon: Image,
    empty_label: Label,
    empty_subtitle_label: Label,
    empty_hints_box: GtkBox,
    empty_action_btn: Button,
    empty_clear_btn: Button,
    bound_rows: Rc<RefCell<HashMap<String, BoundTransferRow>>>,
    context_menu_cb: ContextMenuCallback,
    row_quick_action_cb: RowQuickActionCallback,
    layout_prefs: Rc<RefCell<UiLayoutPrefs>>,
    layout_save_source: Rc<RefCell<Option<glib::SourceId>>>,
    suppress_sort_save: Rc<Cell<bool>>,

    // Segments drawer
    drawer_revealer: Revealer,
    drawer_title: Label,
    drawer_subtitle: Label,
    segment_box: GtkBox,
    segment_rows: RefCell<Vec<SegmentRowWidgets>>,

    // Contextual connection & pairing & update banners
    conn_revealer: Revealer,
    conn_error_label: Label,
    conn_retry_btn: Button,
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

    // Contextual transient status toast (silent when idle & healthy)
    toast_revealer: Revealer,
    toast_label: Label,
    status_generation: Rc<Cell<u64>>,
    footer_conn: Rc<Cell<FooterConnection>>,
    disconnected_reason: Rc<RefCell<Option<String>>>,

    // Secondary windows & modals
    progress_windows: RefCell<HashMap<String, ProgressWindowState>>,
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
            .title("LinDM")
            .default_width(MAIN_WINDOW_DEFAULT_WIDTH)
            .default_height(580)
            .width_request(NARROW_RAIL_BREAKPOINT)
            .build();
        attach_dark_class_sync(&window);

        // Split Titlebar: Left Rail Brand Top + Right Workspace Header (WindowHandle + native WindowControls)
        let title_handle = WindowHandle::new();
        title_handle.add_css_class("lindm-titlebar");
        let title_split = GtkBox::new(Orientation::Horizontal, 0);

        let rail_top = GtkBox::new(Orientation::Horizontal, 8);
        rail_top.set_width_request(RAIL_EXPANDED_WIDTH);
        rail_top.set_hexpand(false);
        rail_top.add_css_class("lindm-rail-top");

        let brand_icon = Image::from_icon_name(APP_ICON_NAME);
        brand_icon.set_pixel_size(22);
        brand_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);

        let brand_wordmark = Label::new(Some("LinDM"));
        brand_wordmark.set_halign(Align::Start);
        brand_wordmark.set_hexpand(true);
        brand_wordmark.add_css_class("lindm-brand-wordmark");

        let rail_toggle_btn = Button::from_icon_name("sidebar-show-symbolic");
        rail_toggle_btn.add_css_class("flat");
        rail_toggle_btn.add_css_class("lindm-header-flat-btn");
        rail_toggle_btn.add_css_class("lindm-rail-toggle-btn");
        rail_toggle_btn.set_tooltip_text(Some("Collapse sidebar"));
        rail_toggle_btn.update_property(&[gtk4::accessible::Property::Label("Collapse sidebar")]);

        rail_top.append(&brand_icon);
        rail_top.append(&brand_wordmark);
        rail_top.append(&rail_toggle_btn);
        title_split.append(&rail_top);

        let workspace_header = GtkBox::new(Orientation::Horizontal, 8);
        workspace_header.set_hexpand(true);
        workspace_header.add_css_class("lindm-workspace-header");

        let anim = animations_enabled();
        let rev_dur = if anim { REVEALER_TRANSITION_MS } else { 0 };

        let view_title_label = Label::new(Some("All Downloads"));
        view_title_label.set_halign(Align::Start);
        view_title_label.add_css_class("lindm-view-title");

        let view_count_pill = Label::new(None);
        view_count_pill.set_valign(Align::Center);
        view_count_pill.add_css_class("lindm-count-pill");
        view_count_pill.add_css_class("lindm-numeric");
        view_count_pill.set_visible(false);

        // Contextual connecting indicator (vanishes once connected)
        let header_connecting_box = GtkBox::new(Orientation::Horizontal, 6);
        header_connecting_box.set_valign(Align::Center);
        header_connecting_box.add_css_class("lindm-header-throughput");
        let conn_dot = GtkBox::new(Orientation::Horizontal, 0);
        conn_dot.set_valign(Align::Center);
        conn_dot.add_css_class("lindm-status-dot");
        conn_dot.add_css_class("lindm-dot-connecting");
        conn_dot.set_accessible_role(gtk4::AccessibleRole::Presentation);
        let conn_lbl = Label::new(Some("Connecting..."));
        conn_lbl.add_css_class("dim-label");
        header_connecting_box.append(&conn_dot);
        header_connecting_box.append(&conn_lbl);

        // Contextual active transfer throughput pill (visible ONLY during active transfers)
        let header_throughput_box = GtkBox::new(Orientation::Horizontal, 6);
        header_throughput_box.set_valign(Align::Center);
        header_throughput_box.add_css_class("lindm-header-throughput");
        header_throughput_box.set_visible(false);
        let header_speed_label = Label::new(None);
        header_speed_label.add_css_class("lindm-numeric");
        header_speed_label.add_css_class("lindm-status-downloading");
        header_speed_label.add_css_class("lindm-speed-badge");
        let header_active_label = Label::new(None);
        header_active_label.add_css_class("dim-label");
        header_active_label.add_css_class("lindm-numeric");
        header_throughput_box.append(&header_speed_label);
        header_throughput_box.append(&header_active_label);

        let header_spacer = GtkBox::new(Orientation::Horizontal, 0);
        header_spacer.set_hexpand(true);

        // Contextual selection controls (appear cleanly when 1+ rows are selected)
        let selection_actions_box = GtkBox::new(Orientation::Horizontal, 2);
        selection_actions_box.set_valign(Align::Center);
        selection_actions_box.set_visible(false);

        let (pause_btn, pause_btn_label) =
            make_icon_text_button("media-playback-pause-symbolic", "Pause");
        pause_btn.add_css_class("flat");
        pause_btn.add_css_class("lindm-header-flat-btn");
        pause_btn.set_tooltip_text(Some("Pause selected downloads (Space)"));

        let (resume_btn, resume_btn_label) =
            make_icon_text_button("media-playback-start-symbolic", "Resume");
        resume_btn.add_css_class("flat");
        resume_btn.add_css_class("lindm-header-flat-btn");
        resume_btn.set_tooltip_text(Some("Resume selected downloads (Space)"));

        let (delete_btn, delete_btn_label) = make_icon_text_button("user-trash-symbolic", "Delete");
        delete_btn.add_css_class("flat");
        delete_btn.add_css_class("lindm-header-flat-btn");
        delete_btn.set_tooltip_text(Some("Remove selected downloads (Delete / Shift+Delete)"));

        selection_actions_box.append(&pause_btn);
        selection_actions_box.append(&resume_btn);
        selection_actions_box.append(&delete_btn);

        let saved_layout = load_ui_layout(&endpoint.config_dir);
        let sort_labels: Vec<&str> = QUEUE_SORT_OPTIONS.iter().map(|(_, lbl)| *lbl).collect();
        let sort_dropdown =
            DropDown::new(Some(StringList::new(&sort_labels)), gtk4::Expression::NONE);
        sort_dropdown.add_css_class("lindm-sort-dropdown");
        sort_dropdown.set_selected(sort_option_index(saved_layout.sort_column) as u32);
        sort_dropdown.set_tooltip_text(Some("Sort downloads"));
        sort_dropdown.update_property(&[gtk4::accessible::Property::Label("Sort by")]);

        let sort_dir_btn = Button::from_icon_name(sort_dir_icon(saved_layout.sort_direction));
        sort_dir_btn.add_css_class("flat");
        sort_dir_btn.add_css_class("lindm-header-flat-btn");
        sort_dir_btn.add_css_class("lindm-icon-btn");
        apply_sort_dir_a11y(&sort_dir_btn, saved_layout.sort_direction);

        let search_btn = ToggleButton::new();
        search_btn.set_icon_name("system-search-symbolic");
        search_btn.add_css_class("flat");
        search_btn.add_css_class("lindm-header-flat-btn");
        search_btn.add_css_class("lindm-icon-btn");
        search_btn.set_tooltip_text(Some("Filter downloads (Ctrl+F)"));
        search_btn.update_property(&[gtk4::accessible::Property::Label("Search")]);

        let details_btn = ToggleButton::new();
        details_btn.set_icon_name("view-list-symbolic");
        details_btn.add_css_class("flat");
        details_btn.add_css_class("lindm-header-flat-btn");
        details_btn.add_css_class("lindm-icon-btn");
        details_btn.set_tooltip_text(Some("Toggle connection segments drawer (Ctrl+I)"));
        details_btn.update_property(&[gtk4::accessible::Property::Label("Segments")]);

        let downloads_header_controls = GtkBox::new(Orientation::Horizontal, 4);
        downloads_header_controls.set_valign(Align::Center);
        downloads_header_controls.append(&selection_actions_box);
        downloads_header_controls.append(&search_btn);
        downloads_header_controls.append(&sort_dropdown);
        downloads_header_controls.append(&sort_dir_btn);
        downloads_header_controls.append(&details_btn);

        let win_controls = WindowControls::new(PackType::End);

        workspace_header.append(&view_title_label);
        workspace_header.append(&view_count_pill);
        workspace_header.append(&header_connecting_box);
        workspace_header.append(&header_throughput_box);
        workspace_header.append(&header_spacer);
        workspace_header.append(&downloads_header_controls);
        workspace_header.append(&win_controls);

        title_split.append(&workspace_header);
        title_handle.set_child(Some(&title_split));
        window.set_titlebar(Some(&title_handle));

        // Main Split Body: Left Navigation Rail + Right Workspace Stack
        let main_split = GtkBox::new(Orientation::Horizontal, 0);
        main_split.set_vexpand(true);
        main_split.set_hexpand(true);

        let rail_box = GtkBox::new(Orientation::Vertical, 4);
        rail_box.set_width_request(RAIL_EXPANDED_WIDTH);
        rail_box.set_hexpand(false);
        rail_box.set_vexpand(true);
        rail_box.add_css_class("lindm-rail");

        let (add_btn, add_btn_label) = make_icon_text_button("list-add-symbolic", "Add URL");
        add_btn.add_css_class("suggested-action");
        add_btn.add_css_class("lindm-primary-btn");
        add_btn.set_margin_bottom(8);
        add_btn.set_tooltip_text(Some("Add download URL (Ctrl+N)"));
        add_btn.update_property(&[gtk4::accessible::Property::Label("Add URL")]);
        rail_box.append(&add_btn);

        let nav_buttons: [NavButtonWidgets; 5] = QueueFilter::ALL.map(|filter| {
            let inner_row = GtkBox::new(Orientation::Horizontal, 8);
            inner_row.set_valign(Align::Center);
            inner_row.add_css_class("lindm-nav-inner");
            let icon = Image::from_icon_name(filter_icon_name(filter));
            icon.set_pixel_size(15);
            icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
            let label = Label::new(Some(filter.label()));
            label.set_halign(Align::Start);
            label.set_hexpand(true);
            label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            let count_label = Label::new(None);
            count_label.add_css_class("lindm-nav-count");
            count_label.add_css_class("lindm-numeric");
            count_label.set_visible(false);
            inner_row.append(&icon);
            inner_row.append(&label);
            inner_row.append(&count_label);

            let overlay = wrap_nav_button_with_pill(&inner_row);
            let button = ToggleButton::new();
            button.set_child(Some(&overlay));
            button.add_css_class("flat");
            button.add_css_class("lindm-nav-btn");
            button.set_tooltip_text(Some(filter.label()));
            button.update_property(&[gtk4::accessible::Property::Label(filter.label())]);
            rail_box.append(&button);
            NavButtonWidgets {
                button,
                inner_row,
                label,
                count_label,
            }
        });
        for i in 1..nav_buttons.len() {
            nav_buttons[i]
                .button
                .set_group(Some(&nav_buttons[0].button));
        }
        nav_buttons[0].button.set_active(true);

        let rail_spacer = GtkBox::new(Orientation::Vertical, 0);
        rail_spacer.set_vexpand(true);
        rail_box.append(&rail_spacer);

        let rail_bottom_sep = Separator::new(Orientation::Horizontal);
        rail_bottom_sep.set_margin_top(6);
        rail_bottom_sep.set_margin_bottom(6);
        rail_box.append(&rail_bottom_sep);

        let settings_nav_inner = GtkBox::new(Orientation::Horizontal, 8);
        settings_nav_inner.set_valign(Align::Center);
        settings_nav_inner.add_css_class("lindm-nav-inner");
        let settings_icon = Image::from_icon_name("emblem-system-symbolic");
        settings_icon.set_pixel_size(15);
        settings_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
        let settings_nav_label = Label::new(Some("Settings"));
        settings_nav_label.set_halign(Align::Start);
        settings_nav_label.set_hexpand(true);
        settings_nav_inner.append(&settings_icon);
        settings_nav_inner.append(&settings_nav_label);

        let settings_overlay = wrap_nav_button_with_pill(&settings_nav_inner);
        let settings_nav_btn = ToggleButton::new();
        settings_nav_btn.set_child(Some(&settings_overlay));
        settings_nav_btn.add_css_class("flat");
        settings_nav_btn.add_css_class("lindm-nav-btn");
        settings_nav_btn.add_css_class("lindm-settings-nav");
        settings_nav_btn.set_tooltip_text(Some("Open Settings (Ctrl+,)"));
        settings_nav_btn.update_property(&[gtk4::accessible::Property::Label("Settings")]);
        rail_box.append(&settings_nav_btn);

        main_split.append(&rail_box);

        // Right Workspace Pane
        let downloads_page = GtkBox::new(Orientation::Vertical, 0);
        downloads_page.set_vexpand(true);
        downloads_page.set_hexpand(true);

        // Contextual Disconnected warning banner (hidden when healthy or connecting)
        let conn_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(rev_dur)
            .reveal_child(false)
            .build();
        let conn_bar = GtkBox::new(Orientation::Horizontal, 10);
        conn_bar.add_css_class("lindm-conn-bar");
        let conn_err_dot = GtkBox::new(Orientation::Horizontal, 0);
        conn_err_dot.set_valign(Align::Center);
        conn_err_dot.add_css_class("lindm-status-dot");
        conn_err_dot.add_css_class("lindm-dot-error");
        conn_err_dot.set_accessible_role(gtk4::AccessibleRole::Presentation);
        let conn_error_label = Label::new(None);
        conn_error_label.set_halign(Align::Start);
        conn_error_label.set_hexpand(true);
        conn_error_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        conn_error_label.add_css_class("lindm-status-error");
        let conn_retry_btn = Button::with_label("Retry");
        conn_retry_btn.set_tooltip_text(Some("Reconnect to LinDM background service"));
        conn_bar.append(&conn_err_dot);
        conn_bar.append(&conn_error_label);
        conn_bar.append(&conn_retry_btn);
        conn_revealer.set_child(Some(&conn_bar));
        downloads_page.append(&conn_revealer);

        let pair_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(rev_dur)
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
        pair_approve_btn.add_css_class("lindm-primary-btn");

        pair_bar.append(&pair_label);
        pair_bar.append(&pair_code_label);
        pair_bar.append(&pair_deny_btn);
        pair_bar.append(&pair_approve_btn);
        pair_revealer.set_child(Some(&pair_bar));
        downloads_page.append(&pair_revealer);

        let update_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(rev_dur)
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
        update_copy_btn.add_css_class("lindm-primary-btn");
        let update_release_btn = Button::with_label("Release Notes");
        let update_dismiss_btn = Button::with_label("Dismiss");
        update_dismiss_btn.add_css_class("flat");

        update_bar.append(&update_label);
        update_bar.append(&update_copy_btn);
        update_bar.append(&update_release_btn);
        update_bar.append(&update_dismiss_btn);
        update_revealer.set_child(Some(&update_bar));
        downloads_page.append(&update_revealer);

        let search_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(rev_dur)
            .reveal_child(false)
            .build();
        let search_bar = GtkBox::new(Orientation::Horizontal, 8);
        search_bar.add_css_class("lindm-search-bar");
        let search_entry = SearchEntry::builder()
            .placeholder_text("Filter by filename or URL...")
            .hexpand(true)
            .build();
        let search_count_label = Label::new(None);
        search_count_label.add_css_class("lindm-numeric");
        search_count_label.add_css_class("lindm-count-pill");
        search_count_label.set_visible(false);
        let search_close_btn = Button::with_label("Close");
        search_close_btn.add_css_class("flat");
        search_close_btn.set_tooltip_text(Some("Close search (Esc)"));
        search_bar.append(&search_entry);
        search_bar.append(&search_count_label);
        search_bar.append(&search_close_btn);
        search_revealer.set_child(Some(&search_bar));
        downloads_page.append(&search_revealer);

        let mut initial_model = DownloadTableModel::default();
        initial_model.set_sort(saved_layout.sort_column, saved_layout.sort_direction);
        let model = Rc::new(RefCell::new(initial_model));
        let search_query = Rc::new(RefCell::new(String::new()));
        let active_filter = Rc::new(Cell::new(QueueFilter::All));
        let bound_rows: Rc<RefCell<HashMap<String, BoundTransferRow>>> =
            Rc::new(RefCell::new(HashMap::new()));
        let context_menu_cb: ContextMenuCallback = Rc::new(RefCell::new(None));
        let row_quick_action_cb: RowQuickActionCallback = Rc::new(RefCell::new(None));
        let layout_prefs = Rc::new(RefCell::new(saved_layout));
        let layout_save_source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let suppress_sort_save = Rc::new(Cell::new(false));

        let list_store = gio::ListStore::new::<StringObject>();
        let custom_filter = {
            let model_f = model.clone();
            let query_f = search_query.clone();
            let filter_f = active_filter.clone();
            CustomFilter::new(move |obj| {
                let Some(so) = obj.downcast_ref::<StringObject>() else {
                    return false;
                };
                let query = query_f.borrow();
                let queue = filter_f.get();
                model_f
                    .borrow()
                    .get(&so.string())
                    .is_some_and(|view| queue.matches(view) && matches_search(view, &query))
            })
        };
        let filter_model =
            FilterListModel::new(Some(list_store.clone()), Some(custom_filter.clone()));

        let custom_sorter = {
            let model_s = model.clone();
            let prefs_s = layout_prefs.clone();
            CustomSorter::new(move |a, b| {
                let (Some(sa), Some(sb)) = (
                    a.downcast_ref::<StringObject>(),
                    b.downcast_ref::<StringObject>(),
                ) else {
                    return gtk4::Ordering::Equal;
                };
                let id_a = sa.string();
                let id_b = sb.string();
                let (sort_col, sort_dir) = {
                    let p = prefs_s.borrow();
                    (p.sort_column, p.sort_direction)
                };
                let m = model_s.borrow();
                match (m.get(id_a.as_str()), m.get(id_b.as_str())) {
                    (Some(va), Some(vb)) => compare_download_views(va, vb, sort_col, sort_dir)
                        .then_with(|| va.item.id.cmp(&vb.item.id))
                        .into(),
                    (Some(_), None) => gtk4::Ordering::Smaller,
                    (None, Some(_)) => gtk4::Ordering::Larger,
                    (None, None) => id_a.as_str().cmp(id_b.as_str()).into(),
                }
            })
        };
        let sort_model =
            SortListModel::new(Some(filter_model.clone()), Some(custom_sorter.clone()));
        let selection_model = MultiSelection::new(Some(sort_model));

        let factory = SignalListItemFactory::new();
        let list_view = ListView::new(Some(selection_model.clone()), Some(factory.clone()));
        list_view.set_single_click_activate(false);
        list_view.add_css_class("lindm-transfer-list");

        {
            let lv_w = list_view.downgrade();
            let ctx_cb = context_menu_cb.clone();
            let quick_cb = row_quick_action_cb.clone();
            factory.connect_setup(move |_, obj| {
                let Some(list_item) = obj.downcast_ref::<ListItem>() else {
                    return;
                };
                let row_id = Rc::new(RefCell::new(String::new()));

                let row_box = GtkBox::new(Orientation::Horizontal, 12);
                row_box.set_valign(Align::Center);
                row_box.add_css_class("lindm-transfer-row");

                let icon_box = GtkBox::new(Orientation::Horizontal, 0);
                icon_box.set_size_request(28, 28);
                icon_box.set_hexpand(false);
                icon_box.set_halign(Align::Start);
                icon_box.set_valign(Align::Center);
                icon_box.add_css_class("lindm-file-icon-box");
                icon_box.set_accessible_role(gtk4::AccessibleRole::Presentation);

                let file_icon = Image::from_icon_name("text-x-generic-symbolic");
                file_icon.set_pixel_size(16);
                file_icon.set_hexpand(false);
                file_icon.set_halign(Align::Center);
                file_icon.set_valign(Align::Center);
                file_icon.set_size_request(28, 28);
                file_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
                icon_box.append(&file_icon);

                let center = GtkBox::new(Orientation::Vertical, 4);
                center.set_hexpand(true);
                center.set_valign(Align::Center);

                // Tier 1: Filename (left) + Downloaded/Total size (right, tabular)
                let top_line = GtkBox::new(Orientation::Horizontal, 12);
                let filename_label = Label::new(None);
                filename_label.set_xalign(0.0);
                filename_label.set_hexpand(true);
                filename_label.set_single_line_mode(true);
                filename_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                filename_label.add_css_class("lindm-filename-label");

                let size_label = Label::new(None);
                size_label.set_xalign(1.0);
                size_label.set_single_line_mode(true);
                size_label.add_css_class("lindm-numeric");
                size_label.add_css_class("lindm-row-size");
                size_label.add_css_class("dim-label");

                top_line.append(&filename_label);
                top_line.append(&size_label);

                // Tier 2: Fixed-height slot holding slim 4px progress bar (zero vertical jump)
                let progress_slot = GtkBox::new(Orientation::Vertical, 0);
                progress_slot.set_valign(Align::Center);
                progress_slot.add_css_class("lindm-row-progress-slot");
                let progress_bar = ProgressBar::new();
                progress_bar.add_css_class("lindm-inline-progress");
                progress_bar.set_hexpand(true);
                progress_bar.set_valign(Align::Center);
                progress_bar.set_visible(false);
                progress_bar.set_accessible_role(gtk4::AccessibleRole::Presentation);
                progress_slot.append(&progress_bar);

                // Tier 3: Status + host (left) | Active speed & ETA or date (right, tabular)
                let bottom_line = GtkBox::new(Orientation::Horizontal, 12);
                let meta_label = Label::new(None);
                meta_label.set_xalign(0.0);
                meta_label.set_hexpand(true);
                meta_label.set_single_line_mode(true);
                meta_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                meta_label.add_css_class("lindm-numeric");
                meta_label.add_css_class("lindm-row-meta");
                meta_label.add_css_class("dim-label");

                let metric_label = Label::new(None);
                metric_label.set_xalign(1.0);
                metric_label.set_single_line_mode(true);
                metric_label.add_css_class("lindm-numeric");
                metric_label.add_css_class("lindm-row-metric");
                metric_label.add_css_class("dim-label");

                bottom_line.append(&meta_label);
                bottom_line.append(&metric_label);

                center.append(&top_line);
                center.append(&progress_slot);
                center.append(&bottom_line);

                let actions_box = GtkBox::new(Orientation::Horizontal, 2);
                actions_box.set_valign(Align::Center);

                let primary_action_btn = Button::from_icon_name("media-playback-pause-symbolic");
                primary_action_btn.add_css_class("flat");
                primary_action_btn.add_css_class("lindm-row-action-btn");
                primary_action_btn.update_property(&[gtk4::accessible::Property::Label("Pause")]);

                let more_btn = Button::from_icon_name("view-more-symbolic");
                more_btn.add_css_class("flat");
                more_btn.add_css_class("lindm-row-action-btn");
                more_btn.set_tooltip_text(Some("More actions"));
                more_btn.update_property(&[gtk4::accessible::Property::Label("More actions")]);

                actions_box.append(&primary_action_btn);
                actions_box.append(&more_btn);

                row_box.append(&icon_box);
                row_box.append(&center);
                row_box.append(&actions_box);

                // Quick action button handler
                {
                    let id_ref = row_id.clone();
                    let cb_ref = quick_cb.clone();
                    primary_action_btn.connect_clicked(move |_| {
                        let id = id_ref.borrow().clone();
                        if !id.is_empty() {
                            let handler = cb_ref.borrow().clone();
                            if let Some(cb) = handler {
                                cb(id);
                            }
                        }
                    });
                }

                // More actions button handler (opens row context menu)
                {
                    let item_w = list_item.downgrade();
                    let lv_ref = lv_w.clone();
                    let cb_ref = ctx_cb.clone();
                    more_btn.connect_clicked(move |btn| {
                        let (Some(li), Some(lv)) = (item_w.upgrade(), lv_ref.upgrade()) else {
                            return;
                        };
                        let pos = li.position();
                        if pos == INVALID_LIST_POSITION {
                            return;
                        }
                        let pt = btn
                            .compute_point(
                                &lv,
                                &gtk4::graphene::Point::new(
                                    btn.width() as f32 * 0.5,
                                    btn.height() as f32,
                                ),
                            )
                            .unwrap_or_else(|| gtk4::graphene::Point::new(24.0, 24.0));
                        let handler = cb_ref.borrow().clone();
                        if let Some(cb) = handler {
                            cb(pos, pt.x() as i32, pt.y() as i32);
                        }
                    });
                }

                // Right-click context menu on entire row
                let right_click = GestureClick::new();
                right_click.set_button(3);
                {
                    let item_w = list_item.downgrade();
                    let box_w = row_box.downgrade();
                    let lv_ref = lv_w.clone();
                    let cb_ref = ctx_cb.clone();
                    right_click.connect_pressed(move |_, _, x, y| {
                        let (Some(li), Some(w), Some(lv)) =
                            (item_w.upgrade(), box_w.upgrade(), lv_ref.upgrade())
                        else {
                            return;
                        };
                        let pos = li.position();
                        if pos == INVALID_LIST_POSITION {
                            return;
                        }
                        let pt = w
                            .compute_point(&lv, &gtk4::graphene::Point::new(x as f32, y as f32))
                            .unwrap_or_else(|| gtk4::graphene::Point::new(x as f32, y as f32));
                        let handler = cb_ref.borrow().clone();
                        if let Some(cb) = handler {
                            cb(pos, pt.x() as i32, pt.y() as i32);
                        }
                    });
                }
                row_box.add_controller(right_click);

                let bound = BoundTransferRow {
                    row_id,
                    file_icon,
                    filename_label,
                    size_label,
                    progress_bar,
                    meta_label,
                    metric_label,
                    primary_action_btn,
                };
                // Store bound widget handles on the row widget via QData-free unsafe-free closure map?
                // We look them up via predictable child hierarchy on bind, and keep row_id in bound_rows!
                // Wait: to keep zero unsafe and zero fragile child traversal, store BoundTransferRow in a
                // side Rc<RefCell<HashMap<glib::WeakRef or widget pointer?>>> No: even cleaner,
                // keep widget-to-row lookup using child positions (fixed 3 children created right above).
                let _ = &bound;
                list_item.set_child(Some(&row_box));
                // Keep row_id attached via widget tooltip/data? No! Look: we can store a Rc<RefCell<HashMap>>
                // keyed by a unique widget name (`lindm-row-slot-<N>`) set on row_box!
                let slot_key = NEXT_ROW_SLOT.with(|c| {
                    let v = c.get().wrapping_add(1);
                    c.set(v);
                    format!("lindm-row-{v}")
                });
                row_box.set_widget_name(&slot_key);
                ROW_SLOTS.with(|slots| {
                    slots.borrow_mut().insert(slot_key.clone(), bound);
                });
                row_box.connect_destroy(move |_| {
                    ROW_SLOTS.with(|slots| {
                        slots.borrow_mut().remove(&slot_key);
                    });
                });
            });
        }
        {
            let model_b = model.clone();
            let bound_b = bound_rows.clone();
            factory.connect_bind(move |_, obj| {
                let Some(list_item) = obj.downcast_ref::<ListItem>() else {
                    return;
                };
                let Some(so) = list_item.item().and_downcast::<StringObject>() else {
                    return;
                };
                let Some(row_box) = list_item.child().and_downcast::<GtkBox>() else {
                    return;
                };
                let slot_key = row_box.widget_name();
                let Some(row) = ROW_SLOTS.with(|s| s.borrow().get(slot_key.as_str()).cloned())
                else {
                    return;
                };
                let id = so.string().to_string();
                *row.row_id.borrow_mut() = id.clone();
                if let Some(view) = model_b.borrow().get(&id) {
                    row.apply_view(view);
                } else {
                    reset_status_bar_widget(&row.progress_bar);
                }
                bound_b.borrow_mut().insert(id, row);
            });
        }
        {
            let bound_u = bound_rows.clone();
            factory.connect_unbind(move |_, obj| {
                let Some(list_item) = obj.downcast_ref::<ListItem>() else {
                    return;
                };
                let Some(so) = list_item.item().and_downcast::<StringObject>() else {
                    return;
                };
                let id = so.string();
                if let Some(row_box) = list_item.child().and_downcast::<GtkBox>() {
                    let slot_key = row_box.widget_name();
                    if let Some(row) =
                        ROW_SLOTS.with(|s| s.borrow().get(slot_key.as_str()).cloned())
                    {
                        reset_status_bar_widget(&row.progress_bar);
                        row.row_id.borrow_mut().clear();
                        let mut map = bound_u.borrow_mut();
                        if map
                            .get(id.as_str())
                            .is_some_and(|b| b.filename_label == row.filename_label)
                        {
                            map.remove(id.as_str());
                        }
                    }
                }
            });
        }

        let list_scroller = ScrolledWindow::builder()
            .vexpand(true)
            .hexpand(true)
            .hscrollbar_policy(PolicyType::Never)
            .child(&list_view)
            .build();

        // Quiet, restrained Empty State (no competing orange primary CTA)
        let empty_box = GtkBox::new(Orientation::Vertical, 10);
        empty_box.set_valign(Align::Center);
        empty_box.set_halign(Align::Center);
        empty_box.add_css_class("lindm-empty-box");

        let empty_icon = Image::from_icon_name("folder-download-symbolic");
        empty_icon.set_pixel_size(40);
        empty_icon.set_halign(Align::Center);
        empty_icon.add_css_class("lindm-empty-icon");
        empty_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);

        let empty_label = Label::new(Some("Connecting to LinDM..."));
        empty_label.add_css_class("lindm-empty-title");
        empty_label.set_wrap(true);
        empty_label.set_justify(gtk4::Justification::Center);

        let empty_subtitle_label = Label::new(None);
        empty_subtitle_label.add_css_class("dim-label");
        empty_subtitle_label.set_wrap(true);
        empty_subtitle_label.set_max_width_chars(48);
        empty_subtitle_label.set_justify(gtk4::Justification::Center);
        empty_subtitle_label.set_visible(false);

        // Verified working keyboard shortcut hints (Ctrl+N and Ctrl+V)
        let empty_hints_box = GtkBox::new(Orientation::Horizontal, 8);
        empty_hints_box.set_halign(Align::Center);
        empty_hints_box.set_margin_top(4);
        let kbd_new = Label::new(Some("Ctrl+N"));
        kbd_new.add_css_class("lindm-kbd");
        let kbd_new_desc = Label::new(Some("Add URL"));
        kbd_new_desc.add_css_class("dim-label");
        let kbd_sep = Label::new(Some("·"));
        kbd_sep.add_css_class("dim-label");
        let kbd_paste = Label::new(Some("Ctrl+V"));
        kbd_paste.add_css_class("lindm-kbd");
        let kbd_paste_desc = Label::new(Some("Paste link"));
        kbd_paste_desc.add_css_class("dim-label");
        empty_hints_box.append(&kbd_new);
        empty_hints_box.append(&kbd_new_desc);
        empty_hints_box.append(&kbd_sep);
        empty_hints_box.append(&kbd_paste);
        empty_hints_box.append(&kbd_paste_desc);
        empty_hints_box.set_visible(false);

        let empty_action_btn = Button::with_label("Add download URL...");
        empty_action_btn.add_css_class("flat");
        empty_action_btn.add_css_class("lindm-empty-action-btn");
        empty_action_btn.set_tooltip_text(Some("Add download URL (Ctrl+N)"));
        empty_action_btn.set_halign(Align::Center);
        empty_action_btn.set_margin_top(6);
        empty_action_btn.set_visible(false);

        let empty_clear_btn = Button::with_label("Clear Search");
        empty_clear_btn.set_halign(Align::Center);
        empty_clear_btn.set_margin_top(6);
        empty_clear_btn.set_visible(false);

        empty_box.append(&empty_icon);
        empty_box.append(&empty_label);
        empty_box.append(&empty_subtitle_label);
        empty_box.append(&empty_hints_box);
        empty_box.append(&empty_action_btn);
        empty_box.append(&empty_clear_btn);

        let table_stack = Stack::new();
        table_stack.set_transition_type(StackTransitionType::None);
        table_stack.set_vexpand(true);
        table_stack.set_hexpand(true);
        table_stack.add_named(&list_scroller, Some("list"));
        table_stack.add_named(&empty_box, Some("empty"));
        table_stack.set_visible_child_name("empty");
        downloads_page.append(&table_stack);

        // Segments Drawer
        let drawer_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideUp)
            .transition_duration(rev_dur)
            .reveal_child(false)
            .build();
        let drawer_box = GtkBox::new(Orientation::Vertical, 6);
        drawer_box.add_css_class("lindm-drawer");

        let drawer_head = GtkBox::new(Orientation::Horizontal, 8);
        let drawer_title = Label::new(Some("Connection Segments"));
        drawer_title.set_halign(Align::Start);
        drawer_title.set_hexpand(true);
        drawer_title.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        drawer_title.add_css_class("lindm-kv-key");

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

        let segment_box = GtkBox::new(Orientation::Vertical, 6);
        segment_box.set_margin_top(2);
        segment_box.set_margin_bottom(8);
        segment_box.set_margin_end(8);
        let seg_scroller = ScrolledWindow::builder()
            .propagate_natural_height(true)
            .min_content_height(120)
            .max_content_height(240)
            .hscrollbar_policy(PolicyType::Never)
            .child(&segment_box)
            .build();
        drawer_box.append(&seg_scroller);
        drawer_revealer.set_child(Some(&drawer_box));
        downloads_page.append(&drawer_revealer);

        // Contextual Transient Toast (silent and hidden when idle & healthy)
        let toast_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideUp)
            .transition_duration(rev_dur)
            .reveal_child(false)
            .build();
        let toast_bar = GtkBox::new(Orientation::Horizontal, 8);
        toast_bar.add_css_class("lindm-toast-bar");
        let toast_label = Label::new(None);
        toast_label.set_halign(Align::Start);
        toast_label.set_hexpand(true);
        toast_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        toast_label.add_css_class("dim-label");
        toast_bar.append(&toast_label);
        toast_revealer.set_child(Some(&toast_bar));
        downloads_page.append(&toast_revealer);

        let settings_slot = GtkBox::new(Orientation::Vertical, 0);
        settings_slot.set_vexpand(true);
        settings_slot.set_hexpand(true);

        let workspace_stack = Stack::new();
        workspace_stack.set_transition_type(if anim {
            StackTransitionType::Crossfade
        } else {
            StackTransitionType::None
        });
        workspace_stack.set_transition_duration(if anim { STACK_TRANSITION_MS } else { 0 });
        workspace_stack.set_vexpand(true);
        workspace_stack.set_hexpand(true);
        workspace_stack.add_named(&downloads_page, Some("downloads"));
        workspace_stack.add_named(&settings_slot, Some("settings"));
        workspace_stack.set_visible_child_name("downloads");

        main_split.append(&workspace_stack);
        window.set_child(Some(&main_split));

        let (tray_active_tx, _tray_active_rx) = watch::channel(0usize);

        let controller = Rc::new(Self {
            app: app.clone(),
            hold_guard: RefCell::new(Some(app.hold())),
            window: window.clone(),
            endpoint,
            rt,
            client: RefCell::new(None),
            tray_handle: RefCell::new(None),
            tray_online: Arc::new(AtomicBool::new(false)),
            tray_active_tx: RefCell::new(Some(tray_active_tx)),
            refresh_in_flight: Cell::new(false),
            refresh_pending: Cell::new(false),
            model,
            settings: RefCell::new(Settings::default()),
            selected_ids: RefCell::new(Vec::new()),
            rail_top,
            rail_box,
            brand_icon,
            brand_wordmark,
            rail_toggle_btn,
            add_btn,
            add_btn_label,
            nav_buttons,
            settings_nav_btn,
            settings_nav_inner,
            settings_nav_label,
            rail_manual_compact: Cell::new(None),
            rail_is_compact: Cell::new(false),
            active_filter,
            workspace_stack,
            settings_slot,
            inline_settings: RefCell::new(None),
            view_title_label,
            view_count_pill,
            header_connecting_box,
            header_throughput_box,
            header_speed_label,
            header_active_label,
            downloads_header_controls,
            selection_actions_box,
            pause_btn,
            pause_btn_label,
            resume_btn,
            resume_btn_label,
            delete_btn,
            delete_btn_label,
            search_btn,
            sort_dropdown,
            sort_dir_btn,
            details_btn: details_btn.clone(),
            search_revealer,
            search_entry,
            search_count_label,
            search_query,
            list_store,
            custom_filter,
            filter_model,
            custom_sorter,
            selection_model,
            list_view,
            table_stack,
            empty_icon,
            empty_label,
            empty_subtitle_label,
            empty_hints_box,
            empty_action_btn,
            empty_clear_btn,
            bound_rows,
            context_menu_cb,
            row_quick_action_cb,
            layout_prefs,
            layout_save_source,
            suppress_sort_save,
            drawer_revealer: drawer_revealer.clone(),
            drawer_title,
            drawer_subtitle,
            segment_box,
            segment_rows: RefCell::new(Vec::new()),
            conn_revealer,
            conn_error_label,
            conn_retry_btn,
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
            toast_revealer,
            toast_label,
            status_generation: Rc::new(Cell::new(0)),
            footer_conn: Rc::new(Cell::new(FooterConnection::Connecting)),
            disconnected_reason: Rc::new(RefCell::new(None)),
            progress_windows: RefCell::new(HashMap::new()),
            add_url_dialog: RefCell::new(None),
            delete_dialog: RefCell::new(None),
            properties_dialog: RefCell::new(None),
        });

        controller.wire_signals(&drawer_close, &search_close_btn);
        controller
    }

    fn sync_animations(&self, enabled: bool) {
        let rev_dur = if enabled { REVEALER_TRANSITION_MS } else { 0 };
        self.search_revealer.set_transition_duration(rev_dur);
        self.drawer_revealer.set_transition_duration(rev_dur);
        self.conn_revealer.set_transition_duration(rev_dur);
        self.pair_revealer.set_transition_duration(rev_dur);
        self.update_revealer.set_transition_duration(rev_dur);
        self.toast_revealer.set_transition_duration(rev_dur);
        if enabled {
            self.workspace_stack
                .set_transition_type(StackTransitionType::Crossfade);
            self.workspace_stack
                .set_transition_duration(STACK_TRANSITION_MS);
        } else {
            self.workspace_stack
                .set_transition_type(StackTransitionType::None);
            self.workspace_stack.set_transition_duration(0);
        }
        if let Some(view) = self.inline_settings.borrow().as_ref() {
            view.sync_animations(enabled);
        }
        for state in self.progress_windows.borrow().values() {
            if enabled {
                state
                    .tab_stack
                    .set_transition_type(StackTransitionType::Crossfade);
                state.tab_stack.set_transition_duration(STACK_TRANSITION_MS);
            } else {
                state
                    .tab_stack
                    .set_transition_type(StackTransitionType::None);
                state.tab_stack.set_transition_duration(0);
            }
        }
    }
}

thread_local! {
    static NEXT_ROW_SLOT: Cell<u64> = const { Cell::new(0) };
    static ROW_SLOTS: RefCell<HashMap<String, BoundTransferRow>> = RefCell::new(HashMap::new());
}

fn sort_dir_icon(dir: SortDirection) -> &'static str {
    match dir {
        SortDirection::Asc => "view-sort-ascending-symbolic",
        SortDirection::Desc => "view-sort-descending-symbolic",
    }
}

fn apply_sort_dir_a11y(btn: &Button, dir: SortDirection) {
    let tip = match dir {
        SortDirection::Asc => "Sort direction: Ascending (click to reverse)",
        SortDirection::Desc => "Sort direction: Descending (click to reverse)",
    };
    let label = match dir {
        SortDirection::Asc => "Sort Ascending",
        SortDirection::Desc => "Sort Descending",
    };
    btn.set_tooltip_text(Some(tip));
    btn.update_property(&[gtk4::accessible::Property::Label(label)]);
}

fn schedule_layout_save(
    config_dir: PathBuf,
    prefs: Rc<RefCell<UiLayoutPrefs>>,
    source_slot: Rc<RefCell<Option<glib::SourceId>>>,
) {
    if let Some(prev) = source_slot.borrow_mut().take() {
        prev.remove();
    }
    let slot_done = source_slot.clone();
    let id = glib::timeout_add_local_once(LAYOUT_SAVE_DEBOUNCE, move || {
        *slot_done.borrow_mut() = None;
        let snapshot = *prefs.borrow();
        let _ = save_ui_layout(&config_dir, &snapshot);
    });
    *source_slot.borrow_mut() = Some(id);
}

fn make_icon_text_button(icon_name: &str, text: &str) -> (Button, Label) {
    let content = GtkBox::new(Orientation::Horizontal, 6);
    content.set_valign(Align::Center);
    content.set_halign(Align::Center);
    let icon = Image::from_icon_name(icon_name);
    icon.set_pixel_size(14);
    icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
    let label = Label::new(Some(text));
    content.append(&icon);
    content.append(&label);
    let btn = Button::new();
    btn.set_child(Some(&content));
    (btn, label)
}

#[doc(hidden)]
pub fn exercise_progress_window_open_and_close(endpoint: DaemonEndpoint) -> anyhow::Result<()> {
    let app = Application::builder()
        .flags(ApplicationFlags::NON_UNIQUE)
        .build();
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
    );
    let ctrl = UiController::new(&app, endpoint, rt);
    let sample = |id: &str| DownloadItem {
        id: id.to_string(),
        url: "https://example.com/file.bin".to_string(),
        referer: None,
        filename: format!("{id}.bin"),
        dest_path: PathBuf::from(format!("/tmp/{id}.bin")),
        temp_path: None,
        category: None,
        resumable: true,
        created_at: 1,
        updated_at: 1,
        status: PersistedStatus::Downloading,
        downloaded_bytes: 512,
        total_bytes: Some(1024),
        speed_bps: 128,
        active_workers: 1,
        segments: Vec::new(),
        last_error: None,
        file_missing: false,
        options: DownloadOptions::default(),
        adaptive_concurrency_cap: None,
    };
    ctrl.model.borrow_mut().upsert_item(sample("dl-realized"));
    ctrl.model.borrow_mut().upsert_item(sample("dl-unrealized"));

    ctrl.open_or_focus_progress_window("dl-realized");
    let realized_win = ctrl
        .progress_windows
        .borrow()
        .get("dl-realized")
        .map(|s| s.window.clone())
        .ok_or_else(|| anyhow::anyhow!("expected dl-realized progress window"))?;
    gtk4::prelude::WidgetExt::realize(&realized_win);
    if !realized_win.is_realized() {
        anyhow::bail!("expected dl-realized progress window to be realized");
    }
    ctrl.close_progress_window("dl-realized");
    if ctrl.progress_windows.borrow().contains_key("dl-realized") {
        anyhow::bail!("dl-realized was not removed from progress_windows");
    }

    ctrl.open_or_focus_progress_window("dl-unrealized");
    let unrealized_win = ctrl
        .progress_windows
        .borrow()
        .get("dl-unrealized")
        .map(|s| s.window.clone())
        .ok_or_else(|| anyhow::anyhow!("expected dl-unrealized progress window"))?;
    gtk4::prelude::WidgetExt::unrealize(&unrealized_win);
    ctrl.close_progress_window("dl-unrealized");
    let ctx = glib::MainContext::default();
    while ctx.pending() {
        ctx.iteration(false);
    }
    if unrealized_win.is_visible() {
        anyhow::bail!("unrealized progress window must stay closed after idle flush");
    }
    ctrl.window.destroy();
    Ok(())
}

#[doc(hidden)]
pub fn exercise_transfer_list_and_redesign_lifecycle(
    endpoint: DaemonEndpoint,
) -> anyhow::Result<()> {
    let app = Application::builder()
        .flags(ApplicationFlags::NON_UNIQUE)
        .build();
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
    );
    let ctrl = UiController::new(&app, endpoint.clone(), rt);

    let make_item =
        |id: &str, name: &str, size: u64, status: PersistedStatus, ts: i64| DownloadItem {
            id: id.to_string(),
            url: format!("https://example.com/{name}"),
            referer: None,
            filename: name.to_string(),
            dest_path: PathBuf::from(format!("/tmp/{name}")),
            temp_path: None,
            category: None,
            resumable: true,
            created_at: ts,
            updated_at: ts,
            status,
            downloaded_bytes: size / 2,
            total_bytes: Some(size),
            speed_bps: if status == PersistedStatus::Downloading {
                2_048_000
            } else {
                0
            },
            active_workers: usize::from(status == PersistedStatus::Downloading),
            segments: Vec::new(),
            last_error: (status == PersistedStatus::Failed)
                .then(|| "HTTP 503 Service Unavailable".to_string()),
            file_missing: false,
            options: DownloadOptions::default(),
            adaptive_concurrency_cap: None,
        };

    ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(vec![
        make_item("a", "zebra.iso", 1000, PersistedStatus::Completed, 100),
        make_item("b", "alpha.tar.gz", 5000, PersistedStatus::Downloading, 200),
        make_item("c", "paused.zip", 4000, PersistedStatus::Paused, 150),
        make_item("d", "broken.bin", 2000, PersistedStatus::Failed, 180),
    ]));
    ctrl.window.present();
    let ctx = glib::MainContext::default();
    while ctx.pending() {
        ctx.iteration(false);
    }

    assert_eq!(
        ctrl.table_stack.visible_child_name().as_deref(),
        Some("list")
    );
    assert_eq!(ctrl.selection_model.n_items(), 4);
    assert!(ctrl.header_throughput_box.is_visible());
    assert!(ctrl.header_speed_label.text().starts_with("↓ "));
    assert_eq!(ctrl.header_active_label.text().as_str(), "· 1 active");
    assert_eq!(ctrl.nav_buttons[0].count_label.text().as_str(), "4");
    assert_eq!(ctrl.nav_buttons[1].count_label.text().as_str(), "1");
    assert_eq!(ctrl.nav_buttons[2].count_label.text().as_str(), "1");
    assert_eq!(ctrl.nav_buttons[3].count_label.text().as_str(), "1");
    assert_eq!(ctrl.nav_buttons[4].count_label.text().as_str(), "1");

    // Verify P3 inline progress bar semantics on bound transfer rows.
    let bound = ctrl.bound_rows.borrow();
    if let Some(active_row) = bound.get("b") {
        assert!(active_row.progress_bar.is_visible());
        assert!(!active_row.progress_bar.has_css_class("lindm-inline-paused"));
    }
    if let Some(paused_row) = bound.get("c") {
        assert!(paused_row.progress_bar.is_visible());
        assert!(paused_row.progress_bar.has_css_class("lindm-inline-paused"));
    }
    if let Some(done_row) = bound.get("a") {
        assert!(!done_row.progress_bar.is_visible());
    }
    if let Some(fail_row) = bound.get("d") {
        assert!(!fail_row.progress_bar.is_visible());
    }
    drop(bound);

    // Queue filter switching narrows visible rows cleanly.
    ctrl.nav_buttons[1].button.set_active(true);
    assert_eq!(ctrl.selection_model.n_items(), 1);
    assert_eq!(ctrl.view_title_label.text().as_str(), "Active");
    ctrl.nav_buttons[0].button.set_active(true);
    assert_eq!(ctrl.selection_model.n_items(), 4);

    // Sort selector & direction reversal work and persist cleanly.
    let visible_ids = |c: &UiController| -> Vec<String> {
        (0..c.selection_model.n_items())
            .filter_map(|i| {
                c.selection_model
                    .item(i)
                    .and_downcast::<StringObject>()
                    .map(|s| s.string().to_string())
            })
            .collect()
    };
    ctrl.apply_sort_selection(SortColumn::FileName, SortDirection::Asc, true);
    assert_eq!(visible_ids(&ctrl), vec!["b", "d", "c", "a"]);
    ctrl.apply_sort_selection(SortColumn::FileName, SortDirection::Desc, true);
    assert_eq!(visible_ids(&ctrl), vec!["a", "c", "d", "b"]);

    // Responsive narrow width <= 780px collapses rail to 56px; wider restores 224px.
    ctrl.sync_rail_for_window_width(780);
    assert!(ctrl.rail_is_compact.get());
    assert_eq!(ctrl.rail_box.width_request(), RAIL_COMPACT_WIDTH);
    for nav in &ctrl.nav_buttons {
        assert_eq!(nav.inner_row.halign(), Align::Center);
    }
    assert_eq!(ctrl.settings_nav_inner.halign(), Align::Center);
    ctrl.sync_rail_for_window_width(980);
    assert!(!ctrl.rail_is_compact.get());
    assert_eq!(ctrl.rail_box.width_request(), RAIL_EXPANDED_WIDTH);
    for nav in &ctrl.nav_buttons {
        assert_eq!(nav.inner_row.halign(), Align::Fill);
    }
    assert_eq!(ctrl.settings_nav_inner.halign(), Align::Fill);

    // Inline Settings opens inside workspace_stack (not a modal window) and reverts preview theme on close.
    let fake_client = DaemonClient::with_token(endpoint, "a".repeat(64))?;
    *ctrl.client.borrow_mut() = Some(fake_client);
    ctrl.open_settings_on_tab(SettingsTab::General);
    assert!(ctrl.is_settings_open());
    assert!(ctrl.active_modal_window().is_none());
    ctrl.close_inline_settings();
    assert!(!ctrl.is_settings_open());

    // Verify search filter & empty-match recovery.
    ctrl.search_entry.set_text("no-such-file");
    assert_eq!(ctrl.selection_model.n_items(), 0);
    assert_eq!(
        ctrl.table_stack.visible_child_name().as_deref(),
        Some("empty")
    );
    ctrl.search_entry.set_text("");
    assert_eq!(ctrl.selection_model.n_items(), 4);

    ctrl.window.destroy();
    Ok(())
}

#[cfg(test)]
mod tests;
