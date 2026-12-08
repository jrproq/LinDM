use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk4::gdk;
use gtk4::gio::{ApplicationFlags, ApplicationHoldGuard};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CssProvider, Entry, Grid,
    HeaderBar, Label, ListBox, ListBoxRow, Orientation, PolicyType, ProgressBar, Revealer,
    RevealerTransitionType, ScrolledWindow, SelectionMode, Separator, SizeGroup, SizeGroupMode,
    ToggleButton, Window,
};
use lindm_core::{validate_download_url, PersistedStatus, SegmentSnapshot, Settings};
use tokio::sync::mpsc;

use crate::client::{
    format_bytes, format_eta, format_speed, format_status_label, segment_fraction,
    CreateDownloadRequest, DaemonClient, DaemonEndpoint, DaemonEvent, DownloadItem,
    DownloadTableModel, DownloadView, PairingRequest,
};
use crate::settings_dialog::open_settings_dialog;
use crate::tray::{
    open_with_default_app, send_completion_notification, spawn_tray, LindmTray, TrayCommand,
};

const APP_ID: &str = "io.github.lindm.ui";
const PAIRING_APPROVE_DELAY: Duration = Duration::from_millis(500);
const PAIRING_BANNER_TTL: Duration = Duration::from_secs(120);

#[derive(Debug, Clone)]
struct QueuedPairing {
    request: PairingRequest,
    received_at: Instant,
}

/// Pure-Rust FIFO queue for incoming pairing prompts so a new prompt never overwrites
/// the active confirmation banner under the user's cursor.
#[derive(Debug, Default)]
pub struct PairingQueue {
    active: Option<QueuedPairing>,
    queued: VecDeque<QueuedPairing>,
}

impl PairingQueue {
    /// Enqueues a pairing request. Returns `Some(request)` if it became active immediately,
    /// or `None` if another request is already active and this one was queued behind it.
    pub fn enqueue(&mut self, request: PairingRequest, now: Instant) -> Option<PairingRequest> {
        if self.active.is_none() {
            self.active = Some(QueuedPairing {
                request: request.clone(),
                received_at: now,
            });
            Some(request)
        } else {
            self.queued.push_back(QueuedPairing {
                request,
                received_at: now,
            });
            None
        }
    }

    /// Returns the currently displayed request ID, if any.
    pub fn active_id(&self) -> Option<&str> {
        self.active.as_ref().map(|entry| entry.request.request_id.as_str())
    }

    /// Marks the active request finished and promotes the next non-expired queued request,
    /// returning it along with its remaining TTL.
    pub fn finish_active_and_next(
        &mut self,
        now: Instant,
        ttl: Duration,
    ) -> Option<(PairingRequest, Duration)> {
        self.active = None;
        self.promote_next(now, ttl)
    }

    /// Expires the active request if its ID matches `request_id` and promotes the next
    /// non-expired queued request. Returns `None` if `request_id` is no longer active.
    pub fn expire_active_and_next(
        &mut self,
        request_id: &str,
        now: Instant,
        ttl: Duration,
    ) -> Option<Option<(PairingRequest, Duration)>> {
        if self.active_id() != Some(request_id) {
            return None;
        }
        self.active = None;
        Some(self.promote_next(now, ttl))
    }

    /// Number of waiting requests behind the active banner.
    pub fn queued_len(&self) -> usize {
        self.queued.len()
    }

    fn promote_next(&mut self, now: Instant, ttl: Duration) -> Option<(PairingRequest, Duration)> {
        while let Some(entry) = self.queued.pop_front() {
            let elapsed = now.saturating_duration_since(entry.received_at);
            if elapsed < ttl {
                let remaining = ttl.saturating_sub(elapsed);
                let req = entry.request.clone();
                self.active = Some(entry);
                return Some((req, remaining));
            }
        }
        None
    }
}

const COMPACT_CSS: &str = r#"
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
.lindm-pair-code {
    font-family: monospace;
    font-weight: 700;
    font-variant-numeric: tabular-nums;
    letter-spacing: 0.08em;
}
"#;

/// Launches the GTK4 desktop UI connected to `endpoint` (auto-spawning `lindm-daemon` if needed).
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
            existing.window.present();
            return;
        }

        install_css();
        let controller = UiController::new(gtk_app, endpoint.clone(), rt_activate.clone());
        controller.start_backend();
        controller.window.present();
        *state_activate.borrow_mut() = Some(controller);
    });

    // Pass empty argv so GTK does not reject custom CLI flags like --port / --config-dir.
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
}

struct SegmentRowWidgets {
    container: GtkBox,
    id_label: Label,
    range_label: Label,
    progress_bar: ProgressBar,
    detail_label: Label,
}

struct UiController {
    app: Application,
    hold_guard: RefCell<Option<ApplicationHoldGuard>>,
    window: ApplicationWindow,
    endpoint: DaemonEndpoint,
    rt: Arc<tokio::runtime::Runtime>,
    client: RefCell<Option<DaemonClient>>,
    tray_handle: RefCell<Option<ksni::Handle<LindmTray>>>,
    model: RefCell<DownloadTableModel>,
    settings: RefCell<Settings>,
    selected_id: RefCell<Option<String>>,

    // Table widgets
    cols: ColumnGroups,
    list_box: ListBox,
    empty_label: Label,
    row_widgets: RefCell<HashMap<String, DownloadRowWidgets>>,

    // Toolbar widgets
    add_btn: Button,
    pause_btn: Button,
    resume_btn: Button,
    delete_btn: Button,
    details_btn: ToggleButton,
    settings_btn: Button,

    // Expandable segment drawer widgets
    drawer_revealer: Revealer,
    drawer_title: Label,
    drawer_subtitle: Label,
    segment_box: GtkBox,
    segment_rows: RefCell<Vec<SegmentRowWidgets>>,

    // Pairing confirmation bar
    pair_revealer: Revealer,
    pair_label: Label,
    pair_code_label: Label,
    pair_approve_btn: Button,
    pair_deny_btn: Button,
    pairing_queue: RefCell<PairingQueue>,
    pairing_in_flight: Cell<bool>,
    pairing_delay_source: RefCell<Option<glib::SourceId>>,
    pairing_expiry_source: RefCell<Option<glib::SourceId>>,

    // Footer status bar
    status_label: Label,
    connection_label: Label,
}

impl UiController {
    fn new(app: &Application, endpoint: DaemonEndpoint, rt: Arc<tokio::runtime::Runtime>) -> Rc<Self> {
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
        let right_tools = GtkBox::new(Orientation::Horizontal, 6);
        right_tools.append(&details_btn);
        right_tools.append(&settings_btn);
        header.pack_end(&right_tools);

        window.set_titlebar(Some(&header));

        let root = GtkBox::new(Orientation::Vertical, 0);

        // Browser pairing confirmation bar (revealed on PairingRequested WS event)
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

        // Compact table header
        let cols = ColumnGroups::new();
        let table_header = build_table_header(&cols);
        root.append(&table_header);

        // Download rows list
        let list_box = ListBox::new();
        list_box.set_selection_mode(SelectionMode::Single);
        list_box.set_activate_on_single_click(false);

        let empty_label = Label::new(Some(
            "No downloads yet. Click \"Add URL\" to start a multi-connection download.",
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

        // Expandable live byte-range segment detail drawer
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

        let drawer_subtitle = Label::new(Some("Select a download to inspect live byte ranges."));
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

        // Compact footer status bar
        let status_bar = GtkBox::new(Orientation::Horizontal, 8);
        status_bar.add_css_class("lindm-status-bar");
        let status_label = Label::new(Some("Connecting to lindm-daemon…"));
        status_label.set_halign(Align::Start);
        status_label.set_hexpand(true);
        status_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        status_label.add_css_class("dim-label");

        let connection_label = Label::new(Some(&format!(
            "127.0.0.1:{}",
            endpoint.port
        )));
        connection_label.add_css_class("dim-label");
        connection_label.add_css_class("lindm-numeric");

        status_bar.append(&status_label);
        status_bar.append(&connection_label);
        root.append(&status_bar);

        window.set_child(Some(&root));

        let controller = Rc::new(Self {
            app: app.clone(),
            hold_guard: RefCell::new(Some(app.hold())),
            window: window.clone(),
            endpoint,
            rt,
            client: RefCell::new(None),
            tray_handle: RefCell::new(None),
            model: RefCell::new(DownloadTableModel::default()),
            settings: RefCell::new(Settings::default()),
            selected_id: RefCell::new(None),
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
            status_label,
            connection_label,
        });

        controller.wire_signals(&drawer_close);
        controller
    }

    fn wire_signals(self: &Rc<Self>, drawer_close: &Button) {
        // Closing main window hides to system tray only when a tray is active;
        // otherwise release hold_guard and exit cleanly so the user is never trapped.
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

        // Selection change updates toolbar sensitivity and detail drawer.
        {
            let ctrl = self.clone();
            self.list_box.connect_row_selected(move |_, row_opt| {
                let id = row_opt.and_then(|r| {
                    let name = r.widget_name();
                    if name.is_empty() {
                        None
                    } else {
                        Some(name.to_string())
                    }
                });
                *ctrl.selected_id.borrow_mut() = id;
                ctrl.refresh_toolbar_sensitivity();
                ctrl.refresh_drawer();
            });
        }

        // Double-clicking a row expands the per-segment detail drawer.
        {
            let ctrl = self.clone();
            self.list_box.connect_row_activated(move |_, _| {
                ctrl.details_btn.set_active(true);
                ctrl.drawer_revealer.set_reveal_child(true);
                ctrl.refresh_drawer();
            });
        }

        // Segments drawer toggle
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

        // Toolbar buttons
        {
            let ctrl = self.clone();
            self.add_btn.connect_clicked(move |_| ctrl.open_add_url_dialog());
        }
        {
            let ctrl = self.clone();
            self.pause_btn.connect_clicked(move |_| ctrl.action_pause_selected());
        }
        {
            let ctrl = self.clone();
            self.resume_btn.connect_clicked(move |_| ctrl.action_resume_selected());
        }
        {
            let ctrl = self.clone();
            self.delete_btn.connect_clicked(move |_| ctrl.action_delete_selected());
        }
        {
            let ctrl = self.clone();
            self.settings_btn.connect_clicked(move |_| ctrl.open_settings());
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
    }

    fn start_backend(self: &Rc<Self>) {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<DaemonEvent>();
        let (tray_tx, mut tray_rx) = mpsc::unbounded_channel::<TrayCommand>();

        // Connect or auto-spawn lindm-daemon + start WebSocket subscriber + start ksni tray.
        let ctrl_init = self.clone();
        let endpoint = self.endpoint.clone();
        let rt_init = self.rt.clone();

        glib::MainContext::default().spawn_local(async move {
            let tray_handle = rt_init
                .spawn(async move { spawn_tray(tray_tx).await })
                .await
                .ok()
                .flatten();
            *ctrl_init.tray_handle.borrow_mut() = tray_handle;

            let connect_endpoint = endpoint.clone();
            let connect_res = rt_init
                .spawn(async move { DaemonClient::connect_or_spawn(connect_endpoint).await })
                .await;

            let initial_client = match connect_res {
                Ok(Ok(client)) => {
                    *ctrl_init.client.borrow_mut() = Some(client.clone());
                    ctrl_init.status_label.set_text("Connected to lindm-daemon");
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
                        .set_text(&format!("Daemon connection failed: {err}; retrying…"));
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

        // Receive daemon events on GTK main thread (zero polling: tokio mpsc uses AtomicWaker).
        let ctrl_events = self.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Some(ev) = event_rx.recv().await {
                ctrl_events.handle_daemon_event(ev);
            }
        });

        // Receive ksni system tray commands on GTK main thread.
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
                    self.window.present();
                }
            }
            TrayCommand::ShowAddUrl => {
                self.window.present();
                self.open_add_url_dialog();
            }
            TrayCommand::ShowSettings => {
                self.window.present();
                self.open_settings();
            }
            TrayCommand::QuitUi => {
                if let Some(handle) = self.tray_handle.borrow_mut().take() {
                    self.rt.spawn(async move {
                        handle.shutdown().await;
                    });
                }
                let _ = self.hold_guard.borrow_mut().take();
                self.app.quit();
            }
        }
    }

    fn handle_daemon_event(self: &Rc<Self>, ev: DaemonEvent) {
        match ev {
            DaemonEvent::Connected => {
                self.connection_label.set_text(&format!(
                    "Connected • 127.0.0.1:{}",
                    self.endpoint.port
                ));
                self.status_label.set_text("Connected to lindm-daemon");
            }
            DaemonEvent::ClientUpdated(client) => {
                *self.client.borrow_mut() = Some(client);
            }
            DaemonEvent::Disconnected(reason) => {
                self.connection_label.set_text("Reconnecting…");
                self.status_label
                    .set_text(&format!("Daemon disconnected ({reason}); retrying…"));
            }
            DaemonEvent::DownloadsLoaded(items) => {
                let newly_completed = self.model.borrow_mut().sync_downloads(items);
                self.rebuild_or_update_table();
                for completed in newly_completed {
                    self.on_download_completed(&completed);
                }
            }
            DaemonEvent::Progress(frame) => {
                let (needs_refresh, newly_completed) =
                    self.model.borrow_mut().apply_progress(&frame);
                if frame.status == "cancelled" {
                    self.remove_row_widget(&frame.download_id);
                } else if needs_refresh {
                    self.refresh_downloads_async();
                } else {
                    self.update_single_row(&frame.download_id);
                }
                if let Some(completed) = newly_completed {
                    self.on_download_completed(&completed);
                }
                self.sync_tray_badge();
            }
            DaemonEvent::SettingsLoaded(settings) => {
                *self.settings.borrow_mut() = settings;
            }
            DaemonEvent::PairingRequested(req) => {
                self.show_pairing_request(req);
            }
        }
    }

    fn show_pairing_request(self: &Rc<Self>, req: PairingRequest) {
        let now = Instant::now();
        let immediate = self.pairing_queue.borrow_mut().enqueue(req, now);
        if let Some(active_req) = immediate {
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
        self.pair_label
            .set_text(&format!("Pair {} — Code:", req.client_name));
        self.pair_code_label.set_text(&req.code);
        self.pair_approve_btn.set_sensitive(false);
        self.pair_deny_btn.set_sensitive(true);
        self.pair_revealer.set_reveal_child(true);
        self.status_label.set_text(&format!(
            "Pairing requested by {} (code {})",
            req.client_name, req.code
        ));
        self.window.present();

        // Delay Approve sensitivity for 500 ms so a sudden banner cannot hijack an in-flight click.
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
                    ctrl_exp.status_label.set_text("Pairing request expired");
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
                        "Browser extension paired"
                    } else {
                        "Pairing request denied"
                    });
                }
                Ok(Err(err)) => ctrl
                    .status_label
                    .set_text(&format!("Pairing update failed: {err}")),
                Err(err) => ctrl
                    .status_label
                    .set_text(&format!("Pairing task failed: {err}")),
            }
            ctrl.advance_pairing_queue();
        });
    }

    fn refresh_downloads_async(self: &Rc<Self>) {
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let rt = self.rt.clone();
        let ctrl = self.clone();
        glib::MainContext::default().spawn_local(async move {
            if let Ok(Ok(items)) = rt.spawn(async move { client.list_downloads().await }).await {
                ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(items));
            }
        });
    }

    fn rebuild_or_update_table(&self) {
        let views: Vec<DownloadView> = self.model.borrow().iter().cloned().collect();
        let valid_ids: HashMap<&str, ()> = views.iter().map(|v| (v.item.id.as_str(), ())).collect();

        // Remove stale row widgets.
        let stale: Vec<String> = self
            .row_widgets
            .borrow()
            .keys()
            .filter(|id| !valid_ids.contains_key(id.as_str()))
            .cloned()
            .collect();
        for id in stale {
            self.remove_row_widget(&id);
        }

        for view in &views {
            if !self.row_widgets.borrow().contains_key(&view.item.id) {
                let widgets = create_download_row(&self.cols, view);
                self.list_box.append(&widgets.row);
                self.row_widgets
                    .borrow_mut()
                    .insert(view.item.id.clone(), widgets);
            } else if let Some(widgets) = self.row_widgets.borrow().get(&view.item.id) {
                apply_view_to_row(widgets, view);
            }
        }

        self.empty_label.set_visible(views.is_empty());
        self.refresh_toolbar_sensitivity();
        self.refresh_drawer();
        self.sync_tray_badge();
    }

    fn update_single_row(&self, id: &str) {
        let model = self.model.borrow();
        let Some(view) = model.get(id) else {
            return;
        };
        if let Some(widgets) = self.row_widgets.borrow().get(id) {
            apply_view_to_row(widgets, view);
        }
        drop(model);

        if self.selected_id.borrow().as_deref() == Some(id) {
            self.refresh_toolbar_sensitivity();
            self.refresh_drawer();
        }
    }

    fn remove_row_widget(&self, id: &str) {
        if let Some(widgets) = self.row_widgets.borrow_mut().remove(id) {
            self.list_box.remove(&widgets.row);
        }
        if self.selected_id.borrow().as_deref() == Some(id) {
            *self.selected_id.borrow_mut() = None;
        }
        self.empty_label.set_visible(self.model.borrow().is_empty());
        self.refresh_toolbar_sensitivity();
        self.refresh_drawer();
        self.sync_tray_badge();
    }

    fn refresh_toolbar_sensitivity(&self) {
        let selected = self.selected_id.borrow().clone();
        let status = selected
            .as_deref()
            .and_then(|id| self.model.borrow().get(id).map(|v| v.item.status));

        match status {
            Some(PersistedStatus::Downloading | PersistedStatus::Queued) => {
                self.pause_btn.set_sensitive(true);
                self.resume_btn.set_sensitive(false);
                self.delete_btn.set_sensitive(true);
            }
            Some(PersistedStatus::Paused | PersistedStatus::Failed) => {
                self.pause_btn.set_sensitive(false);
                self.resume_btn.set_sensitive(true);
                self.delete_btn.set_sensitive(true);
            }
            Some(PersistedStatus::Completed) => {
                self.pause_btn.set_sensitive(false);
                self.resume_btn.set_sensitive(false);
                self.delete_btn.set_sensitive(true);
            }
            None => {
                self.pause_btn.set_sensitive(false);
                self.resume_btn.set_sensitive(false);
                self.delete_btn.set_sensitive(false);
            }
        }
    }

    fn refresh_drawer(&self) {
        if !self.drawer_revealer.reveals_child() {
            return;
        }

        let selected_view = self
            .selected_id
            .borrow()
            .as_deref()
            .and_then(|id| self.model.borrow().get(id).cloned());

        let Some(view) = selected_view else {
            self.drawer_title.set_text("Connection Segments");
            self.drawer_subtitle
                .set_text("Select a download to inspect live byte ranges.");
            self.clear_segment_rows();
            return;
        };

        let seg_count = view.item.segments.len();
        self.drawer_title.set_text(&format!(
            "{} — {} segment{}",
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
        if let Some(handle) = self.tray_handle.borrow().clone() {
            self.rt.spawn(async move {
                handle
                    .update(move |tray: &mut LindmTray| {
                        tray.set_active_downloads(active);
                    })
                    .await;
            });
        }
    }

    fn open_add_url_dialog(self: &Rc<Self>) {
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
                err_label.set_text("Not connected to lindm-daemon yet.");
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
                        let completed = ctrl_done.model.borrow_mut().upsert_item(item);
                        ctrl_done.rebuild_or_update_table();
                        if let Some(row_widgets) = ctrl_done.row_widgets.borrow().get(&id) {
                            ctrl_done.list_box.select_row(Some(&row_widgets.row));
                        }
                        if let Some(done_item) = completed {
                            ctrl_done.on_download_completed(&done_item);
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
        dialog.present();
    }

    fn action_pause_selected(self: &Rc<Self>) {
        let Some(id) = self.selected_id.borrow().clone() else {
            return;
        };
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        let rt = self.rt.clone();
        glib::MainContext::default().spawn_local(async move {
            match rt.spawn(async move { client.pause_download(&id).await }).await {
                Ok(Ok(item)) => {
                    ctrl.model.borrow_mut().upsert_item(item);
                    ctrl.rebuild_or_update_table();
                    ctrl.status_label.set_text("Download paused");
                }
                Ok(Err(err)) => ctrl.status_label.set_text(&format!("Pause failed: {err}")),
                Err(err) => ctrl.status_label.set_text(&format!("Pause task failed: {err}")),
            }
        });
    }

    fn action_resume_selected(self: &Rc<Self>) {
        let Some(id) = self.selected_id.borrow().clone() else {
            return;
        };
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        let rt = self.rt.clone();
        glib::MainContext::default().spawn_local(async move {
            match rt
                .spawn(async move { client.resume_download(&id).await })
                .await
            {
                Ok(Ok(item)) => {
                    ctrl.model.borrow_mut().upsert_item(item);
                    ctrl.rebuild_or_update_table();
                    ctrl.status_label.set_text("Download resumed");
                }
                Ok(Err(err)) => ctrl
                    .status_label
                    .set_text(&format!("Resume failed: {err}")),
                Err(err) => ctrl
                    .status_label
                    .set_text(&format!("Resume task failed: {err}")),
            }
        });
    }

    fn action_delete_selected(self: &Rc<Self>) {
        let Some(id) = self.selected_id.borrow().clone() else {
            return;
        };
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        let rt = self.rt.clone();
        let id_for_remove = id.clone();
        glib::MainContext::default().spawn_local(async move {
            match rt
                .spawn(async move { client.cancel_download(&id).await })
                .await
            {
                Ok(Ok(_)) => {
                    ctrl.model.borrow_mut().remove(&id_for_remove);
                    ctrl.remove_row_widget(&id_for_remove);
                    ctrl.status_label.set_text("Download removed");
                }
                Ok(Err(err)) => ctrl
                    .status_label
                    .set_text(&format!("Delete failed: {err}")),
                Err(err) => ctrl
                    .status_label
                    .set_text(&format!("Delete task failed: {err}")),
            }
        });
    }

    fn open_settings(self: &Rc<Self>) {
        let Some(client) = self.client.borrow().clone() else {
            self.status_label
                .set_text("Wait until connected to lindm-daemon before opening Settings.");
            return;
        };
        let current = self.settings.borrow().clone();
        let ctrl = self.clone();
        open_settings_dialog(
            self.window.upcast_ref::<Window>(),
            client,
            self.rt.clone(),
            current,
            move |saved| {
                *ctrl.settings.borrow_mut() = saved;
                ctrl.status_label.set_text("Settings saved");
            },
        );
    }

    fn on_download_completed(&self, item: &DownloadItem) {
        let filename = item.filename.clone();
        let dest_path = item.dest_path.clone();
        self.rt.spawn(async move {
            send_completion_notification(&filename, &dest_path).await;
        });
        self.status_label
            .set_text(&format!("Completed: {}", item.filename));

        if self.settings.borrow().general.show_completion_dialog {
            show_completion_dialog(
                self.window.upcast_ref::<Window>(),
                item,
                self.rt.clone(),
            );
        }
    }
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
    };
    apply_view_to_row(&widgets, view);
    widgets
}

fn apply_view_to_row(w: &DownloadRowWidgets, view: &DownloadView) {
    w.filename.set_text(&view.item.filename);
    w.filename
        .set_tooltip_text(Some(&view.item.dest_path.to_string_lossy()));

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
    let error_tip = (view.item.status == PersistedStatus::Failed)
        .then_some(view.item.last_error.as_deref())
        .flatten();
    w.row.set_tooltip_text(error_tip);
    w.status.set_tooltip_text(error_tip);

    let speed_text = if view.item.status == PersistedStatus::Downloading {
        format_speed(view.speed_bps)
    } else {
        "—".to_string()
    };
    w.speed.set_text(&speed_text);

    let eta_text = if view.item.status == PersistedStatus::Downloading {
        format_eta(view.eta_seconds)
    } else {
        "—".to_string()
    };
    w.eta.set_text(&eta_text);

    let conn_text = if view.item.status == PersistedStatus::Downloading {
        let active = view.active_connections();
        let total = view.item.segments.len().max(active);
        format!("{active}/{total}")
    } else if !view.item.segments.is_empty() {
        format!("0/{}", view.item.segments.len())
    } else {
        "—".to_string()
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
    w.id_label.set_text(&format!("Conn #{}", seg.segment_id + 1));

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

fn show_completion_dialog(
    parent: &Window,
    item: &DownloadItem,
    rt: Arc<tokio::runtime::Runtime>,
) {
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

    root.append(&title);
    root.append(&detail);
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
