use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use eframe::egui;
use lindm_client::{
    apply_never_show_completion_dialog, format_bytes, format_eta, format_pairing_banner_label,
    format_speed, format_status_label, persist_disable_completion_dialog, CreateDownloadRequest,
    DaemonClient, DaemonEndpoint, DaemonEvent, DownloadItem, DownloadTableModel, PairingQueue,
};
use lindm_core::{
    validate_download_url, PersistedStatus, Settings, MAX_CONNECTIONS, MIN_CONNECTIONS,
};
use tokio::sync::mpsc;

use crate::cli::UiCliOptions;
use crate::icon::{generate_rgba_icon, ICON_SIZE};
use crate::instance::{bind_instance, focus_existing_ui, InstanceGuard, UI_INSTANCE_FILE};
use crate::shell::{open_file, open_folder, spawn_tray_if_needed};
use crate::state::{
    completion_dialog_subtitle, decide_close_action, AtomicFlagGuard, CloseAction, FilterTab,
    SettingsDraft,
};

const PAIRING_APPROVE_DELAY: Duration = Duration::from_millis(500);
const PAIRING_BANNER_TTL: Duration = Duration::from_secs(120);

pub fn run(opts: UiCliOptions) -> anyhow::Result<()> {
    if let Some(completed_id) = opts.completed_id {
        return run_completed_dialog(opts.endpoint, completed_id);
    }

    if focus_existing_ui(&opts.endpoint.config_dir) {
        return Ok(());
    }

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .context("failed to initialize async runtime")?,
    );

    let endpoint = opts.endpoint;
    let icon = Arc::new(egui::IconData {
        rgba: generate_rgba_icon(),
        width: ICON_SIZE,
        height: ICON_SIZE,
    });
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([900.0, 560.0])
            .with_min_inner_size([680.0, 420.0])
            .with_icon(icon),
        ..Default::default()
    };

    eframe::run_native(
        "LinDM",
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(MainWindowApp::new(
                cc.egui_ctx.clone(),
                endpoint,
                rt,
            )))
        }),
    )
    .map_err(|err| anyhow::anyhow!("eframe error: {err}"))
}

fn run_completed_dialog(endpoint: DaemonEndpoint, download_id: String) -> anyhow::Result<()> {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .context("failed to initialize async runtime")?,
    );

    let loaded = rt.block_on(async {
        let Some(client) = DaemonClient::try_connect_existing(endpoint).await? else {
            return Ok(None);
        };
        let downloads = client.list_downloads().await?;
        let Some(item) = downloads.into_iter().find(|d| d.id == download_id) else {
            return Ok(None);
        };
        let settings = client.get_settings().await.unwrap_or_default();
        anyhow::Ok(Some((client, item, settings)))
    })?;

    let Some((client, item, settings)) = loaded else {
        return Ok(());
    };
    if !settings.general.show_completion_dialog {
        return Ok(());
    }

    let icon = Arc::new(egui::IconData {
        rgba: generate_rgba_icon(),
        width: ICON_SIZE,
        height: ICON_SIZE,
    });
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([460.0, 210.0])
            .with_resizable(false)
            .with_icon(icon),
        ..Default::default()
    };

    eframe::run_native(
        "Download Complete",
        native_options,
        Box::new(move |_cc| {
            Ok(Box::new(StandaloneCompletionApp {
                rt,
                client,
                item,
                settings,
                never_show: false,
                persisted_never_show: false,
            }))
        }),
    )
    .map_err(|err| anyhow::anyhow!("eframe completion dialog error: {err}"))
}

enum UiMessage {
    Daemon(DaemonEvent),
    Status(String),
    AddDownloadResult(Result<DownloadItem, String>),
    SettingsSaved(Result<Settings, String>),
    DownloadDirPicked(Option<PathBuf>),
    PairingResolved(Result<(), String>),
    ShutdownComplete,
}

struct CompletionPopup {
    item: DownloadItem,
    never_show: bool,
}

#[derive(Default)]
struct AddUrlModal {
    open: bool,
    url: String,
    filename: String,
    referer: String,
    checksum: String,
    error: Option<String>,
    submitting: bool,
}

struct MainWindowApp {
    endpoint: DaemonEndpoint,
    rt: Arc<tokio::runtime::Runtime>,
    _instance_guard: Option<InstanceGuard>,
    client: Option<DaemonClient>,
    tx: mpsc::UnboundedSender<UiMessage>,
    rx: mpsc::UnboundedReceiver<UiMessage>,
    model: DownloadTableModel,
    settings: Settings,
    settings_draft: SettingsDraft,
    settings_error: Option<String>,
    settings_saving: bool,
    picking_download_dir: bool,
    show_settings: bool,
    filter_tab: FilterTab,
    add_modal: AddUrlModal,
    pairing_queue: PairingQueue,
    pairing_in_flight: bool,
    completion_popups: VecDeque<CompletionPopup>,
    confirm_quit_active: bool,
    shutting_down: bool,
    allow_close: bool,
    tray_bootstrapped: bool,
    refresh_in_flight: Arc<AtomicBool>,
    connected: bool,
    status_text: String,
}

impl MainWindowApp {
    fn new(ctx: egui::Context, endpoint: DaemonEndpoint, rt: Arc<tokio::runtime::Runtime>) -> Self {
        let focus_ctx = ctx.clone();
        let instance_guard = bind_instance(&endpoint.config_dir, UI_INSTANCE_FILE, move || {
            focus_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            focus_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            focus_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            focus_ctx.request_repaint();
        })
        .ok();

        let (tx, rx) = mpsc::unbounded_channel();
        let (daemon_tx, mut daemon_rx) = mpsc::unbounded_channel();
        let loop_endpoint = endpoint.clone();
        rt.spawn(async move {
            DaemonClient::run_events_loop_from_endpoint(loop_endpoint, None, daemon_tx).await;
        });

        let bridge_tx = tx.clone();
        let bridge_ctx = ctx;
        rt.spawn(async move {
            while let Some(ev) = daemon_rx.recv().await {
                if bridge_tx.send(UiMessage::Daemon(ev)).is_err() {
                    break;
                }
                while let Ok(next_ev) = daemon_rx.try_recv() {
                    if bridge_tx.send(UiMessage::Daemon(next_ev)).is_err() {
                        return;
                    }
                }
                bridge_ctx.request_repaint();
            }
        });

        let settings = Settings::default();
        let settings_draft = SettingsDraft::from_settings(&settings);

        Self {
            endpoint,
            rt,
            _instance_guard: instance_guard,
            client: None,
            tx,
            rx,
            model: DownloadTableModel::default(),
            settings,
            settings_draft,
            settings_error: None,
            settings_saving: false,
            picking_download_dir: false,
            show_settings: false,
            filter_tab: FilterTab::All,
            add_modal: AddUrlModal::default(),
            pairing_queue: PairingQueue::default(),
            pairing_in_flight: false,
            completion_popups: VecDeque::new(),
            confirm_quit_active: false,
            shutting_down: false,
            allow_close: false,
            tray_bootstrapped: false,
            refresh_in_flight: Arc::new(AtomicBool::new(false)),
            connected: false,
            status_text: "Connecting to lindm-daemon…".to_string(),
        }
    }

    fn drain_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                UiMessage::Daemon(ev) => self.handle_daemon_event(ctx, ev),
                UiMessage::Status(text) => self.status_text = text,
                UiMessage::AddDownloadResult(res) => {
                    self.add_modal.submitting = false;
                    match res {
                        Ok(item) => {
                            let done = self.model.upsert_item(item);
                            if let Some(completed) = done {
                                self.enqueue_completion_popup(completed);
                            }
                            self.add_modal = AddUrlModal::default();
                            self.status_text = "Download started".to_string();
                        }
                        Err(err) => {
                            self.add_modal.error = Some(err);
                        }
                    }
                }
                UiMessage::SettingsSaved(res) => {
                    self.settings_saving = false;
                    match res {
                        Ok(saved) => {
                            if saved.general.close_to_tray {
                                self.spawn_tray_async();
                            }
                            self.settings_draft = SettingsDraft::from_settings(&saved);
                            self.settings = saved;
                            self.settings_error = None;
                            self.show_settings = false;
                            self.status_text = "Settings saved".to_string();
                        }
                        Err(err) => {
                            self.settings_error = Some(err);
                        }
                    }
                }
                UiMessage::DownloadDirPicked(picked) => {
                    self.picking_download_dir = false;
                    if let Some(dir) = picked {
                        self.settings_draft.download_dir = dir.to_string_lossy().into_owned();
                    }
                }
                UiMessage::PairingResolved(res) => {
                    self.pairing_in_flight = false;
                    let _ = self
                        .pairing_queue
                        .finish_active_and_next(Instant::now(), PAIRING_BANNER_TTL);
                    if let Err(err) = res {
                        self.status_text = format!("Pairing decision failed: {err}");
                    }
                }
                UiMessage::ShutdownComplete => {
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn handle_daemon_event(&mut self, ctx: &egui::Context, ev: DaemonEvent) {
        match ev {
            DaemonEvent::Connected => {
                self.connected = true;
                self.status_text = "Connected to lindm-daemon".to_string();
            }
            DaemonEvent::ClientUpdated(client) => {
                self.client = Some(client);
            }
            DaemonEvent::Disconnected(reason) => {
                self.connected = false;
                self.status_text = format!("Daemon disconnected ({reason}); retrying…");
            }
            DaemonEvent::DownloadsLoaded(items) => {
                let completed = self.model.sync_downloads(items);
                for item in completed {
                    self.enqueue_completion_popup(item);
                }
            }
            DaemonEvent::Progress(frame) => {
                let (needs_refresh, completed) = self.model.apply_progress(&frame);
                if needs_refresh {
                    self.refresh_downloads(ctx);
                }
                if let Some(item) = completed {
                    self.enqueue_completion_popup(item);
                }
            }
            DaemonEvent::SettingsLoaded(settings) => {
                if !self.tray_bootstrapped && settings.general.close_to_tray {
                    self.tray_bootstrapped = true;
                    self.spawn_tray_async();
                }
                if !self.show_settings {
                    self.settings_draft = SettingsDraft::from_settings(&settings);
                }
                self.settings = settings;
            }
            DaemonEvent::PairingRequested(req) => {
                if self.pairing_queue.enqueue(req, Instant::now()).is_some() {
                    ctx.request_repaint_after(PAIRING_APPROVE_DELAY);
                }
            }
            DaemonEvent::Shutdown => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn enqueue_completion_popup(&mut self, item: DownloadItem) {
        self.status_text = format!("Completed: {}", item.filename);
        if self.settings.general.show_completion_dialog {
            self.completion_popups.push_back(CompletionPopup {
                item,
                never_show: false,
            });
        }
    }

    fn disable_completion_dialog(&mut self, ctx: &egui::Context) {
        if !apply_never_show_completion_dialog(&mut self.settings, true) {
            return;
        }
        self.settings_draft.show_completion_dialog = false;
        let Some(client) = self.client.clone() else {
            return;
        };
        let fallback = self.settings.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            if let Err(err) = persist_disable_completion_dialog(&client, fallback).await {
                let _ = tx.send(UiMessage::Status(format!(
                    "Failed to save completion dialog preference: {err}"
                )));
                repaint_ctx.request_repaint();
            }
        });
    }

    fn spawn_tray_async(&self) {
        let endpoint = self.endpoint.clone();
        self.rt.spawn_blocking(move || {
            spawn_tray_if_needed(&endpoint);
        });
    }

    fn refresh_downloads(&self, ctx: &egui::Context) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(guard) = AtomicFlagGuard::try_acquire(&self.refresh_in_flight) else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let _guard = guard;
            let res = client.list_downloads().await;
            drop(_guard);
            if let Ok(items) = res {
                let _ = tx.send(UiMessage::Daemon(DaemonEvent::DownloadsLoaded(items)));
                repaint_ctx.request_repaint();
            }
        });
    }

    fn run_download_action(&self, ctx: &egui::Context, id: String, action: RowAction) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let result = match action {
                RowAction::Pause => client
                    .pause_download(&id)
                    .await
                    .map(|_| "Download paused".to_string()),
                RowAction::Resume => client
                    .resume_download(&id)
                    .await
                    .map(|_| "Download resumed".to_string()),
                RowAction::Cancel => client
                    .cancel_download_with_options(&id, false)
                    .await
                    .map(|_| "Download removed".to_string()),
            };
            let msg = match result {
                Ok(text) => text,
                Err(err) => format!("Action failed: {err}"),
            };
            let _ = tx.send(UiMessage::Status(msg));
            if let Ok(items) = client.list_downloads().await {
                let _ = tx.send(UiMessage::Daemon(DaemonEvent::DownloadsLoaded(items)));
            }
            repaint_ctx.request_repaint();
        });
    }

    fn submit_add_url(&mut self, ctx: &egui::Context) {
        let raw_url = self.add_modal.url.trim().to_string();
        if let Err(err) = validate_download_url(&raw_url) {
            self.add_modal.error = Some(err.to_string());
            return;
        }
        let Some(client) = self.client.clone() else {
            self.add_modal.error = Some("Not connected to lindm-daemon yet.".to_string());
            return;
        };
        let req = CreateDownloadRequest {
            url: raw_url,
            filename: non_empty(&self.add_modal.filename),
            referer: non_empty(&self.add_modal.referer),
            checksum: non_empty(&self.add_modal.checksum),
            ..Default::default()
        };
        self.add_modal.submitting = true;
        self.add_modal.error = None;
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client
                .create_download(&req)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::AddDownloadResult(res));
            repaint_ctx.request_repaint();
        });
    }

    fn pick_download_dir(&mut self, ctx: &egui::Context) {
        if self.picking_download_dir {
            return;
        }
        self.picking_download_dir = true;
        let initial = self.settings_draft.download_dir.trim().to_string();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn_blocking(move || {
            let mut dialog = rfd::FileDialog::new().set_title("Select Downloads Folder");
            if !initial.is_empty() && Path::new(&initial).is_dir() {
                dialog = dialog.set_directory(&initial);
            }
            let picked = dialog.pick_folder();
            let _ = tx.send(UiMessage::DownloadDirPicked(picked));
            repaint_ctx.request_repaint();
        });
    }

    fn save_settings(&mut self, ctx: &egui::Context) {
        let candidate = match self.settings_draft.apply_to(&self.settings) {
            Ok(valid) => valid,
            Err(err) => {
                self.settings_error = Some(err);
                return;
            }
        };
        let Some(client) = self.client.clone() else {
            self.settings_error = Some("Not connected to lindm-daemon yet.".to_string());
            return;
        };
        self.settings_saving = true;
        self.settings_error = None;
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client
                .update_settings(&candidate)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::SettingsSaved(res));
            repaint_ctx.request_repaint();
        });
    }

    fn respond_to_pairing(&mut self, ctx: &egui::Context, approve: bool) {
        let Some(request_id) = self.pairing_queue.active_id().map(ToOwned::to_owned) else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        self.pairing_in_flight = true;
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = if approve {
                client.approve_pairing(&request_id).await
            } else {
                client.deny_pairing(&request_id).await
            }
            .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::PairingResolved(res));
            repaint_ctx.request_repaint();
        });
    }

    fn begin_shutdown_all(&mut self, ctx: &egui::Context) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        self.confirm_quit_active = false;
        self.status_text = "Shutting down LinDM…".to_string();
        let client = self.client.clone();
        let endpoint = self.endpoint.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let resolved = match client {
                Some(c) => Some(c),
                None => DaemonClient::try_connect_existing(endpoint)
                    .await
                    .ok()
                    .flatten(),
            };
            if let Some(c) = resolved {
                let _ = c.shutdown_daemon().await;
            }
            let _ = tx.send(UiMessage::ShutdownComplete);
            repaint_ctx.request_repaint();
        });
    }

    fn prune_expired_pairing(&mut self, ctx: &egui::Context) {
        if self.pairing_in_flight {
            return;
        }
        let now = Instant::now();
        if let (Some(id), Some(received_at)) = (
            self.pairing_queue.active_id().map(ToOwned::to_owned),
            self.pairing_queue.active_received_at(),
        ) {
            let elapsed = now.saturating_duration_since(received_at);
            if elapsed >= PAIRING_BANNER_TTL {
                let _ = self
                    .pairing_queue
                    .expire_active_and_next(&id, now, PAIRING_BANNER_TTL);
            } else if elapsed < PAIRING_APPROVE_DELAY {
                ctx.request_repaint_after(PAIRING_APPROVE_DELAY.saturating_sub(elapsed));
            }
        }
    }

    fn render_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("+ Add URL").clicked() {
                    self.add_modal.open = true;
                    self.add_modal.error = None;
                }
                ui.separator();
                for (tab, label) in [
                    (FilterTab::All, "All"),
                    (FilterTab::Active, "Active"),
                    (FilterTab::Paused, "Paused"),
                    (FilterTab::Completed, "Completed"),
                ] {
                    if ui
                        .selectable_label(!self.show_settings && self.filter_tab == tab, label)
                        .clicked()
                    {
                        self.show_settings = false;
                        self.filter_tab = tab;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let settings_label = if self.show_settings {
                        "Downloads"
                    } else {
                        "Settings"
                    };
                    if ui.button(settings_label).clicked() {
                        self.show_settings = !self.show_settings;
                        if self.show_settings {
                            self.settings_draft = SettingsDraft::from_settings(&self.settings);
                            self.settings_error = None;
                        }
                    }
                });
            });
            ui.add_space(4.0);
        });
    }

    fn render_pairing_banner(&mut self, ctx: &egui::Context) {
        let Some(req) = self.pairing_queue.active().cloned() else {
            return;
        };
        let approve_ready = self.pairing_queue.active_received_at().is_some_and(|at| {
            Instant::now().saturating_duration_since(at) >= PAIRING_APPROVE_DELAY
        });
        let mut decision = None;
        egui::TopBottomPanel::top("pairing_banner").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(format_pairing_banner_label(&req));
                ui.monospace(egui::RichText::new(&req.code).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            approve_ready && !self.pairing_in_flight,
                            egui::Button::new("Approve"),
                        )
                        .clicked()
                    {
                        decision = Some(true);
                    }
                    if ui
                        .add_enabled(!self.pairing_in_flight, egui::Button::new("Deny"))
                        .clicked()
                    {
                        decision = Some(false);
                    }
                });
            });
            ui.add_space(4.0);
        });
        if let Some(approve) = decision {
            self.respond_to_pairing(ctx, approve);
        }
    }

    fn render_status_bar(&self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status_text);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let conn = if self.connected {
                        format!("Connected • 127.0.0.1:{}", self.endpoint.port)
                    } else {
                        format!("127.0.0.1:{}", self.endpoint.port)
                    };
                    ui.label(conn);
                });
            });
        });
    }

    fn render_downloads_view(&mut self, ctx: &egui::Context) {
        let mut pending_action: Option<(String, RowAction)> = None;
        let filter_tab = self.filter_tab;
        let model = &self.model;
        egui::CentralPanel::default().show(ctx, |ui| {
            let mut filtered = model
                .iter()
                .filter(|v| filter_tab.matches(v.item.status))
                .peekable();

            if filtered.peek().is_none() {
                ui.centered_and_justified(|ui| {
                    ui.label("No downloads to show. Click \"+ Add URL\" to start a download.");
                });
                return;
            }

            egui::ScrollArea::vertical().show(ui, |ui| {
                for view in filtered {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let name_resp =
                                ui.label(egui::RichText::new(&view.item.filename).strong());
                            name_resp
                                .on_hover_text(view.item.dest_path.to_string_lossy().into_owned());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let remove_label =
                                        if view.item.status == PersistedStatus::Completed {
                                            "Remove"
                                        } else {
                                            "Cancel"
                                        };
                                    if ui.button(remove_label).clicked() {
                                        pending_action =
                                            Some((view.item.id.clone(), RowAction::Cancel));
                                    }
                                    if ui.button("Open Folder").clicked() {
                                        open_folder(&view.item.dest_path);
                                    }
                                    if view.item.status == PersistedStatus::Completed
                                        && ui.button("Open File").clicked()
                                    {
                                        open_file(&view.item.dest_path);
                                    }
                                    match view.item.status {
                                        PersistedStatus::Downloading | PersistedStatus::Queued => {
                                            if ui.button("Pause").clicked() {
                                                pending_action =
                                                    Some((view.item.id.clone(), RowAction::Pause));
                                            }
                                        }
                                        PersistedStatus::Paused | PersistedStatus::Failed => {
                                            if ui.button("Resume").clicked() {
                                                pending_action =
                                                    Some((view.item.id.clone(), RowAction::Resume));
                                            }
                                        }
                                        PersistedStatus::Completed => {}
                                    }
                                },
                            );
                        });

                        let frac = view.progress_fraction().unwrap_or(0.0) as f32;
                        let status_label = format_status_label(view);
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .desired_width(ui.available_width())
                                .text(status_label),
                        );

                        ui.horizontal(|ui| {
                            let size_text = match view.item.total_bytes {
                                Some(total) => format!(
                                    "{} / {}",
                                    format_bytes(view.item.downloaded_bytes),
                                    format_bytes(total)
                                ),
                                None => format_bytes(view.item.downloaded_bytes),
                            };
                            ui.label(size_text);
                            ui.separator();
                            ui.label(format!("Speed: {}", format_speed(view.speed_bps)));
                            ui.separator();
                            ui.label(format!("ETA: {}", format_eta(view.eta_seconds)));
                        });

                        if view.item.status == PersistedStatus::Failed {
                            if let Some(err) = &view.item.last_error {
                                ui.colored_label(
                                    egui::Color32::from_rgb(220, 70, 70),
                                    format!("Error: {err}"),
                                );
                            }
                        }
                    });
                    ui.add_space(4.0);
                }
            });
        });

        if let Some((id, action)) = pending_action {
            self.run_download_action(ctx, id, action);
        }
    }

    fn render_settings_view(&mut self, ctx: &egui::Context) {
        let mut trigger_save = false;
        let mut trigger_pick_dir = false;
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Settings");
            ui.add_space(8.0);
            egui::Grid::new("settings_grid")
                .num_columns(2)
                .spacing([12.0, 10.0])
                .show(ui, |ui| {
                    ui.label("Downloads directory:");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.settings_draft.download_dir)
                                .desired_width(384.0),
                        );
                        if ui
                            .add_enabled(!self.picking_download_dir, egui::Button::new("..."))
                            .on_hover_text("Browse for Downloads folder")
                            .clicked()
                        {
                            trigger_pick_dir = true;
                        }
                    });
                    ui.end_row();

                    ui.label("Max connections:");
                    ui.add(
                        egui::DragValue::new(&mut self.settings_draft.max_connections)
                            .range(MIN_CONNECTIONS..=MAX_CONNECTIONS),
                    );
                    ui.end_row();

                    ui.label("Speed limit (KB/s, 0 = unlimited):");
                    ui.add(
                        egui::DragValue::new(&mut self.settings_draft.bandwidth_limit_kbps)
                            .range(0..=1_000_000),
                    );
                    ui.end_row();
                });

            ui.add_space(10.0);
            ui.checkbox(
                &mut self.settings_draft.autostart,
                "Start at Windows sign-in",
            );
            ui.checkbox(
                &mut self.settings_draft.close_to_tray,
                "Keep running in background when closed",
            );
            ui.checkbox(
                &mut self.settings_draft.show_completion_dialog,
                "Show completion dialog when finished",
            );

            if let Some(err) = &self.settings_error {
                ui.add_space(8.0);
                ui.colored_label(egui::Color32::from_rgb(220, 70, 70), err);
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.settings_saving, egui::Button::new("Save"))
                    .clicked()
                {
                    trigger_save = true;
                }
                if ui.button("Cancel").clicked() {
                    self.settings_draft = SettingsDraft::from_settings(&self.settings);
                    self.settings_error = None;
                    self.show_settings = false;
                }
            });
        });

        if trigger_pick_dir {
            self.pick_download_dir(ctx);
        }
        if trigger_save {
            self.save_settings(ctx);
        }
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        if self.add_modal.open {
            let mut open = self.add_modal.open;
            let mut submit = false;
            let mut cancel = false;
            egui::Window::new("Add Download URL")
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ctx, |ui| {
                    egui::Grid::new("add_url_grid")
                        .num_columns(2)
                        .spacing([10.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("URL:");
                            let url_resp = ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.url)
                                    .desired_width(360.0)
                                    .hint_text("https://example.com/file.iso"),
                            );
                            if url_resp.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter))
                            {
                                submit = true;
                            }
                            ui.end_row();

                            ui.label("Save as:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.filename)
                                    .desired_width(360.0)
                                    .hint_text("Optional filename override"),
                            );
                            ui.end_row();

                            ui.label("Referer:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.referer)
                                    .desired_width(360.0)
                                    .hint_text("Optional HTTP Referer"),
                            );
                            ui.end_row();

                            ui.label("Checksum:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.checksum)
                                    .desired_width(360.0)
                                    .hint_text("Optional sha256:... or sha512:..."),
                            );
                            ui.end_row();
                        });

                    if let Some(err) = &self.add_modal.error {
                        ui.add_space(6.0);
                        ui.colored_label(egui::Color32::from_rgb(220, 70, 70), err);
                    }

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!self.add_modal.submitting, egui::Button::new("Download"))
                            .clicked()
                        {
                            submit = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
            if cancel {
                open = false;
            }
            self.add_modal.open = open;
            if submit && !self.add_modal.submitting {
                self.submit_add_url(ctx);
            }
        }

        if let Some(front) = self.completion_popups.front_mut() {
            let mut open = true;
            let mut dismissed = false;
            let mut do_open_file = false;
            let mut do_open_folder = false;
            let subtitle = completion_dialog_subtitle(&front.item);
            let filename = front.item.filename.clone();
            let dest_path = front.item.dest_path.clone();

            egui::Window::new("Download Complete")
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.label(egui::RichText::new(&filename).strong());
                    ui.add_space(4.0);
                    ui.label(subtitle);
                    ui.add_space(8.0);
                    ui.checkbox(&mut front.never_show, "Never show this again");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Open File").clicked() {
                            do_open_file = true;
                            dismissed = true;
                        }
                        if ui.button("Open Folder").clicked() {
                            do_open_folder = true;
                            dismissed = true;
                        }
                        if ui.button("Close").clicked() {
                            dismissed = true;
                        }
                    });
                });

            if !open {
                dismissed = true;
            }
            if dismissed {
                if let Some(popped) = self.completion_popups.pop_front() {
                    if popped.never_show {
                        self.disable_completion_dialog(ctx);
                    }
                }
                if do_open_file {
                    open_file(&dest_path);
                } else if do_open_folder {
                    open_folder(&dest_path);
                }
            }
        }

        if self.confirm_quit_active {
            let active_count = self.model.active_count();
            let mut confirm_quit = false;
            let mut cancel_quit = false;
            egui::Window::new("Active Downloads in Progress")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    let noun = if active_count == 1 {
                        "download is"
                    } else {
                        "downloads are"
                    };
                    ui.label(format!(
                        "{active_count} active {noun} currently running. Quit LinDM and pause active downloads?"
                    ));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Quit LinDM").clicked() {
                            confirm_quit = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel_quit = true;
                        }
                    });
                });
            if confirm_quit {
                self.begin_shutdown_all(ctx);
            } else if cancel_quit {
                self.confirm_quit_active = false;
            }
        }
    }
}

impl eframe::App for MainWindowApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_messages(ctx);
        self.prune_expired_pairing(ctx);

        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            match decide_close_action(
                self.settings.general.close_to_tray,
                self.model.active_count(),
            ) {
                CloseAction::ExitUiOnly => {}
                CloseAction::ConfirmActiveDownloads => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.confirm_quit_active = true;
                }
                CloseAction::ShutdownAll => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.begin_shutdown_all(ctx);
                }
            }
        }

        self.render_top_bar(ctx);
        self.render_pairing_banner(ctx);
        self.render_status_bar(ctx);
        if self.show_settings {
            self.render_settings_view(ctx);
        } else {
            self.render_downloads_view(ctx);
        }
        self.render_modals(ctx);
    }
}

struct StandaloneCompletionApp {
    rt: Arc<tokio::runtime::Runtime>,
    client: DaemonClient,
    item: DownloadItem,
    settings: Settings,
    never_show: bool,
    persisted_never_show: bool,
}

impl StandaloneCompletionApp {
    fn persist_never_show_if_checked(&mut self) {
        if self.never_show && !self.persisted_never_show {
            self.persisted_never_show = true;
            let _ = self.rt.block_on(persist_disable_completion_dialog(
                &self.client,
                self.settings.clone(),
            ));
        }
    }
}

impl eframe::App for StandaloneCompletionApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) {
            self.persist_never_show_if_checked();
        }

        let subtitle = completion_dialog_subtitle(&self.item);
        let mut close_now = false;
        let mut do_open_file = false;
        let mut do_open_folder = false;

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(6.0);
            ui.label(egui::RichText::new(&self.item.filename).strong());
            ui.add_space(4.0);
            ui.label(subtitle);
            ui.add_space(10.0);
            ui.checkbox(&mut self.never_show, "Never show this again");
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if ui.button("Open File").clicked() {
                    do_open_file = true;
                    close_now = true;
                }
                if ui.button("Open Folder").clicked() {
                    do_open_folder = true;
                    close_now = true;
                }
                if ui.button("Close").clicked() {
                    close_now = true;
                }
            });
        });

        if close_now {
            self.persist_never_show_if_checked();
            if do_open_file {
                open_file(&self.item.dest_path);
            } else if do_open_folder {
                open_folder(&self.item.dest_path);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

#[derive(Clone, Copy)]
enum RowAction {
    Pause,
    Resume,
    Cancel,
}

fn non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}
