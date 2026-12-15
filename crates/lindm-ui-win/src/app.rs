use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use eframe::egui;
use lindm_client::{
    apply_never_show_completion_dialog, clipboard_download_url, format_bytes, format_bytes_precise,
    format_eta_verbose, format_exact_bytes, format_progress_window_title, format_speed_precise,
    format_status_label, format_timestamp_utc, persist_disable_completion_dialog, segment_fraction,
    CreateDownloadRequest, DaemonClient, DaemonEndpoint, DaemonEvent, DownloadItem,
    DownloadTableModel, DownloadView, PairingQueue, UpdateCheckResponse,
};
use lindm_core::config::{MAX_CONCURRENT_DOWNLOADS, MIN_CONCURRENT_DOWNLOADS};
use lindm_core::{
    validate_download_url, PersistedStatus, ProxyMode, Settings, SpawnMode, MAX_CONNECTIONS,
    MIN_CONNECTIONS,
};
use tokio::sync::mpsc;

use crate::cli::{StartupAction, UiCliOptions};
use crate::icon::{generate_rgba_icon, ICON_SIZE};
use crate::instance::{
    bind_instance_with_commands, send_ui_command, InstanceCommand, InstanceGuard, UI_INSTANCE_FILE,
};
use crate::shell::{open_file, open_folder, open_http_url, spawn_tray_if_needed};
use crate::state::{
    completion_dialog_subtitle, count_label, decide_close_action, detect_newly_started_ids,
    format_batch_status, format_conns, format_eta_clean, format_pairing_label_clean,
    format_speed_clean, matches_search, should_delete_file_for, snapshot_completed_ids,
    AtomicFlagGuard, CloseAction, ColumnSpan, FilterTab, PropertiesDraft, RaiseAction, RaisePulse,
    SelectionState, SelectionSummary, SettingsDraft, SettingsTab, TableColumnLayout, TABLE_PAD_X,
};
use crate::theme::egui_theme::{
    apply_theme, banner_frame, chrome_frame, primary_button, resolve_system_dark, secondary_button,
    status_bar_frame, tab_button,
};
use crate::theme::{ResolvedTheme, ThemePalette, ThemePreference};

const PAIRING_APPROVE_DELAY: Duration = Duration::from_millis(500);
const PAIRING_BANNER_TTL: Duration = Duration::from_secs(120);
const RAISE_PULSE_INTERVAL: Duration = Duration::from_millis(16);

pub fn run(opts: UiCliOptions) -> anyhow::Result<()> {
    if let Some(completed_id) = opts.completed_id {
        return run_completed_dialog(opts.endpoint, completed_id);
    }
    if let Some(progress_id) = opts.progress_id {
        return run_progress_dialog(opts.endpoint, progress_id);
    }

    let instance_cmd = match opts.startup_action {
        Some(StartupAction::AddUrl) => InstanceCommand::OpenAddUrl,
        Some(StartupAction::Settings) => InstanceCommand::OpenSettings,
        None => InstanceCommand::Focus,
    };
    if send_ui_command(&opts.endpoint.config_dir, instance_cmd) {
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
    let startup_action = opts.startup_action;
    let icon = Arc::new(egui::IconData {
        rgba: generate_rgba_icon(),
        width: ICON_SIZE,
        height: ICON_SIZE,
    });
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([980.0, 600.0])
            .with_min_inner_size([768.0, 440.0])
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
                startup_action,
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
            .with_inner_size([480.0, 210.0])
            .with_resizable(false)
            .with_icon(icon),
        ..Default::default()
    };

    eframe::run_native(
        "Download Complete",
        native_options,
        Box::new(move |cc| {
            let (_resolved, palette) = apply_theme(&cc.egui_ctx, ThemePreference::System);
            Ok(Box::new(StandaloneCompletionApp {
                rt,
                client,
                item,
                settings,
                palette,
                never_show: false,
                persisted_never_show: false,
            }))
        }),
    )
    .map_err(|err| anyhow::anyhow!("eframe completion dialog error: {err}"))
}

fn run_progress_dialog(endpoint: DaemonEndpoint, download_id: String) -> anyhow::Result<()> {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .context("failed to initialize async runtime")?,
    );

    let loaded = rt.block_on(async {
        let Some(client) = DaemonClient::try_connect_existing(endpoint.clone()).await? else {
            return Ok(None);
        };
        let settings = client.get_settings().await.unwrap_or_default();
        if !settings.general.show_progress_window {
            return Ok(None);
        }
        let downloads = client.list_downloads().await?;
        let Some(item) = downloads.into_iter().find(|d| d.id == download_id) else {
            return Ok(None);
        };
        if item.status == PersistedStatus::Completed {
            return Ok(None);
        }
        anyhow::Ok(Some((client, item)))
    })?;

    let Some((client, item)) = loaded else {
        return Ok(());
    };

    let view = DownloadView::from_item(item);
    let initial_title = format_progress_window_title(&view);
    let icon = Arc::new(egui::IconData {
        rgba: generate_rgba_icon(),
        width: ICON_SIZE,
        height: ICON_SIZE,
    });
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(initial_title.clone())
            .with_inner_size([510.0, 320.0])
            .with_resizable(false)
            .with_visible(true)
            .with_window_level(egui::WindowLevel::AlwaysOnTop)
            .with_icon(icon),
        ..Default::default()
    };

    let app_title = initial_title.clone();
    eframe::run_native(
        &app_title,
        native_options,
        Box::new(move |cc| {
            let (_resolved, palette) = apply_theme(&cc.egui_ctx, ThemePreference::System);
            let (daemon_tx, mut daemon_rx) = mpsc::unbounded_channel();
            let (ev_tx, ev_rx) = mpsc::unbounded_channel();
            let loop_endpoint = endpoint.clone();
            let loop_client = client.clone();
            rt.spawn(async move {
                DaemonClient::run_events_loop_from_endpoint(
                    loop_endpoint,
                    Some(loop_client),
                    daemon_tx,
                )
                .await;
            });
            let repaint_ctx = cc.egui_ctx.clone();
            rt.spawn(async move {
                while let Some(ev) = daemon_rx.recv().await {
                    if ev_tx.send(ev).is_err() {
                        break;
                    }
                    while let Ok(next_ev) = daemon_rx.try_recv() {
                        if ev_tx.send(next_ev).is_err() {
                            return;
                        }
                    }
                    repaint_ctx.request_repaint();
                }
            });

            let mut model = DownloadTableModel::default();
            model.upsert_item(view.item);
            Ok(Box::new(StandaloneProgressApp {
                rt,
                client,
                download_id,
                ev_rx,
                model,
                palette,
                last_title: initial_title,
                raise_pulse: Some(RaisePulse::start()),
            }))
        }),
    )
    .map_err(|err| anyhow::anyhow!("eframe progress dialog error: {err}"))
}

#[derive(Clone, Copy)]
enum FolderPickTarget {
    DownloadDir,
    TempDir,
}

enum UiMessage {
    Daemon(DaemonEvent),
    Status(String),
    AddDownloadResult(Result<DownloadItem, String>),
    UrlUpdated(Result<DownloadItem, String>),
    SettingsRefreshed(Result<Settings, String>),
    SettingsSaved(Result<Settings, String>),
    HealthLoaded(Result<String, String>),
    UpdateChecked {
        manual: bool,
        result: Result<UpdateCheckResponse, String>,
    },
    DismissSaved(Result<Settings, String>),
    FolderPicked(FolderPickTarget, Option<PathBuf>),
    PairingResolved {
        approve: bool,
        result: Result<(), String>,
    },
    FocusWindow,
    OpenAddUrl,
    OpenSettings,
    ShutdownComplete,
}

struct CompletionPopup {
    item: DownloadItem,
    never_show: bool,
}

#[derive(Default)]
struct AddUrlModal {
    open: bool,
    focus_url: bool,
    url: String,
    filename: String,
    referer: String,
    checksum: String,
    error: Option<String>,
    submitting: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoveMode {
    RemoveFromList,
    DeleteFileKeepHistory,
    RemoveAndDeleteFile,
}

struct RemoveModal {
    ids: Vec<String>,
    first_filename: String,
    completed_snapshot: HashSet<String>,
    mode: RemoveMode,
}

struct MainWindowApp {
    endpoint: DaemonEndpoint,
    rt: Arc<tokio::runtime::Runtime>,
    _instance_guard: Option<InstanceGuard>,
    client: Option<DaemonClient>,
    tx: mpsc::UnboundedSender<UiMessage>,
    rx: mpsc::UnboundedReceiver<UiMessage>,
    model: DownloadTableModel,
    selection: SelectionState,
    settings: Settings,
    settings_draft: SettingsDraft,
    settings_tab: SettingsTab,
    settings_error: Option<String>,
    settings_loading: bool,
    settings_saving: bool,
    token_copy_feedback: Option<String>,
    picking_folder: bool,
    show_settings: bool,
    daemon_version: Option<String>,
    update_checking: bool,
    update_status_text: Option<String>,
    pending_update: Option<(String, String)>,
    startup_update_checked: bool,
    filter_tab: FilterTab,
    search_open: bool,
    focus_search: bool,
    search_query: String,
    add_modal: AddUrlModal,
    remove_modal: Option<RemoveModal>,
    properties_modal: Option<PropertiesDraft>,
    progress_window_ids: Vec<String>,
    progress_raise_pulses: HashMap<String, RaisePulse>,
    main_raise_pulse: Option<RaisePulse>,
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
    theme_pref: ThemePreference,
    resolved_theme: ResolvedTheme,
    palette: ThemePalette,
    last_system_dark: bool,
}

impl MainWindowApp {
    fn new(
        ctx: egui::Context,
        endpoint: DaemonEndpoint,
        rt: Arc<tokio::runtime::Runtime>,
        startup_action: Option<StartupAction>,
    ) -> Self {
        let last_system_dark = resolve_system_dark(&ctx);
        let theme_pref = ThemePreference::System;
        let (resolved_theme, palette) = apply_theme(&ctx, theme_pref);

        let (tx, rx) = mpsc::unbounded_channel();

        let focus_ctx = ctx.clone();
        let ipc_tx = tx.clone();
        let instance_guard =
            bind_instance_with_commands(&endpoint.config_dir, UI_INSTANCE_FILE, move |cmd| {
                focus_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                focus_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                focus_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                match cmd {
                    InstanceCommand::Focus => {
                        let _ = ipc_tx.send(UiMessage::FocusWindow);
                    }
                    InstanceCommand::OpenAddUrl => {
                        let _ = ipc_tx.send(UiMessage::OpenAddUrl);
                    }
                    InstanceCommand::OpenSettings => {
                        let _ = ipc_tx.send(UiMessage::OpenSettings);
                    }
                    InstanceCommand::Ping => {}
                }
                focus_ctx.request_repaint();
            })
            .ok();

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
        let mut add_modal = AddUrlModal::default();
        let mut show_settings = false;
        match startup_action {
            Some(StartupAction::AddUrl) => {
                add_modal.open = true;
                add_modal.focus_url = true;
            }
            Some(StartupAction::Settings) => {
                show_settings = true;
            }
            None => {}
        }

        Self {
            endpoint,
            rt,
            _instance_guard: instance_guard,
            client: None,
            tx,
            rx,
            model: DownloadTableModel::default(),
            selection: SelectionState::default(),
            settings,
            settings_draft,
            settings_tab: SettingsTab::General,
            settings_error: None,
            settings_loading: show_settings,
            settings_saving: false,
            token_copy_feedback: None,
            picking_folder: false,
            show_settings,
            daemon_version: None,
            update_checking: false,
            update_status_text: None,
            pending_update: None,
            startup_update_checked: false,
            filter_tab: FilterTab::All,
            search_open: false,
            focus_search: false,
            search_query: String::new(),
            add_modal,
            remove_modal: None,
            properties_modal: None,
            progress_window_ids: Vec::new(),
            progress_raise_pulses: HashMap::new(),
            main_raise_pulse: None,
            pairing_queue: PairingQueue::default(),
            pairing_in_flight: false,
            completion_popups: VecDeque::new(),
            confirm_quit_active: false,
            shutting_down: false,
            allow_close: false,
            tray_bootstrapped: false,
            refresh_in_flight: Arc::new(AtomicBool::new(false)),
            connected: false,
            status_text: "Connecting to LinDM...".to_string(),
            theme_pref,
            resolved_theme,
            palette,
            last_system_dark,
        }
    }

    fn sync_theme(&mut self, ctx: &egui::Context) {
        let system_dark = resolve_system_dark(ctx);
        if self.theme_pref == ThemePreference::System && system_dark != self.last_system_dark {
            self.last_system_dark = system_dark;
            let (resolved, palette) = apply_theme(ctx, self.theme_pref);
            self.resolved_theme = resolved;
            self.palette = palette;
        }
    }

    fn toggle_theme(&mut self, ctx: &egui::Context) {
        self.theme_pref = self.theme_pref.toggle(self.resolved_theme);
        let (resolved, palette) = apply_theme(ctx, self.theme_pref);
        self.resolved_theme = resolved;
        self.palette = palette;
    }

    fn open_add_url_modal(&mut self, prefill_url: Option<String>) {
        self.add_modal.open = true;
        self.add_modal.focus_url = true;
        self.add_modal.error = None;
        if let Some(url) = prefill_url {
            self.add_modal.url = url;
        }
    }

    fn open_settings_view(&mut self, ctx: &egui::Context) {
        self.open_settings_tab(ctx, SettingsTab::General);
    }

    fn open_settings_tab(&mut self, ctx: &egui::Context, tab: SettingsTab) {
        self.show_settings = true;
        self.settings_tab = tab;
        self.settings_draft = SettingsDraft::from_settings(&self.settings);
        self.settings_error = None;
        self.token_copy_feedback = None;
        self.refresh_settings(ctx);
        self.refresh_daemon_health(ctx);
    }

    fn refresh_daemon_health(&self, ctx: &egui::Context) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client
                .health()
                .await
                .map(|h| h.version)
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::HealthLoaded(res));
            repaint_ctx.request_repaint();
        });
    }

    fn check_updates_async(&mut self, ctx: &egui::Context, manual: bool) {
        let Some(client) = self.client.clone() else {
            if manual {
                self.update_status_text = Some("Not connected to LinDM yet.".to_string());
            }
            return;
        };
        if manual {
            self.update_checking = true;
            self.update_status_text = Some("Checking for updates...".to_string());
        }
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let result = client
                .check_updates(manual)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::UpdateChecked { manual, result });
            repaint_ctx.request_repaint();
        });
    }

    fn dismiss_update_banner(&mut self, ctx: &egui::Context) {
        let Some((version, _)) = self.pending_update.take() else {
            return;
        };
        self.settings.general.dismissed_update_version = Some(version.clone());
        let Some(client) = self.client.clone() else {
            return;
        };
        let fallback = self.settings.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let mut updated = client.get_settings().await.unwrap_or(fallback);
            updated.general.dismissed_update_version = Some(version);
            let res = client
                .update_settings(&updated)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::DismissSaved(res));
            repaint_ctx.request_repaint();
        });
    }

    fn refresh_settings(&mut self, ctx: &egui::Context) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.settings_loading = true;
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client.get_settings().await.map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::SettingsRefreshed(res));
            repaint_ctx.request_repaint();
        });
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
                            let id = item.id.clone();
                            let started_active = item.status != PersistedStatus::Completed;
                            let done = self.model.upsert_item(item);
                            if let Some(completed) = done {
                                self.enqueue_completion_popup(completed);
                            } else if started_active && self.settings.general.show_progress_window {
                                self.open_progress_window(&id);
                            }
                            self.add_modal = AddUrlModal::default();
                            self.status_text = "Download started".to_string();
                        }
                        Err(err) => {
                            self.add_modal.error = Some(err);
                        }
                    }
                }
                UiMessage::UrlUpdated(res) => match res {
                    Ok(item) => {
                        self.model.upsert_item(item);
                        self.properties_modal = None;
                        self.status_text = "Download URL updated".to_string();
                    }
                    Err(err) => {
                        if let Some(modal) = &mut self.properties_modal {
                            modal.saving = false;
                            modal.error = Some(err);
                        }
                    }
                },
                UiMessage::SettingsRefreshed(res) => {
                    self.settings_loading = false;
                    match res {
                        Ok(fresh) => {
                            self.settings_draft = SettingsDraft::from_settings(&fresh);
                            self.settings = fresh;
                            self.settings_error = None;
                        }
                        Err(err) => {
                            self.settings_error =
                                Some(format!("Could not refresh settings: {err}"));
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
                UiMessage::HealthLoaded(res) => {
                    self.daemon_version = res.ok();
                }
                UiMessage::UpdateChecked { manual, result } => {
                    if manual {
                        self.update_checking = false;
                    }
                    match result {
                        Ok(info) => {
                            if info.update_available {
                                if let Some(latest) = info.latest_version {
                                    if manual {
                                        self.update_status_text =
                                            Some(format!("LinDM v{latest} is available"));
                                    }
                                    if self.settings.general.dismissed_update_version.as_deref()
                                        != Some(latest.as_str())
                                    {
                                        self.pending_update = Some((latest, info.release_url));
                                    }
                                } else if manual {
                                    self.update_status_text = Some("Update available".to_string());
                                }
                            } else if manual {
                                self.update_status_text = Some("Up to date".to_string());
                            }
                        }
                        Err(err) => {
                            if manual {
                                self.update_status_text =
                                    Some(format!("Update check failed: {err}"));
                            }
                        }
                    }
                }
                UiMessage::DismissSaved(res) => {
                    if let Ok(saved) = res {
                        self.settings = saved;
                    }
                }
                UiMessage::FolderPicked(target, picked) => {
                    self.picking_folder = false;
                    if let Some(dir) = picked {
                        let text = dir.to_string_lossy().into_owned();
                        match target {
                            FolderPickTarget::DownloadDir => {
                                self.settings_draft.download_dir = text;
                            }
                            FolderPickTarget::TempDir => {
                                self.settings_draft.temp_dir = text;
                            }
                        }
                    }
                }
                UiMessage::PairingResolved { approve, result } => {
                    self.pairing_in_flight = false;
                    let _ = self
                        .pairing_queue
                        .finish_active_and_next(Instant::now(), PAIRING_BANNER_TTL);
                    match result {
                        Ok(()) => {
                            self.status_text = if approve {
                                "Browser extension connected".to_string()
                            } else {
                                "Connection request denied".to_string()
                            };
                        }
                        Err(err) => {
                            self.status_text = format!("Connection update failed: {err}");
                        }
                    }
                }
                UiMessage::FocusWindow => {
                    self.main_raise_pulse = Some(RaisePulse::start());
                }
                UiMessage::OpenAddUrl => {
                    self.main_raise_pulse = Some(RaisePulse::start());
                    self.show_settings = false;
                    self.open_add_url_modal(None);
                }
                UiMessage::OpenSettings => {
                    self.main_raise_pulse = Some(RaisePulse::start());
                    self.open_settings_view(ctx);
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
                self.status_text = "Connected".to_string();
            }
            DaemonEvent::ClientUpdated(client) => {
                self.client = Some(client);
                self.refresh_daemon_health(ctx);
                if self.show_settings {
                    self.refresh_settings(ctx);
                }
            }
            DaemonEvent::Disconnected(reason) => {
                self.connected = false;
                self.status_text = format!("Disconnected from LinDM ({reason}); retrying...");
            }
            DaemonEvent::DownloadsLoaded(items) => {
                let was_initialized = self.model.is_initialized();
                let prev_ids: HashSet<String> =
                    self.model.iter().map(|v| v.item.id.clone()).collect();
                let newly_started = detect_newly_started_ids(was_initialized, &prev_ids, &items);
                let completed = self.model.sync_downloads(items);
                let existing: HashSet<String> =
                    self.model.iter().map(|v| v.item.id.clone()).collect();
                self.selection.retain_existing(&existing);
                self.progress_window_ids.retain(|id| {
                    self.model
                        .get(id)
                        .is_some_and(|v| v.item.status != PersistedStatus::Completed)
                });
                self.progress_raise_pulses
                    .retain(|id, _| self.progress_window_ids.iter().any(|open| open == id));
                if self.settings.general.show_progress_window {
                    for id in newly_started {
                        self.open_progress_window(&id);
                    }
                }
                for item in completed {
                    self.enqueue_completion_popup(item);
                }
            }
            DaemonEvent::Progress(frame) => {
                let (needs_refresh, completed) = self.model.apply_progress(&frame);
                if frame.status == "cancelled" {
                    self.progress_window_ids
                        .retain(|id| id != &frame.download_id);
                    self.progress_raise_pulses.remove(&frame.download_id);
                    let existing: HashSet<String> =
                        self.model.iter().map(|v| v.item.id.clone()).collect();
                    self.selection.retain_existing(&existing);
                }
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
                let should_check =
                    !self.startup_update_checked && settings.general.check_updates_on_startup;
                if !self.show_settings {
                    self.settings_draft = SettingsDraft::from_settings(&settings);
                }
                self.settings = settings;
                if should_check {
                    self.startup_update_checked = true;
                    self.check_updates_async(ctx, false);
                }
            }
            DaemonEvent::PairingRequested(req) => {
                if self.pairing_queue.enqueue(req, Instant::now()).is_some() {
                    ctx.request_repaint_after(PAIRING_APPROVE_DELAY);
                }
                self.status_text = "Browser extension wants to connect".to_string();
            }
            DaemonEvent::Shutdown => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn visible_ids(&self) -> Vec<String> {
        let query_lower = self.search_query.trim().to_lowercase();
        self.model
            .iter()
            .filter(|v| self.filter_tab.matches(v.item.status) && matches_search(v, &query_lower))
            .map(|v| v.item.id.clone())
            .collect()
    }

    fn selected_views(&self) -> Vec<&DownloadView> {
        self.model
            .iter()
            .filter(|v| self.selection.is_selected(&v.item.id))
            .collect()
    }

    fn open_progress_window(&mut self, id: &str) {
        if !self
            .progress_window_ids
            .iter()
            .any(|existing| existing == id)
        {
            self.progress_window_ids.push(id.to_string());
        }
        self.progress_raise_pulses
            .insert(id.to_string(), RaisePulse::start());
    }

    fn step_main_raise_pulse(&mut self, ctx: &egui::Context) {
        let Some(pulse) = &mut self.main_raise_pulse else {
            return;
        };
        let action = pulse.step();
        apply_raise_action(ctx, action);
        if matches!(action, RaiseAction::RestoreNormal | RaiseAction::Done) {
            self.main_raise_pulse = None;
        }
    }

    fn open_properties_modal(&mut self, id: &str) {
        if let Some(view) = self.model.get(id) {
            self.properties_modal = Some(PropertiesDraft::from_item(&view.item));
        }
    }

    fn submit_url_update(&mut self, ctx: &egui::Context) {
        let Some(modal) = &mut self.properties_modal else {
            return;
        };
        if let Err(err) = modal.validate_url() {
            modal.error = Some(err);
            return;
        }
        let Some(client) = self.client.clone() else {
            modal.error = Some("Not connected to LinDM yet.".to_string());
            return;
        };
        let id = modal.download_id.clone();
        let new_url = modal.url.trim().to_string();
        modal.saving = true;
        modal.error = None;
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client
                .update_download_url(&id, &new_url)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::UrlUpdated(res));
            repaint_ctx.request_repaint();
        });
    }

    fn enqueue_completion_popup(&mut self, item: DownloadItem) {
        self.progress_window_ids.retain(|id| id != &item.id);
        self.progress_raise_pulses.remove(&item.id);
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

    fn run_batch_pause(&self, ctx: &egui::Context, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let mut ok = 0usize;
            let mut failed = 0usize;
            for id in ids {
                if client.pause_download(&id).await.is_ok() {
                    ok += 1;
                } else {
                    failed += 1;
                }
            }
            let _ = tx.send(UiMessage::Status(format_batch_status(
                "Paused", ok, failed, "",
            )));
            if let Ok(items) = client.list_downloads().await {
                let _ = tx.send(UiMessage::Daemon(DaemonEvent::DownloadsLoaded(items)));
            }
            repaint_ctx.request_repaint();
        });
    }

    fn run_batch_resume(&self, ctx: &egui::Context, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let mut ok = 0usize;
            let mut failed = 0usize;
            for id in ids {
                if client.resume_download(&id).await.is_ok() {
                    ok += 1;
                } else {
                    failed += 1;
                }
            }
            let _ = tx.send(UiMessage::Status(format_batch_status(
                "Resumed", ok, failed, "",
            )));
            if let Ok(items) = client.list_downloads().await {
                let _ = tx.send(UiMessage::Daemon(DaemonEvent::DownloadsLoaded(items)));
            }
            repaint_ctx.request_repaint();
        });
    }

    fn run_batch_remove(
        &self,
        ctx: &egui::Context,
        ids: Vec<String>,
        delete_files: bool,
        completed_snapshot: HashSet<String>,
    ) {
        if ids.is_empty() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let mut ok = 0usize;
            let mut failed = 0usize;
            for id in ids {
                let delete_disk = should_delete_file_for(&id, delete_files, &completed_snapshot);
                if client
                    .cancel_download_with_options(&id, delete_disk)
                    .await
                    .is_ok()
                {
                    ok += 1;
                } else {
                    failed += 1;
                }
            }
            let suffix = if delete_files {
                " (and deleted files)"
            } else {
                ""
            };
            let _ = tx.send(UiMessage::Status(format_batch_status(
                "Removed", ok, failed, suffix,
            )));
            if let Ok(items) = client.list_downloads().await {
                let _ = tx.send(UiMessage::Daemon(DaemonEvent::DownloadsLoaded(items)));
            }
            repaint_ctx.request_repaint();
        });
    }

    fn run_batch_delete_files_only(&self, ctx: &egui::Context, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let mut ok = 0usize;
            let mut failed = 0usize;
            for id in ids {
                if client.delete_download_file(&id).await.is_ok() {
                    ok += 1;
                } else {
                    failed += 1;
                }
            }
            let _ = tx.send(UiMessage::Status(format_batch_status(
                "Deleted file for",
                ok,
                failed,
                " (kept in history)",
            )));
            if let Ok(items) = client.list_downloads().await {
                let _ = tx.send(UiMessage::Daemon(DaemonEvent::DownloadsLoaded(items)));
            }
            repaint_ctx.request_repaint();
        });
    }

    fn run_redownload(&self, ctx: &egui::Context, id: &str) {
        let Some(item) = self.model.get(id).map(|v| v.item.clone()) else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let req = CreateDownloadRequest {
            url: item.url,
            filename: Some(item.filename),
            referer: item.referer,
            category: item.category,
            ..Default::default()
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            match client.create_download(&req).await {
                Ok(created) => {
                    let _ = tx.send(UiMessage::AddDownloadResult(Ok(created)));
                    let _ = tx.send(UiMessage::Status("Redownload started".to_string()));
                }
                Err(err) => {
                    let _ = tx.send(UiMessage::Status(format!("Redownload failed: {err}")));
                }
            }
            repaint_ctx.request_repaint();
        });
    }

    fn open_remove_modal_for_ids(&mut self, ids: Vec<String>, initial_mode: RemoveMode) {
        if ids.is_empty() {
            return;
        }
        let views: Vec<&DownloadView> = ids.iter().filter_map(|id| self.model.get(id)).collect();
        if views.is_empty() {
            return;
        }
        let first_filename = views
            .first()
            .map(|v| v.item.filename.clone())
            .unwrap_or_default();
        let completed_snapshot = snapshot_completed_ids(&views);
        let mode = if completed_snapshot.is_empty() {
            RemoveMode::RemoveFromList
        } else {
            initial_mode
        };
        self.remove_modal = Some(RemoveModal {
            ids,
            first_filename,
            completed_snapshot,
            mode,
        });
    }

    fn submit_add_url(&mut self, ctx: &egui::Context) {
        let raw_url = self.add_modal.url.trim().to_string();
        if let Err(err) = validate_download_url(&raw_url) {
            self.add_modal.error = Some(err.to_string());
            return;
        }
        let Some(client) = self.client.clone() else {
            self.add_modal.error = Some("Not connected to LinDM yet.".to_string());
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

    fn pick_folder(&mut self, ctx: &egui::Context, target: FolderPickTarget) {
        if self.picking_folder {
            return;
        }
        self.picking_folder = true;
        let (title, initial) = match target {
            FolderPickTarget::DownloadDir => (
                "Select Downloads Folder",
                self.settings_draft.download_dir.trim().to_string(),
            ),
            FolderPickTarget::TempDir => (
                "Select Temporary Folder",
                self.settings_draft.temp_dir.trim().to_string(),
            ),
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn_blocking(move || {
            let mut dialog = rfd::FileDialog::new().set_title(title);
            if !initial.is_empty() && Path::new(&initial).is_dir() {
                dialog = dialog.set_directory(&initial);
            }
            let picked = dialog.pick_folder();
            let _ = tx.send(UiMessage::FolderPicked(target, picked));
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
            self.settings_error = Some("Not connected to LinDM yet.".to_string());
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
            let result = if approve {
                client.approve_pairing(&request_id).await
            } else {
                client.deny_pairing(&request_id).await
            }
            .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::PairingResolved { approve, result });
            repaint_ctx.request_repaint();
        });
    }

    fn begin_shutdown_all(&mut self, ctx: &egui::Context) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        self.confirm_quit_active = false;
        self.status_text = "Shutting down LinDM...".to_string();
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
                if self
                    .pairing_queue
                    .expire_active_and_next(&id, now, PAIRING_BANNER_TTL)
                    .is_some()
                {
                    self.status_text = "Connection request expired".to_string();
                }
            } else if elapsed < PAIRING_APPROVE_DELAY {
                ctx.request_repaint_after(PAIRING_APPROVE_DELAY.saturating_sub(elapsed));
            }
        }
    }

    fn has_active_modal(&self) -> bool {
        self.add_modal.open
            || self.remove_modal.is_some()
            || self.properties_modal.is_some()
            || self.confirm_quit_active
            || !self.completion_popups.is_empty()
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let wants_kb = ctx.wants_keyboard_input();

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            if self.properties_modal.is_some() {
                self.properties_modal = None;
                return;
            }
            if self.remove_modal.is_some() {
                self.remove_modal = None;
                return;
            }
            if self.confirm_quit_active {
                self.confirm_quit_active = false;
                return;
            }
            if self.add_modal.open {
                self.add_modal.open = false;
                return;
            }
            if let Some(popped) = self.completion_popups.pop_front() {
                if popped.never_show {
                    self.disable_completion_dialog(ctx);
                }
                return;
            }
            if self.search_open {
                self.search_query.clear();
                self.search_open = false;
                return;
            }
            if self.show_settings {
                self.settings_draft = SettingsDraft::from_settings(&self.settings);
                self.settings_error = None;
                self.show_settings = false;
                return;
            }
        }

        if self.has_active_modal() {
            return;
        }

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma)) {
            if self.show_settings {
                self.settings_draft = SettingsDraft::from_settings(&self.settings);
                self.settings_error = None;
                self.show_settings = false;
            } else {
                self.open_settings_view(ctx);
            }
            return;
        }

        if self.show_settings || wants_kb {
            return;
        }

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::N)) {
            self.open_add_url_modal(None);
            return;
        }

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            self.search_open = true;
            self.focus_search = true;
            return;
        }

        let pasted_url = ctx.input(|i| {
            i.events.iter().find_map(|ev| match ev {
                egui::Event::Paste(text) => clipboard_download_url(text),
                _ => None,
            })
        });
        if let Some(url) = pasted_url {
            self.open_add_url_modal(Some(url));
            return;
        }

        if ctx.input_mut(|i| {
            i.consume_key(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                egui::Key::A,
            )
        }) {
            self.selection.clear();
            return;
        }

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::A)) {
            let visible = self.visible_ids();
            self.selection.select_all(&visible);
            return;
        }

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space)) {
            let views = self.selected_views();
            let summary = SelectionSummary::from_views(&views);
            if summary.pausable > 0 {
                let ids: Vec<String> = views
                    .iter()
                    .filter(|v| {
                        matches!(
                            v.item.status,
                            PersistedStatus::Downloading | PersistedStatus::Queued
                        )
                    })
                    .map(|v| v.item.id.clone())
                    .collect();
                self.run_batch_pause(ctx, ids);
            } else if summary.resumable > 0 {
                let ids: Vec<String> = views
                    .iter()
                    .filter(|v| {
                        matches!(
                            v.item.status,
                            PersistedStatus::Paused | PersistedStatus::Failed
                        )
                    })
                    .map(|v| v.item.id.clone())
                    .collect();
                self.run_batch_resume(ctx, ids);
            }
            return;
        }

        let shift_delete =
            ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::Delete));
        let plain_delete = !shift_delete
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Delete));
        if shift_delete || plain_delete {
            let visible = self.visible_ids();
            let ids = self.selection.ids_in_order(&visible);
            if !ids.is_empty() {
                let mode = if shift_delete {
                    RemoveMode::RemoveAndDeleteFile
                } else {
                    RemoveMode::RemoveFromList
                };
                self.open_remove_modal_for_ids(ids, mode);
            }
        }
    }

    fn render_top_bar(&mut self, ctx: &egui::Context) {
        let mut open_add = false;
        let mut toggle_settings = false;
        let mut toggle_theme = false;
        let mut batch_pause_ids: Option<Vec<String>> = None;
        let mut batch_resume_ids: Option<Vec<String>> = None;
        let mut batch_delete_ids: Option<Vec<String>> = None;

        let selected_views = self.selected_views();
        let summary = SelectionSummary::from_views(&selected_views);
        let pause_ids: Vec<String> = selected_views
            .iter()
            .filter(|v| {
                matches!(
                    v.item.status,
                    PersistedStatus::Downloading | PersistedStatus::Queued
                )
            })
            .map(|v| v.item.id.clone())
            .collect();
        let resume_ids: Vec<String> = selected_views
            .iter()
            .filter(|v| {
                matches!(
                    v.item.status,
                    PersistedStatus::Paused | PersistedStatus::Failed
                )
            })
            .map(|v| v.item.id.clone())
            .collect();
        let visible_selected_ids = self.selection.ids_in_order(&self.visible_ids());
        let palette = self.palette;

        egui::TopBottomPanel::top("toolbar")
            .frame(chrome_frame(&palette))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add(primary_button("+ Add URL", &palette))
                        .on_hover_text("Add download URL (Ctrl+N)")
                        .clicked()
                    {
                        open_add = true;
                    }

                    ui.separator();

                    for (tab, label) in [
                        (FilterTab::All, "All"),
                        (FilterTab::Active, "Active"),
                        (FilterTab::Paused, "Paused"),
                        (FilterTab::Completed, "Completed"),
                    ] {
                        let active = !self.show_settings && self.filter_tab == tab;
                        if ui.add(tab_button(label, active, &palette)).clicked() {
                            self.show_settings = false;
                            self.filter_tab = tab;
                        }
                    }

                    if !self.show_settings && summary.total > 0 {
                        ui.separator();
                        let pause_lbl = count_label("Pause", summary.pausable, summary.total);
                        if ui
                            .add_enabled(summary.pausable > 0, secondary_button(&pause_lbl))
                            .on_hover_text("Pause selected downloads (Space)")
                            .clicked()
                        {
                            batch_pause_ids = Some(pause_ids.clone());
                        }

                        let resume_lbl = count_label("Resume", summary.resumable, summary.total);
                        if ui
                            .add_enabled(summary.resumable > 0, secondary_button(&resume_lbl))
                            .on_hover_text("Resume selected downloads (Space)")
                            .clicked()
                        {
                            batch_resume_ids = Some(resume_ids.clone());
                        }

                        let delete_lbl = count_label("Delete", summary.total, summary.total);
                        if ui
                            .add(secondary_button(&delete_lbl))
                            .on_hover_text("Remove selected downloads (Delete / Shift+Delete)")
                            .clicked()
                        {
                            batch_delete_ids = Some(visible_selected_ids.clone());
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let about_selected =
                            self.show_settings && self.settings_tab == SettingsTab::About;
                        if ui
                            .add(tab_button("About", about_selected, &palette))
                            .on_hover_text("About LinDM and updates")
                            .clicked()
                        {
                            self.open_settings_tab(ctx, SettingsTab::About);
                        }

                        let settings_label = if self.show_settings {
                            "Downloads"
                        } else {
                            "Settings"
                        };
                        if ui
                            .add(secondary_button(settings_label))
                            .on_hover_text("Toggle Settings (Ctrl+,)")
                            .clicked()
                        {
                            toggle_settings = true;
                        }

                        let next_theme_hint = match self.resolved_theme {
                            ResolvedTheme::Dark => "Switch to Light theme",
                            ResolvedTheme::Light => "Switch to Dark theme",
                        };
                        if ui
                            .add(secondary_button(self.theme_pref.label(self.resolved_theme)))
                            .on_hover_text(next_theme_hint)
                            .clicked()
                        {
                            toggle_theme = true;
                        }

                        if !self.show_settings {
                            let search_btn = tab_button("Search", self.search_open, &palette);
                            if ui
                                .add(search_btn)
                                .on_hover_text("Filter downloads (Ctrl+F)")
                                .clicked()
                            {
                                self.search_open = !self.search_open;
                                if self.search_open {
                                    self.focus_search = true;
                                } else {
                                    self.search_query.clear();
                                }
                            }
                        }
                    });
                });
            });

        if open_add {
            self.show_settings = false;
            self.open_add_url_modal(None);
        }
        if toggle_theme {
            self.toggle_theme(ctx);
        }
        if toggle_settings {
            if self.show_settings {
                self.settings_draft = SettingsDraft::from_settings(&self.settings);
                self.settings_error = None;
                self.show_settings = false;
            } else {
                self.open_settings_view(ctx);
            }
        }
        if let Some(ids) = batch_pause_ids {
            self.run_batch_pause(ctx, ids);
        }
        if let Some(ids) = batch_resume_ids {
            self.run_batch_resume(ctx, ids);
        }
        if let Some(ids) = batch_delete_ids {
            self.open_remove_modal_for_ids(ids, RemoveMode::RemoveFromList);
        }
    }

    fn render_search_bar(&mut self, ctx: &egui::Context) {
        if !self.search_open || self.show_settings {
            return;
        }
        let palette = self.palette;
        egui::TopBottomPanel::top("search_bar")
            .frame(chrome_frame(&palette))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Filter:").color(palette.text_muted.to_color32()));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .desired_width((ui.available_width() - 150.0).max(200.0))
                            .hint_text("Search by filename or URL (Esc to close)"),
                    );
                    if self.focus_search {
                        resp.request_focus();
                        self.focus_search = false;
                    }
                    if !self.search_query.is_empty() && ui.add(secondary_button("Clear")).clicked()
                    {
                        self.search_query.clear();
                    }
                    if ui.add(secondary_button("Close")).clicked() {
                        self.search_query.clear();
                        self.search_open = false;
                    }
                });
            });
    }

    fn render_pairing_banner(&mut self, ctx: &egui::Context) {
        let Some(req) = self.pairing_queue.active().cloned() else {
            return;
        };
        let approve_ready = self.pairing_queue.active_received_at().is_some_and(|at| {
            Instant::now().saturating_duration_since(at) >= PAIRING_APPROVE_DELAY
        });
        let palette = self.palette;
        let mut decision = None;
        egui::TopBottomPanel::top("pairing_banner")
            .frame(banner_frame(&palette))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format_pairing_label_clean(&req));
                    ui.label(
                        egui::RichText::new(&req.code)
                            .monospace()
                            .strong()
                            .size(15.0)
                            .color(palette.accent_link.to_color32()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                approve_ready && !self.pairing_in_flight,
                                primary_button("Approve", &palette),
                            )
                            .clicked()
                        {
                            decision = Some(true);
                        }
                        if ui
                            .add_enabled(!self.pairing_in_flight, secondary_button("Deny"))
                            .clicked()
                        {
                            decision = Some(false);
                        }
                    });
                });
            });
        if let Some(approve) = decision {
            self.respond_to_pairing(ctx, approve);
        }
    }

    fn render_update_banner(&mut self, ctx: &egui::Context) {
        let Some((version, release_url)) = self.pending_update.clone() else {
            return;
        };
        let palette = self.palette;
        let mut open_release = false;
        let mut dismiss = false;
        egui::TopBottomPanel::top("update_banner")
            .frame(banner_frame(&palette))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format!("LinDM v{version} is available."));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(secondary_button("Dismiss")).clicked() {
                            dismiss = true;
                        }
                        if ui
                            .add(primary_button("Download Update", &palette))
                            .clicked()
                        {
                            open_release = true;
                        }
                    });
                });
            });
        if open_release {
            open_http_url(&release_url);
        }
        if dismiss {
            self.dismiss_update_banner(ctx);
        }
    }

    fn render_status_bar(&self, ctx: &egui::Context) {
        let palette = self.palette;
        let total = self.model.len();
        let active = self.model.active_count();
        let selected = self.selection.len();

        egui::TopBottomPanel::bottom("status_bar")
            .frame(status_bar_frame(&palette))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(&self.status_text);
                    if selected > 0 && !self.show_settings {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!("{selected} selected"))
                                .color(palette.text_muted.to_color32()),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let conn_color = if self.connected {
                            palette.success.to_color32()
                        } else {
                            palette.text_muted.to_color32()
                        };
                        let conn_text = if self.connected {
                            format!("Connected | 127.0.0.1:{}", self.endpoint.port)
                        } else {
                            format!("Disconnected | 127.0.0.1:{}", self.endpoint.port)
                        };
                        ui.label(egui::RichText::new(conn_text).monospace().color(conn_color));
                        ui.separator();
                        let summary_text = format!("{active} active / {total} total");
                        ui.label(
                            egui::RichText::new(summary_text)
                                .monospace()
                                .color(palette.text_muted.to_color32()),
                        );
                    });
                });
            });
    }

    fn render_downloads_view(&mut self, ctx: &egui::Context) {
        let palette = self.palette;
        let visible_ids = self.visible_ids();
        let total_downloads = self.model.len();
        let mut click_event: Option<(String, bool, bool)> = None;
        let mut double_click_id: Option<String> = None;
        let mut context_pause: Option<Vec<String>> = None;
        let mut context_resume: Option<Vec<String>> = None;
        let mut context_delete: Option<(Vec<String>, RemoveMode)> = None;
        let mut context_redownload: Option<String> = None;
        let mut context_properties: Option<String> = None;
        let mut open_add_clicked = false;
        let mut reset_filter_clicked = false;
        let mut copied_url: Option<String> = None;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(palette.canvas.to_color32())
                    .inner_margin(egui::Margin::ZERO),
            )
            .show(ctx, |ui| {
                if visible_ids.is_empty() {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(40.0);
                            if total_downloads == 0 {
                                ui.label(
                                    egui::RichText::new("No downloads yet")
                                        .size(18.0)
                                        .strong(),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new(
                                        "Click + Add URL or press Ctrl+N to start a download, or press Ctrl+V with a URL copied.",
                                    )
                                    .color(palette.text_muted.to_color32()),
                                );
                                ui.add_space(14.0);
                                if ui.add(primary_button("+ Add URL", &palette)).clicked() {
                                    open_add_clicked = true;
                                }
                            } else {
                                ui.label(
                                    egui::RichText::new("No matching downloads")
                                        .size(18.0)
                                        .strong(),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new(
                                        "No downloads match the current status tab or search query.",
                                    )
                                    .color(palette.text_muted.to_color32()),
                                );
                                ui.add_space(14.0);
                                if ui.add(secondary_button("Show All Downloads")).clicked() {
                                    reset_filter_clicked = true;
                                }
                            }
                        });
                    });
                    return;
                }

                ui.spacing_mut().item_spacing.y = 0.0;
                let scroll_reserve = if ui.style().spacing.scroll.floating {
                    0.0
                } else {
                    ui.style().spacing.scroll.bar_width + ui.style().spacing.scroll.bar_outer_margin
                };
                let table_w = ui.available_width();
                let (header_rect, _) =
                    ui.allocate_exact_size(egui::vec2(table_w, 30.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(header_rect, 0.0, palette.chrome.to_color32());
                ui.painter().line_segment(
                    [
                        egui::pos2(header_rect.left(), header_rect.bottom()),
                        egui::pos2(header_rect.right(), header_rect.bottom()),
                    ],
                    egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
                );

                let header_inner = egui::Rect::from_min_max(
                    egui::pos2(header_rect.left() + TABLE_PAD_X, header_rect.top()),
                    egui::pos2(
                        (header_rect.right() - TABLE_PAD_X - scroll_reserve)
                            .max(header_rect.left() + TABLE_PAD_X),
                        header_rect.bottom(),
                    ),
                );
                let header_cols = TableColumnLayout::compute(header_inner.width());
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.filename),
                    "Filename",
                    egui::Align::Min,
                    &palette,
                );
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.size),
                    "Size",
                    egui::Align::Max,
                    &palette,
                );
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.progress),
                    "Progress",
                    egui::Align::Min,
                    &palette,
                );
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.speed),
                    "Speed",
                    egui::Align::Max,
                    &palette,
                );
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.eta),
                    "ETA",
                    egui::Align::Max,
                    &palette,
                );
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.conns),
                    "Conns",
                    egui::Align::Max,
                    &palette,
                );

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (idx, id) in visible_ids.iter().enumerate() {
                            let Some(view) = self.model.get(id) else {
                                continue;
                            };
                            let is_selected = self.selection.is_selected(id);
                            let has_error = view.item.status == PersistedStatus::Failed
                                && view.item.last_error.is_some();
                            let row_h = if has_error { 48.0 } else { 36.0 };

                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), row_h),
                                egui::Sense::click(),
                            );

                            let row_bg = if is_selected {
                                palette.row_selected.to_color32()
                            } else if row_resp.hovered() {
                                palette.row_hover.to_color32()
                            } else if idx % 2 == 1 {
                                palette.row_alt.to_color32()
                            } else {
                                palette.canvas.to_color32()
                            };

                            ui.painter().rect_filled(row_rect, 0.0, row_bg);
                            ui.painter().line_segment(
                                [
                                    egui::pos2(row_rect.left(), row_rect.bottom()),
                                    egui::pos2(row_rect.right(), row_rect.bottom()),
                                ],
                                egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
                            );

                            let inner_rect = egui::Rect::from_min_max(
                                egui::pos2(row_rect.left() + TABLE_PAD_X, row_rect.top() + 5.0),
                                egui::pos2(
                                    (row_rect.right() - TABLE_PAD_X)
                                        .max(row_rect.left() + TABLE_PAD_X),
                                    row_rect.bottom() - 5.0,
                                ),
                            );
                            let cols = TableColumnLayout::compute(inner_rect.width());

                            let name_rect = column_rect(inner_rect, cols.filename);
                            let name_layout = if has_error {
                                egui::Layout::top_down(egui::Align::Min)
                            } else {
                                egui::Layout::left_to_right(egui::Align::Center)
                            };
                            let mut name_ui = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(name_rect)
                                    .layout(name_layout),
                            );
                            name_ui.set_clip_rect(name_rect.intersect(ui.clip_rect()));
                            name_ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&view.item.filename).strong(),
                                )
                                .truncate()
                                .selectable(false),
                            );
                            if has_error {
                                if let Some(err) = &view.item.last_error {
                                    name_ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(err)
                                                .small()
                                                .color(palette.error.to_color32()),
                                        )
                                        .truncate()
                                        .selectable(false),
                                    );
                                }
                            }

                            let size_text = match view.item.total_bytes {
                                Some(total) => format!(
                                    "{} / {}",
                                    format_bytes(view.item.downloaded_bytes),
                                    format_bytes(total)
                                ),
                                None => format_bytes(view.item.downloaded_bytes),
                            };
                            mono_cell(
                                ui,
                                column_rect(inner_rect, cols.size),
                                &size_text,
                                egui::Align::Max,
                                palette.text.to_color32(),
                            );

                            render_progress_cell(
                                ui,
                                column_rect(inner_rect, cols.progress),
                                view,
                                &palette,
                            );

                            let speed_text = format_speed_clean(view.speed_bps);
                            let speed_color = if view.speed_bps > 0 {
                                palette.text.to_color32()
                            } else {
                                palette.text_muted.to_color32()
                            };
                            mono_cell(
                                ui,
                                column_rect(inner_rect, cols.speed),
                                &speed_text,
                                egui::Align::Max,
                                speed_color,
                            );

                            let eta_text = format_eta_clean(view.eta_seconds);
                            let eta_color = if view.eta_seconds.is_some() {
                                palette.text.to_color32()
                            } else {
                                palette.text_muted.to_color32()
                            };
                            mono_cell(
                                ui,
                                column_rect(inner_rect, cols.eta),
                                &eta_text,
                                egui::Align::Max,
                                eta_color,
                            );

                            let conns_text = format_conns(view);
                            mono_cell(
                                ui,
                                column_rect(inner_rect, cols.conns),
                                &conns_text,
                                egui::Align::Max,
                                palette.text_muted.to_color32(),
                            );

                            if row_resp.double_clicked() {
                                double_click_id = Some(id.clone());
                            } else if row_resp.clicked() {
                                let (ctrl, shift) =
                                    ctx.input(|i| (i.modifiers.command, i.modifiers.shift));
                                click_event = Some((id.clone(), ctrl, shift));
                            }

                            let hover_path = view.item.dest_path.to_string_lossy().into_owned();
                            let status = view.item.status;
                            let file_missing = view.item.file_missing;
                            let url = view.item.url.clone();
                            let dest_path = view.item.dest_path.clone();
                            let row_id = id.clone();

                            row_resp
                                .on_hover_text(hover_path)
                                .context_menu(|ui| {
                                    if matches!(
                                        status,
                                        PersistedStatus::Downloading | PersistedStatus::Queued
                                    ) && ui.button("Pause").clicked()
                                    {
                                        context_pause = Some(vec![row_id.clone()]);
                                        ui.close_menu();
                                    }
                                    if matches!(
                                        status,
                                        PersistedStatus::Paused | PersistedStatus::Failed
                                    ) && ui.button("Resume").clicked()
                                    {
                                        context_resume = Some(vec![row_id.clone()]);
                                        ui.close_menu();
                                    }
                                    if status == PersistedStatus::Completed
                                        && ui
                                            .add_enabled(!file_missing, egui::Button::new("Open File"))
                                            .clicked()
                                    {
                                        open_file(&dest_path);
                                        ui.close_menu();
                                    }
                                    if ui.button("Open Folder").clicked() {
                                        open_folder(&dest_path);
                                        ui.close_menu();
                                    }
                                    if ui.button("Copy URL").clicked() {
                                        copied_url = Some(url.clone());
                                        ui.close_menu();
                                    }
                                    if status == PersistedStatus::Completed
                                        && ui.button("Redownload").clicked()
                                    {
                                        context_redownload = Some(row_id.clone());
                                        ui.close_menu();
                                    }
                                    if ui.button("Properties").clicked() {
                                        context_properties = Some(row_id.clone());
                                        ui.close_menu();
                                    }
                                    ui.separator();
                                    if ui.button("Remove from list").clicked() {
                                        context_delete =
                                            Some((vec![row_id.clone()], RemoveMode::RemoveFromList));
                                        ui.close_menu();
                                    }
                                    if status == PersistedStatus::Completed && !file_missing {
                                        if ui.button("Delete file (keep in history)").clicked() {
                                            context_delete = Some((
                                                vec![row_id.clone()],
                                                RemoveMode::DeleteFileKeepHistory,
                                            ));
                                            ui.close_menu();
                                        }
                                        if ui.button("Remove from list & delete file").clicked() {
                                            context_delete = Some((
                                                vec![row_id.clone()],
                                                RemoveMode::RemoveAndDeleteFile,
                                            ));
                                            ui.close_menu();
                                        }
                                    }
                                });
                        }
                    });
            });

        if let Some((id, ctrl, shift)) = click_event {
            self.selection.click_row(&id, &visible_ids, ctrl, shift);
        }
        if let Some(id) = double_click_id.or(context_properties) {
            self.selection.select_single(&id);
            self.open_properties_modal(&id);
        }
        if let Some(ids) = context_pause {
            self.run_batch_pause(ctx, ids);
        }
        if let Some(ids) = context_resume {
            self.run_batch_resume(ctx, ids);
        }
        if let Some(id) = context_redownload {
            self.run_redownload(ctx, &id);
        }
        if let Some((ids, mode)) = context_delete {
            if let Some(first) = ids.first() {
                if !self.selection.is_selected(first) {
                    self.selection.select_single(first);
                }
            }
            let target_ids = self.selection.ids_in_order(&visible_ids);
            self.open_remove_modal_for_ids(
                if target_ids.is_empty() {
                    ids
                } else {
                    target_ids
                },
                mode,
            );
        }
        if let Some(url) = copied_url {
            ctx.copy_text(url);
            self.status_text = "URL copied to clipboard".to_string();
        }
        if open_add_clicked {
            self.open_add_url_modal(None);
        }
        if reset_filter_clicked {
            self.filter_tab = FilterTab::All;
            self.search_query.clear();
            self.search_open = false;
        }
    }

    fn render_settings_view(&mut self, ctx: &egui::Context) {
        let mut trigger_save = false;
        let mut trigger_cancel = false;
        let mut trigger_check_updates = false;
        let mut pick_target: Option<FolderPickTarget> = None;
        let mut copy_token = false;
        let palette = self.palette;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(palette.canvas.to_color32())
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Settings").size(18.0).strong());
                    if self.settings_loading {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("Refreshing...")
                                .color(palette.text_muted.to_color32()),
                        );
                    }
                });
                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    for (tab, label) in [
                        (SettingsTab::General, "General"),
                        (SettingsTab::Proxy, "Proxy / Socks"),
                        (SettingsTab::Passwords, "Passwords"),
                        (SettingsTab::About, "About"),
                    ] {
                        if ui
                            .add(tab_button(label, self.settings_tab == tab, &palette))
                            .clicked()
                        {
                            self.settings_tab = tab;
                        }
                    }
                });
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(10.0);

                let footer_h = 56.0;
                let scroll_h = (ui.available_height() - footer_h).max(160.0);
                egui::ScrollArea::vertical()
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.settings_tab {
                        SettingsTab::General => {
                            self.render_settings_general_tab(ui, &mut pick_target, &mut copy_token);
                        }
                        SettingsTab::Proxy => {
                            self.render_settings_proxy_tab(ui);
                        }
                        SettingsTab::Passwords => {
                            self.render_settings_passwords_tab(ui, &palette);
                        }
                        SettingsTab::About => {
                            self.render_settings_about_tab(
                                ui,
                                &palette,
                                &mut trigger_check_updates,
                            );
                        }
                    });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!self.settings_saving, primary_button("Save", &palette))
                        .clicked()
                    {
                        trigger_save = true;
                    }
                    if ui.add(secondary_button("Cancel")).clicked() {
                        trigger_cancel = true;
                    }
                    if let Some(err) = &self.settings_error {
                        ui.add_space(8.0);
                        ui.colored_label(palette.error.to_color32(), err);
                    }
                });
            });

        if trigger_check_updates {
            self.check_updates_async(ctx, true);
        }

        if let Some(target) = pick_target {
            self.pick_folder(ctx, target);
        }
        if copy_token {
            match self.endpoint.read_extension_token() {
                Ok(token) => {
                    ctx.copy_text(token);
                    self.token_copy_feedback = Some("Copied to clipboard".to_string());
                }
                Err(_) => {
                    self.token_copy_feedback = Some("Extension token unavailable".to_string());
                }
            }
        }
        if trigger_save {
            self.save_settings(ctx);
        }
        if trigger_cancel {
            self.settings_draft = SettingsDraft::from_settings(&self.settings);
            self.settings_error = None;
            self.show_settings = false;
        }
    }

    fn render_settings_general_tab(
        &mut self,
        ui: &mut egui::Ui,
        pick_target: &mut Option<FolderPickTarget>,
        copy_token: &mut bool,
    ) {
        let palette = self.palette;
        egui::Grid::new("settings_general_grid")
            .num_columns(2)
            .spacing([14.0, 10.0])
            .show(ui, |ui| {
                ui.label("Download folder:");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_draft.download_dir)
                            .desired_width(380.0),
                    );
                    if ui
                        .add_enabled(!self.picking_folder, secondary_button("..."))
                        .on_hover_text("Browse for Download folder")
                        .clicked()
                    {
                        *pick_target = Some(FolderPickTarget::DownloadDir);
                    }
                });
                ui.end_row();

                ui.label("Temporary folder:");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_draft.temp_dir)
                            .desired_width(380.0),
                    );
                    if ui
                        .add_enabled(!self.picking_folder, secondary_button("..."))
                        .on_hover_text("Browse for Temporary folder")
                        .clicked()
                    {
                        *pick_target = Some(FolderPickTarget::TempDir);
                    }
                });
                ui.end_row();

                ui.label("Max connections:");
                ui.add(
                    egui::DragValue::new(&mut self.settings_draft.max_connections)
                        .range(MIN_CONNECTIONS..=MAX_CONNECTIONS),
                );
                ui.end_row();

                ui.label("Max concurrent downloads:");
                ui.add(
                    egui::DragValue::new(&mut self.settings_draft.max_concurrent_downloads)
                        .range(MIN_CONCURRENT_DOWNLOADS..=MAX_CONCURRENT_DOWNLOADS),
                );
                ui.end_row();

                ui.label("Start connections:");
                let spawn_label = match self.settings_draft.spawn_mode {
                    SpawnMode::AllAtOnce => "All at once",
                    SpawnMode::OneByOne => "One by one",
                };
                egui::ComboBox::from_id_salt("spawn_mode_combo")
                    .selected_text(spawn_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.settings_draft.spawn_mode,
                            SpawnMode::AllAtOnce,
                            "All at once",
                        );
                        ui.selectable_value(
                            &mut self.settings_draft.spawn_mode,
                            SpawnMode::OneByOne,
                            "One by one",
                        );
                    });
                ui.end_row();

                ui.label("Speed limit (KB/s, 0 = unlimited):");
                ui.add(
                    egui::DragValue::new(&mut self.settings_draft.bandwidth_limit_kbps)
                        .range(0..=1_000_000),
                );
                ui.end_row();

                ui.label("Default User-Agent:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings_draft.default_ua)
                        .desired_width(380.0),
                );
                ui.end_row();

                ui.label("Browser extension:");
                ui.horizontal(|ui| {
                    if ui
                        .add(secondary_button("Copy Extension Token"))
                        .on_hover_text(
                            "Copy connection token to paste into browser extension Settings",
                        )
                        .clicked()
                    {
                        *copy_token = true;
                    }
                    if let Some(feedback) = &self.token_copy_feedback {
                        ui.label(
                            egui::RichText::new(feedback).color(palette.text_muted.to_color32()),
                        );
                    }
                });
                ui.end_row();
            });

        ui.add_space(12.0);
        ui.checkbox(
            &mut self.settings_draft.create_category_folders,
            "Sort downloads into category subfolders",
        );
        ui.checkbox(
            &mut self.settings_draft.preserve_server_mtime,
            "Keep original file date from server",
        );
        ui.checkbox(
            &mut self.settings_draft.force_default_ua,
            "Always use default User-Agent",
        );
        ui.checkbox(
            &mut self.settings_draft.autostart,
            "Start at Windows sign-in",
        );
        ui.checkbox(
            &mut self.settings_draft.close_to_tray,
            "Keep running in background when closed",
        );
        ui.checkbox(
            &mut self.settings_draft.show_progress_window,
            "Show compact progress window when download starts",
        );
        ui.checkbox(
            &mut self.settings_draft.show_completion_dialog,
            "Show completion dialog when finished",
        );
    }

    fn render_settings_proxy_tab(&mut self, ui: &mut egui::Ui) {
        let proxy_enabled = self.settings_draft.proxy_mode != ProxyMode::None;
        let auth_enabled = proxy_enabled && self.settings_draft.proxy_use_auth;

        egui::Grid::new("settings_proxy_grid")
            .num_columns(2)
            .spacing([14.0, 10.0])
            .show(ui, |ui| {
                ui.label("Proxy type:");
                let mode_label = match self.settings_draft.proxy_mode {
                    ProxyMode::None => "None",
                    ProxyMode::Http => "HTTP",
                    ProxyMode::Socks5 => "SOCKS5",
                };
                egui::ComboBox::from_id_salt("proxy_mode_combo")
                    .selected_text(mode_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.settings_draft.proxy_mode,
                            ProxyMode::None,
                            "None",
                        );
                        ui.selectable_value(
                            &mut self.settings_draft.proxy_mode,
                            ProxyMode::Http,
                            "HTTP",
                        );
                        ui.selectable_value(
                            &mut self.settings_draft.proxy_mode,
                            ProxyMode::Socks5,
                            "SOCKS5",
                        );
                    });
                ui.end_row();

                ui.label("Host:");
                ui.add_enabled(
                    proxy_enabled,
                    egui::TextEdit::singleline(&mut self.settings_draft.proxy_host)
                        .desired_width(280.0)
                        .hint_text("127.0.0.1"),
                );
                ui.end_row();

                ui.label("Port:");
                ui.add_enabled(
                    proxy_enabled,
                    egui::DragValue::new(&mut self.settings_draft.proxy_port).range(0..=65535),
                );
                ui.end_row();

                ui.label("");
                ui.add_enabled(
                    proxy_enabled,
                    egui::Checkbox::new(
                        &mut self.settings_draft.proxy_use_auth,
                        "Proxy requires authentication",
                    ),
                );
                ui.end_row();

                ui.label("Username:");
                ui.add_enabled(
                    auth_enabled,
                    egui::TextEdit::singleline(&mut self.settings_draft.proxy_username)
                        .desired_width(280.0),
                );
                ui.end_row();

                ui.label("Password:");
                ui.add_enabled(
                    auth_enabled,
                    egui::TextEdit::singleline(&mut self.settings_draft.proxy_password)
                        .password(true)
                        .desired_width(280.0),
                );
                ui.end_row();
            });
    }

    fn render_settings_passwords_tab(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        ui.label(
            egui::RichText::new("Saved site logins (matched automatically by domain):")
                .color(palette.text_muted.to_color32()),
        );
        ui.add_space(8.0);

        let mut remove_domain: Option<String> = None;
        if self.settings_draft.passwords.entries.is_empty() {
            egui::Frame::NONE
                .fill(palette.surface.to_color32())
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    palette.border_subtle.to_color32(),
                ))
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new("No saved domain credentials.")
                            .color(palette.text_muted.to_color32()),
                    );
                });
        } else {
            egui::Frame::NONE
                .fill(palette.surface.to_color32())
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    palette.border_subtle.to_color32(),
                ))
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    for entry in &self.settings_draft.passwords.entries {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(&entry.domain).strong());
                            ui.label(
                                egui::RichText::new(&entry.username)
                                    .color(palette.text_muted.to_color32()),
                            );
                            ui.label(
                                egui::RichText::new("******")
                                    .monospace()
                                    .color(palette.text_muted.to_color32()),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.add(secondary_button("Remove")).clicked() {
                                        remove_domain = Some(entry.domain.clone());
                                    }
                                },
                            );
                        });
                    }
                });
        }

        if let Some(domain) = remove_domain {
            self.settings_draft.remove_credential(&domain);
        }

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.settings_draft.new_cred_domain)
                    .desired_width(220.0)
                    .hint_text("Domain (e.g. files.example.com)"),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.settings_draft.new_cred_username)
                    .desired_width(140.0)
                    .hint_text("Username"),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.settings_draft.new_cred_password)
                    .password(true)
                    .desired_width(140.0)
                    .hint_text("Password"),
            );
            let can_add = !self.settings_draft.new_cred_domain.trim().is_empty();
            if ui
                .add_enabled(can_add, primary_button("Add", palette))
                .clicked()
            {
                self.settings_draft.add_credential();
            }
        });
    }

    fn render_settings_about_tab(
        &mut self,
        ui: &mut egui::Ui,
        palette: &ThemePalette,
        trigger_check_updates: &mut bool,
    ) {
        ui.label(egui::RichText::new("LinDM").size(17.0).strong());
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new("Open-source desktop download manager for Linux and Windows")
                .color(palette.text_muted.to_color32()),
        );
        ui.add_space(12.0);

        let daemon_ver = match &self.daemon_version {
            Some(v) => format!("v{v}"),
            None if self.connected => "Checking...".to_string(),
            None => "Unavailable".to_string(),
        };

        egui::Grid::new("about_info_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new("App version:").color(palette.text_muted.to_color32()),
                );
                ui.label(
                    egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION"))).monospace(),
                );
                ui.end_row();

                ui.label(
                    egui::RichText::new("Daemon version:").color(palette.text_muted.to_color32()),
                );
                ui.label(egui::RichText::new(daemon_ver).monospace());
                ui.end_row();

                ui.label(egui::RichText::new("Platform:").color(palette.text_muted.to_color32()));
                ui.label("Windows (egui)");
                ui.end_row();

                ui.label(egui::RichText::new("License:").color(palette.text_muted.to_color32()));
                ui.label("MIT License");
                ui.end_row();
            });

        ui.add_space(14.0);
        ui.label(egui::RichText::new("Updates").strong());
        ui.add_space(4.0);
        ui.checkbox(
            &mut self.settings_draft.check_updates_on_startup,
            "Check for updates on startup",
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let can_check = !self.update_checking && self.client.is_some();
            if ui
                .add_enabled(can_check, secondary_button("Check Now"))
                .clicked()
            {
                *trigger_check_updates = true;
            }
            if let Some(status) = &self.update_status_text {
                ui.add_space(6.0);
                ui.label(egui::RichText::new(status).color(palette.text_muted.to_color32()));
            }
        });

        ui.add_space(14.0);
        ui.label(egui::RichText::new("Links").strong());
        ui.add_space(4.0);
        for (label, url) in [
            ("GitHub Repository", "https://github.com/jrproq/LinDM"),
            ("Releases", "https://github.com/jrproq/LinDM/releases"),
            ("Report an Issue", "https://github.com/jrproq/LinDM/issues"),
            (
                "Privacy Policy",
                "https://jrproq.github.io/LinDM/privacy.html",
            ),
        ] {
            if ui.link(label).clicked() {
                open_http_url(url);
            }
        }
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        let palette = self.palette;

        if self.add_modal.open {
            let mut open = self.add_modal.open;
            let mut submit = false;
            let mut cancel = false;
            egui::Window::new("Add Download URL")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .open(&mut open)
                .show(ctx, |ui| {
                    egui::Grid::new("add_url_grid")
                        .num_columns(2)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("URL:");
                            let url_resp = ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.url)
                                    .desired_width(380.0)
                                    .hint_text("https://example.com/file.iso"),
                            );
                            if self.add_modal.focus_url {
                                url_resp.request_focus();
                                self.add_modal.focus_url = false;
                            }
                            if url_resp.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter))
                            {
                                submit = true;
                            }
                            ui.end_row();

                            ui.label("Save as:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.filename)
                                    .desired_width(380.0)
                                    .hint_text("Optional filename override"),
                            );
                            ui.end_row();

                            ui.label("Referer:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.referer)
                                    .desired_width(380.0)
                                    .hint_text("Optional HTTP Referer"),
                            );
                            ui.end_row();

                            ui.label("Checksum:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.checksum)
                                    .desired_width(380.0)
                                    .hint_text("Optional sha256:... or sha512:..."),
                            );
                            ui.end_row();
                        });

                    if let Some(err) = &self.add_modal.error {
                        ui.add_space(6.0);
                        ui.colored_label(palette.error.to_color32(), err);
                    }

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !self.add_modal.submitting,
                                primary_button("Download", &palette),
                            )
                            .clicked()
                        {
                            submit = true;
                        }
                        if ui.add(secondary_button("Cancel")).clicked() {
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

        if let Some(modal) = &mut self.remove_modal {
            let mut confirm = false;
            let mut cancel = false;
            let count = modal.ids.len();
            let title = if modal.mode == RemoveMode::DeleteFileKeepHistory {
                "Delete File"
            } else if count == 1 {
                "Remove Download"
            } else {
                "Remove Downloads"
            };
            let message = if count == 1 {
                format!("Manage \"{}\"?", modal.first_filename)
            } else {
                format!("Manage {count} selected downloads?")
            };
            let has_completed = !modal.completed_snapshot.is_empty();

            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.label(message);
                    if has_completed {
                        ui.add_space(8.0);
                        ui.radio_value(
                            &mut modal.mode,
                            RemoveMode::RemoveFromList,
                            "Remove from list (keep file on disk)",
                        );
                        ui.radio_value(
                            &mut modal.mode,
                            RemoveMode::DeleteFileKeepHistory,
                            "Delete file (keep in history)",
                        );
                        ui.radio_value(
                            &mut modal.mode,
                            RemoveMode::RemoveAndDeleteFile,
                            "Remove from list & delete file",
                        );
                        if modal.mode == RemoveMode::DeleteFileKeepHistory {
                            ui.add_space(4.0);
                            ui.colored_label(
                                palette.error.to_color32(),
                                "Permanent: file(s) will be deleted from disk. History entries remain marked File missing.",
                            );
                        } else if modal.mode == RemoveMode::RemoveAndDeleteFile {
                            ui.add_space(4.0);
                            ui.colored_label(
                                palette.error.to_color32(),
                                "Permanent: history entries will be removed and file(s) will be deleted from disk.",
                            );
                        }
                    }
                    ui.add_space(10.0);
                    let confirm_label = match modal.mode {
                        RemoveMode::RemoveFromList => "Remove from list",
                        RemoveMode::DeleteFileKeepHistory => "Delete file",
                        RemoveMode::RemoveAndDeleteFile => "Remove & delete file",
                    };
                    ui.horizontal(|ui| {
                        if ui.add(primary_button(confirm_label, &palette)).clicked() {
                            confirm = true;
                        }
                        if ui.add(secondary_button("Cancel")).clicked() {
                            cancel = true;
                        }
                    });
                });

            if confirm {
                if let Some(taken) = self.remove_modal.take() {
                    match taken.mode {
                        RemoveMode::RemoveFromList => {
                            self.run_batch_remove(ctx, taken.ids, false, taken.completed_snapshot);
                        }
                        RemoveMode::DeleteFileKeepHistory => {
                            let file_ids: Vec<String> = taken
                                .ids
                                .into_iter()
                                .filter(|id| taken.completed_snapshot.contains(id))
                                .collect();
                            self.run_batch_delete_files_only(ctx, file_ids);
                        }
                        RemoveMode::RemoveAndDeleteFile => {
                            self.run_batch_remove(ctx, taken.ids, true, taken.completed_snapshot);
                        }
                    }
                }
            } else if cancel {
                self.remove_modal = None;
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
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.label(egui::RichText::new(&filename).strong());
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(subtitle).color(palette.text_muted.to_color32()));
                    ui.add_space(8.0);
                    ui.checkbox(&mut front.never_show, "Never show this again");
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.add(primary_button("Open File", &palette)).clicked() {
                            do_open_file = true;
                            dismissed = true;
                        }
                        if ui.add(secondary_button("Open Folder")).clicked() {
                            do_open_folder = true;
                            dismissed = true;
                        }
                        if ui.add(secondary_button("Close")).clicked() {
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

        if let Some(modal) = &mut self.properties_modal {
            let item_opt = self.model.get(&modal.download_id).map(|v| v.item.clone());
            if let Some(item) = item_opt {
                let mut open = true;
                let mut close_clicked = false;
                let mut save_clicked = false;
                let mut copy_url_text: Option<String> = None;
                let url_editable = matches!(
                    item.status,
                    PersistedStatus::Paused | PersistedStatus::Failed
                );
                let dirty = modal.is_url_dirty();
                let validation_err = if url_editable && dirty {
                    modal.validate_url().err()
                } else {
                    None
                };

                egui::Window::new("Download Properties")
                    .collapsible(false)
                    .resizable(false)
                    .default_width(520.0)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .open(&mut open)
                    .show(ctx, |ui| {
                        ui.label(egui::RichText::new(&item.filename).strong().size(15.0));
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);

                        egui::Grid::new("download_properties_grid")
                            .num_columns(2)
                            .spacing([12.0, 8.0])
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new("File Size:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                let size_text = match item.total_bytes {
                                    Some(total) => format_exact_bytes(total),
                                    None if item.downloaded_bytes > 0 => format!(
                                        "Unknown ({} downloaded)",
                                        format_exact_bytes(item.downloaded_bytes)
                                    ),
                                    None => "Unknown".to_string(),
                                };
                                ui.label(egui::RichText::new(size_text).monospace());
                                ui.end_row();

                                ui.label(
                                    egui::RichText::new("Status:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.vertical(|ui| {
                                    let status_text = match item.status {
                                        PersistedStatus::Completed if item.file_missing => {
                                            "File missing"
                                        }
                                        PersistedStatus::Completed => "Completed",
                                        PersistedStatus::Downloading => "Downloading",
                                        PersistedStatus::Queued => "Queued",
                                        PersistedStatus::Paused => "Paused",
                                        PersistedStatus::Failed => "Failed",
                                    };
                                    if item.status == PersistedStatus::Completed
                                        && item.file_missing
                                    {
                                        ui.colored_label(
                                            palette.warning_border.to_color32(),
                                            status_text,
                                        );
                                    } else {
                                        ui.label(status_text);
                                    }
                                    if item.status == PersistedStatus::Failed {
                                        if let Some(err) = &item.last_error {
                                            ui.colored_label(palette.error.to_color32(), err);
                                        }
                                    }
                                });
                                ui.end_row();

                                ui.label(
                                    egui::RichText::new("Saved To:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.horizontal(|ui| {
                                    let saved_str = item.dest_path.to_string_lossy().into_owned();
                                    let mut saved_ro = saved_str.as_str();
                                    ui.add(
                                        egui::TextEdit::singleline(&mut saved_ro)
                                            .desired_width(250.0)
                                            .interactive(true),
                                    );
                                    if ui.add(secondary_button("Open Folder")).clicked() {
                                        open_folder(&item.dest_path);
                                    }
                                    if item.status == PersistedStatus::Completed
                                        && ui
                                            .add_enabled(
                                                !item.file_missing,
                                                secondary_button("Open File"),
                                            )
                                            .clicked()
                                    {
                                        open_file(&item.dest_path);
                                    }
                                });
                                ui.end_row();

                                if let Some(temp_path) = &item.temp_path {
                                    ui.label(
                                        egui::RichText::new("Temp Path:")
                                            .color(palette.text_muted.to_color32()),
                                    );
                                    let temp_str = temp_path.to_string_lossy().into_owned();
                                    let mut temp_ro = temp_str.as_str();
                                    ui.add(
                                        egui::TextEdit::singleline(&mut temp_ro)
                                            .desired_width(360.0)
                                            .interactive(true),
                                    );
                                    ui.end_row();
                                }

                                ui.label(
                                    egui::RichText::new("URL:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.horizontal(|ui| {
                                    if url_editable {
                                        ui.add(
                                            egui::TextEdit::singleline(&mut modal.url)
                                                .desired_width(360.0),
                                        );
                                    } else {
                                        let mut ro_url = item.url.as_str();
                                        ui.add(
                                            egui::TextEdit::singleline(&mut ro_url)
                                                .desired_width(290.0)
                                                .interactive(true),
                                        );
                                        if ui.add(secondary_button("Copy")).clicked() {
                                            copy_url_text = Some(item.url.clone());
                                        }
                                    }
                                });
                                ui.end_row();

                                if let Some(err) = validation_err.as_ref().or(modal.error.as_ref())
                                {
                                    ui.label("");
                                    ui.colored_label(palette.error.to_color32(), err);
                                    ui.end_row();
                                }

                                ui.label(
                                    egui::RichText::new("Page URL:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                let referer_val = item
                                    .referer
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                ui.horizontal(|ui| {
                                    let mut ref_ro = referer_val.unwrap_or("-");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut ref_ro)
                                            .desired_width(270.0)
                                            .interactive(true),
                                    );
                                    if let Some(ref_url) = referer_val {
                                        if validate_download_url(ref_url).is_ok()
                                            && ui.add(secondary_button("Show Page")).clicked()
                                        {
                                            open_http_url(ref_url);
                                        }
                                    }
                                });
                                ui.end_row();

                                ui.label(
                                    egui::RichText::new("Added On:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.label(
                                    egui::RichText::new(format_timestamp_utc(item.created_at))
                                        .monospace(),
                                );
                                ui.end_row();

                                ui.label(
                                    egui::RichText::new("Last Try / Updated:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.label(
                                    egui::RichText::new(format_timestamp_utc(item.updated_at))
                                        .monospace(),
                                );
                                ui.end_row();
                            });

                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if url_editable {
                                let can_save = dirty && validation_err.is_none() && !modal.saving;
                                if ui
                                    .add_enabled(can_save, primary_button("Save", &palette))
                                    .clicked()
                                {
                                    save_clicked = true;
                                }
                            }
                            if ui.add(secondary_button("OK")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });

                if let Some(url) = copy_url_text {
                    ctx.copy_text(url);
                    self.status_text = "URL copied to clipboard".to_string();
                }
                if save_clicked {
                    self.submit_url_update(ctx);
                } else if !open || close_clicked {
                    self.properties_modal = None;
                }
            } else {
                self.properties_modal = None;
            }
        }

        if self.confirm_quit_active {
            let active_count = self.model.active_count();
            let mut confirm_quit = false;
            let mut cancel_quit = false;
            egui::Window::new("Active Downloads in Progress")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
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
                        if ui.add(primary_button("Quit LinDM", &palette)).clicked() {
                            confirm_quit = true;
                        }
                        if ui.add(secondary_button("Cancel")).clicked() {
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
        self.sync_theme(ctx);
        self.drain_messages(ctx);
        self.step_main_raise_pulse(ctx);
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

        self.handle_shortcuts(ctx);
        self.render_top_bar(ctx);
        self.render_search_bar(ctx);
        self.render_pairing_banner(ctx);
        self.render_update_banner(ctx);
        self.render_status_bar(ctx);
        if self.show_settings {
            self.render_settings_view(ctx);
        } else {
            self.render_downloads_view(ctx);
        }
        self.render_modals(ctx);
        self.render_progress_viewports(ctx);
    }
}

impl MainWindowApp {
    fn render_progress_viewports(&mut self, ctx: &egui::Context) {
        if self.progress_window_ids.is_empty() {
            return;
        }
        let ids = self.progress_window_ids.clone();
        let palette = self.palette;
        let mut to_close: Vec<String> = Vec::new();
        let mut to_pause: Vec<String> = Vec::new();
        let mut to_resume: Vec<String> = Vec::new();
        let mut to_cancel: Vec<String> = Vec::new();
        let mut copied_url: Option<String> = None;

        for id in ids {
            let Some(view) = self.model.get(&id).cloned() else {
                to_close.push(id);
                continue;
            };
            if view.item.status == PersistedStatus::Completed {
                to_close.push(id);
                continue;
            }
            let raise_action = self
                .progress_raise_pulses
                .get_mut(&id)
                .map(RaisePulse::step);
            let window_level = if raise_action == Some(RaiseAction::RaiseTopmost) {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            };
            let title = format_progress_window_title(&view);
            let vp_id = egui::ViewportId::from_hash_of(("lindm_progress_vp", &id));
            let builder = egui::ViewportBuilder::default()
                .with_title(title)
                .with_inner_size([510.0, 320.0])
                .with_resizable(false)
                .with_visible(true)
                .with_window_level(window_level);

            ctx.show_viewport_immediate(vp_id, builder, |vp_ctx, _class| {
                if let Some(action) = raise_action {
                    apply_raise_action(vp_ctx, action);
                    if action == RaiseAction::RaiseTopmost {
                        ctx.request_repaint_after(RAISE_PULSE_INTERVAL);
                    }
                }
                let actions = render_progress_contents(vp_ctx, &view, &palette, &id);
                if actions.close {
                    to_close.push(id.clone());
                }
                if actions.pause {
                    to_pause.push(id.clone());
                }
                if actions.resume {
                    to_resume.push(id.clone());
                }
                if actions.cancel {
                    to_cancel.push(id.clone());
                    to_close.push(id.clone());
                }
                if let Some(url) = actions.copied_url {
                    copied_url = Some(url);
                }
            });

            if matches!(
                raise_action,
                Some(RaiseAction::RestoreNormal | RaiseAction::Done)
            ) {
                self.progress_raise_pulses.remove(&id);
            }
        }

        if let Some(url) = copied_url {
            ctx.copy_text(url);
            self.status_text = "URL copied to clipboard".to_string();
        }
        if !to_close.is_empty() {
            self.progress_window_ids.retain(|id| !to_close.contains(id));
            for id in &to_close {
                self.progress_raise_pulses.remove(id);
            }
        }
        if !to_pause.is_empty() {
            self.run_batch_pause(ctx, to_pause);
        }
        if !to_resume.is_empty() {
            self.run_batch_resume(ctx, to_resume);
        }
        if !to_cancel.is_empty() {
            self.run_batch_remove(ctx, to_cancel, false, HashSet::new());
        }
    }
}

#[derive(Default)]
struct ProgressActions {
    close: bool,
    pause: bool,
    resume: bool,
    cancel: bool,
    copied_url: Option<String>,
}

fn apply_raise_action(ctx: &egui::Context, action: RaiseAction) {
    match action {
        RaiseAction::RaiseTopmost => {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::AlwaysOnTop,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint_after(RAISE_PULSE_INTERVAL);
        }
        RaiseAction::RestoreNormal => {
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::Normal,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        RaiseAction::Done => {}
    }
}

fn render_progress_contents(
    vp_ctx: &egui::Context,
    view: &DownloadView,
    palette: &ThemePalette,
    id: &str,
) -> ProgressActions {
    let mut actions = ProgressActions::default();
    if vp_ctx.input(|i| i.viewport().close_requested())
        || vp_ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        actions.close = true;
        return actions;
    }

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(palette.surface.to_color32())
                .inner_margin(egui::Margin::same(14)),
        )
        .show(vp_ctx, |ui| {
            egui::Grid::new(("progress_kv_grid", id))
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new("Download URL:").color(palette.text_muted.to_color32()),
                    );
                    ui.horizontal(|ui| {
                        ui.add_sized([280.0, 20.0], egui::Label::new(&view.item.url).truncate())
                            .on_hover_text(&view.item.url);
                        if ui.add(secondary_button("Copy")).clicked() {
                            actions.copied_url = Some(view.item.url.clone());
                        }
                    });
                    ui.end_row();

                    ui.label(egui::RichText::new("Status:").color(palette.text_muted.to_color32()));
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
                    ui.label(status_text);
                    ui.end_row();

                    ui.label(
                        egui::RichText::new("File Size:").color(palette.text_muted.to_color32()),
                    );
                    let size_text = match view.item.total_bytes {
                        Some(total) => format_bytes_precise(total),
                        None => "Unknown".to_string(),
                    };
                    ui.label(egui::RichText::new(size_text).monospace());
                    ui.end_row();

                    ui.label(
                        egui::RichText::new("Downloaded:").color(palette.text_muted.to_color32()),
                    );
                    let dl_text = match view.progress_fraction() {
                        Some(frac) => format!(
                            "{} ({:.2}%)",
                            format_bytes_precise(view.item.downloaded_bytes),
                            (frac * 100.0).clamp(0.0, 100.0)
                        ),
                        None => format_bytes_precise(view.item.downloaded_bytes),
                    };
                    ui.label(egui::RichText::new(dl_text).monospace());
                    ui.end_row();

                    ui.label(egui::RichText::new("Speed:").color(palette.text_muted.to_color32()));
                    let speed_text = if view.item.status == PersistedStatus::Downloading {
                        format_speed_precise(view.speed_bps)
                    } else {
                        "-".to_string()
                    };
                    ui.label(egui::RichText::new(speed_text).monospace());
                    ui.end_row();

                    ui.label(
                        egui::RichText::new("Remaining Time:")
                            .color(palette.text_muted.to_color32()),
                    );
                    let eta_text = if view.item.status == PersistedStatus::Downloading {
                        format_eta_verbose(view.eta_seconds)
                    } else {
                        "-".to_string()
                    };
                    ui.label(egui::RichText::new(eta_text).monospace());
                    ui.end_row();

                    ui.label(
                        egui::RichText::new("Resumable:").color(palette.text_muted.to_color32()),
                    );
                    ui.label(if view.item.resumable { "Yes" } else { "No" });
                    ui.end_row();
                });

            ui.add_space(10.0);
            let bar_w = ui.available_width();
            let (bar_rect, _) =
                ui.allocate_exact_size(egui::vec2(bar_w, 10.0), egui::Sense::hover());
            ui.painter().rect_filled(
                bar_rect,
                egui::CornerRadius::same(4),
                palette.progress_track.to_color32(),
            );
            if let Some(frac) = view.progress_fraction() {
                let fill_w = (bar_rect.width() * frac as f32).clamp(0.0, bar_rect.width());
                if fill_w > 0.0 {
                    let fill_rect = egui::Rect::from_min_size(
                        bar_rect.min,
                        egui::vec2(fill_w, bar_rect.height()),
                    );
                    ui.painter().rect_filled(
                        fill_rect,
                        egui::CornerRadius::same(4),
                        palette.accent.to_color32(),
                    );
                }
            } else {
                let t = (vp_ctx.input(|i| i.time) * 0.6).fract() as f32;
                let seg_w = bar_rect.width() * 0.25;
                let x = bar_rect.left() + (bar_rect.width() - seg_w) * t;
                let pulse_rect = egui::Rect::from_min_size(
                    egui::pos2(x, bar_rect.top()),
                    egui::vec2(seg_w, bar_rect.height()),
                );
                ui.painter().rect_filled(
                    pulse_rect,
                    egui::CornerRadius::same(4),
                    palette.accent.to_color32(),
                );
                vp_ctx.request_repaint();
            }

            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(format!("Segments: {}", view.item.segments.len()))
                    .small()
                    .color(palette.text_muted.to_color32()),
            );
            let (strip_rect, _) =
                ui.allocate_exact_size(egui::vec2(bar_w, 14.0), egui::Sense::hover());
            ui.painter().rect_filled(
                strip_rect,
                egui::CornerRadius::same(3),
                palette.progress_track.to_color32(),
            );
            let segs = &view.item.segments;
            if !segs.is_empty() {
                let total_span = view
                    .item
                    .total_bytes
                    .filter(|&t| t > 0)
                    .or_else(|| segs.iter().map(|s| s.end_byte).max().filter(|&m| m > 0));
                let seg_count = segs.len() as f32;
                for (i, seg) in segs.iter().enumerate() {
                    let (x0, span_w) = match total_span {
                        Some(total) if seg.end_byte > seg.start_byte => {
                            let sx = strip_rect.left()
                                + (seg.start_byte as f32 / total as f32) * strip_rect.width();
                            let sw = ((seg.end_byte - seg.start_byte) as f32 / total as f32)
                                * strip_rect.width();
                            (sx, sw)
                        }
                        _ => (
                            strip_rect.left() + (i as f32 / seg_count) * strip_rect.width(),
                            strip_rect.width() / seg_count,
                        ),
                    };
                    let fill_w = (span_w * segment_fraction(seg) as f32).max(0.0);
                    let fill_color = if seg.completed {
                        palette.success.to_color32()
                    } else {
                        palette.accent.to_color32()
                    };
                    if fill_w > 0.0 {
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(
                                egui::pos2(x0, strip_rect.top()),
                                egui::vec2(fill_w, strip_rect.height()),
                            ),
                            egui::CornerRadius::same(0),
                            fill_color,
                        );
                    }
                    if i > 0 {
                        ui.painter().line_segment(
                            [
                                egui::pos2(x0, strip_rect.top()),
                                egui::pos2(x0, strip_rect.bottom()),
                            ],
                            egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
                        );
                    }
                }
            }
            ui.painter().rect_stroke(
                strip_rect,
                egui::CornerRadius::same(3),
                egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
                egui::StrokeKind::Inside,
            );

            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let is_active = matches!(
                    view.item.status,
                    PersistedStatus::Downloading | PersistedStatus::Queued
                );
                let toggle_label = if is_active { "Pause" } else { "Resume" };
                if ui.add(secondary_button(toggle_label)).clicked() {
                    if is_active {
                        actions.pause = true;
                    } else {
                        actions.resume = true;
                    }
                }
                if ui.add(secondary_button("Cancel")).clicked() {
                    actions.cancel = true;
                }
            });
        });

    actions
}

struct StandaloneProgressApp {
    rt: Arc<tokio::runtime::Runtime>,
    client: DaemonClient,
    download_id: String,
    ev_rx: mpsc::UnboundedReceiver<DaemonEvent>,
    model: DownloadTableModel,
    palette: ThemePalette,
    last_title: String,
    raise_pulse: Option<RaisePulse>,
}

impl eframe::App for StandaloneProgressApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(pulse) = &mut self.raise_pulse {
            let action = pulse.step();
            apply_raise_action(ctx, action);
            if matches!(action, RaiseAction::RestoreNormal | RaiseAction::Done) {
                self.raise_pulse = None;
            }
        }

        let mut should_close = false;
        while let Ok(ev) = self.ev_rx.try_recv() {
            match ev {
                DaemonEvent::ClientUpdated(client) => self.client = client,
                DaemonEvent::DownloadsLoaded(items) => {
                    self.model.sync_downloads(items);
                    if !self
                        .model
                        .get(&self.download_id)
                        .is_some_and(|v| v.item.status != PersistedStatus::Completed)
                    {
                        should_close = true;
                    }
                }
                DaemonEvent::Progress(frame) if frame.download_id == self.download_id => {
                    let (_, completed) = self.model.apply_progress(&frame);
                    if frame.status == "cancelled" || completed.is_some() {
                        should_close = true;
                    }
                }
                DaemonEvent::Shutdown => should_close = true,
                _ => {}
            }
        }

        if should_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        let Some(view) = self.model.get(&self.download_id).cloned() else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        };

        let title = format_progress_window_title(&view);
        if title != self.last_title {
            self.last_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }

        let actions = render_progress_contents(ctx, &view, &self.palette, &self.download_id);
        if let Some(url) = actions.copied_url {
            ctx.copy_text(url);
        }
        if actions.pause {
            let client = self.client.clone();
            let id = self.download_id.clone();
            self.rt.spawn(async move {
                let _ = client.pause_download(&id).await;
            });
        }
        if actions.resume {
            let client = self.client.clone();
            let id = self.download_id.clone();
            self.rt.spawn(async move {
                let _ = client.resume_download(&id).await;
            });
        }
        if actions.cancel {
            let client = self.client.clone();
            let id = self.download_id.clone();
            self.rt.spawn(async move {
                let _ = client.cancel_download_with_options(&id, false).await;
            });
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if actions.close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

struct StandaloneCompletionApp {
    rt: Arc<tokio::runtime::Runtime>,
    client: DaemonClient,
    item: DownloadItem,
    settings: Settings,
    palette: ThemePalette,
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
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.persist_never_show_if_checked();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        let subtitle = completion_dialog_subtitle(&self.item);
        let palette = self.palette;
        let mut close_now = false;
        let mut do_open_file = false;
        let mut do_open_folder = false;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(palette.surface.to_color32())
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.label(egui::RichText::new(&self.item.filename).strong().size(15.0));
                ui.add_space(4.0);
                ui.label(egui::RichText::new(subtitle).color(palette.text_muted.to_color32()));
                ui.add_space(12.0);
                ui.checkbox(&mut self.never_show, "Never show this again");
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui.add(primary_button("Open File", &palette)).clicked() {
                        do_open_file = true;
                        close_now = true;
                    }
                    if ui.add(secondary_button("Open Folder")).clicked() {
                        do_open_folder = true;
                        close_now = true;
                    }
                    if ui.add(secondary_button("Close")).clicked() {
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

fn column_rect(inner: egui::Rect, span: ColumnSpan) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(inner.left() + span.x, inner.top()),
        egui::vec2(span.width, inner.height()),
    )
}

fn header_cell(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    text: &str,
    align: egui::Align,
    palette: &ThemePalette,
) {
    let layout = if align == egui::Align::Max {
        egui::Layout::right_to_left(egui::Align::Center)
    } else {
        egui::Layout::left_to_right(egui::Align::Center)
    };
    let mut cell_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout));
    cell_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    cell_ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .small()
                .strong()
                .color(palette.text_muted.to_color32()),
        )
        .truncate()
        .selectable(false),
    );
}

fn mono_cell(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    text: &str,
    align: egui::Align,
    color: egui::Color32,
) {
    let layout = if align == egui::Align::Max {
        egui::Layout::right_to_left(egui::Align::Center)
    } else {
        egui::Layout::left_to_right(egui::Align::Center)
    };
    let mut cell_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout));
    cell_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    cell_ui.add(
        egui::Label::new(egui::RichText::new(text).monospace().color(color))
            .truncate()
            .selectable(false),
    );
}

fn render_progress_cell(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    view: &DownloadView,
    palette: &ThemePalette,
) {
    let gap = 6.0;
    let label_w = 84.0;
    let bar_w = (rect.width() - label_w - gap).max(48.0);
    let label_text = format_status_label(view);
    let indeterminate = view.item.status == PersistedStatus::Downloading
        && view.item.total_bytes.is_none()
        && !view.verifying;

    let clip = rect.intersect(ui.clip_rect());
    let bar_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + bar_w * 0.5, rect.center().y),
        egui::vec2(bar_w, 7.0),
    );
    let painter = ui.painter().with_clip_rect(clip);
    let radius = egui::CornerRadius::same(3);
    painter.rect_filled(bar_rect, radius, palette.progress_track.to_color32());

    let fill_color = match view.item.status {
        PersistedStatus::Completed if view.item.file_missing => palette.warning_border.to_color32(),
        PersistedStatus::Completed => palette.success.to_color32(),
        PersistedStatus::Failed => palette.error.to_color32(),
        PersistedStatus::Downloading | PersistedStatus::Queued => palette.accent.to_color32(),
        PersistedStatus::Paused => palette.text_muted.to_color32(),
    };

    if indeterminate {
        let t = (ui.input(|i| i.time) as f32 * 0.75) % 1.0;
        let seg_w = bar_rect.width() * 0.34;
        let travel = bar_rect.width() - seg_w;
        let offset = if t < 0.5 {
            (t * 2.0) * travel
        } else {
            (1.0 - (t - 0.5) * 2.0) * travel
        };
        let fill_rect = egui::Rect::from_min_size(
            egui::pos2(bar_rect.left() + offset, bar_rect.top()),
            egui::vec2(seg_w, bar_rect.height()),
        );
        painter.rect_filled(fill_rect, radius, fill_color);
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    } else {
        let frac = view.progress_fraction().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
        if frac > 0.0 {
            let fill_rect = egui::Rect::from_min_size(
                bar_rect.min,
                egui::vec2(bar_rect.width() * frac, bar_rect.height()),
            );
            painter.rect_filled(fill_rect, radius, fill_color);
        }
    }

    let label_color = match view.item.status {
        PersistedStatus::Failed => palette.error.to_color32(),
        PersistedStatus::Completed if view.item.file_missing => palette.warning_border.to_color32(),
        PersistedStatus::Completed => palette.success.to_color32(),
        _ => palette.text_muted.to_color32(),
    };
    let label_rect =
        egui::Rect::from_min_max(egui::pos2(rect.left() + bar_w + gap, rect.top()), rect.max);
    mono_cell(ui, label_rect, &label_text, egui::Align::Max, label_color);
}

fn non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}
