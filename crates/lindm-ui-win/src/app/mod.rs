use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Context;
use eframe::egui;
use lindm_client::{
    apply_never_show_completion_dialog, clipboard_download_url, detect_newly_started_ids,
    filter_view_ids, format_batch_status, format_progress_window_title, is_pausable_status,
    is_resumable_status, load_ui_layout, middle_truncate, non_empty_trimmed,
    persist_disable_completion_dialog, redownload_request, save_ui_layout, should_delete_file_for,
    snapshot_completed_ids, CreateDownloadRequest, DaemonClient, DaemonEndpoint, DaemonEvent,
    DownloadItem, DownloadTableModel, DownloadView, PairingQueue, RemoveMode, SelectionSummary,
    SettingsTab, UpdateCheckResponse, PAIRING_APPROVE_DELAY, PAIRING_BANNER_TTL,
};
use lindm_core::{validate_download_url, DownloadOptions, PersistedStatus, Settings};
use tokio::sync::mpsc;

use crate::cli::{StartupAction, UiCliOptions};
use crate::icon::{generate_rgba_icon, ICON_SIZE};
use crate::instance::{
    send_ui_command_with_retry, try_bind_instance_with_commands, InstanceCommand, InstanceGuard,
    UI_INSTANCE_FILE,
};
use crate::shell::{open_file, open_folder, open_http_url, spawn_tray_if_needed};
use crate::state::{
    apply_create_download_to_add_modal, decide_close_action, matches_queue_and_search,
    progress_viewport_builder, progress_window_default_size, reset_on_disconnect,
    resolve_context_batch_ids, resolve_escape_target, should_cancel_standalone_close,
    should_standalone_progress_run, summarize_visible_selection_for_filter,
    visible_selected_views_for_filter, AddUrlModalState, AtomicFlagGuard, CloseAction,
    ConnectionState, CreateDownloadSource, EscapeContext, EscapeTarget, ProgressDispatchTracker,
    ProgressUiState, PropertiesDraft, QueueCounts, QueueFilter, RaiseAction, RaisePulse,
    SelectionState, SettingsDraft, StatusToast, TableViewState, COMPLETION_WINDOW_MIN_HEIGHT,
    COMPLETION_WINDOW_MIN_WIDTH, MAIN_WINDOW_DEFAULT_HEIGHT, MAIN_WINDOW_DEFAULT_WIDTH,
    MAIN_WINDOW_MIN_HEIGHT, MAIN_WINDOW_MIN_WIDTH, NARROW_RAIL_BREAKPOINT,
};
use crate::theme::egui_theme::{apply_theme, install_windows_fonts, sync_system_theme_if_needed};
use crate::theme::{
    load_theme_preference, save_theme_preference, ResolvedTheme, ThemePalette, ThemePreference,
};
use crate::views::{FolderPickTarget, RemoveModalState};

const RAISE_PULSE_INTERVAL: Duration = Duration::from_millis(16);

fn build_runtime(worker_threads: usize) -> anyhow::Result<Arc<tokio::runtime::Runtime>> {
    Ok(Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(worker_threads)
            .enable_all()
            .build()
            .context("failed to initialize async runtime")?,
    ))
}

fn app_icon() -> Arc<egui::IconData> {
    static ICON: OnceLock<Arc<egui::IconData>> = OnceLock::new();
    Arc::clone(ICON.get_or_init(|| {
        Arc::new(egui::IconData {
            rgba: generate_rgba_icon(),
            width: ICON_SIZE,
            height: ICON_SIZE,
        })
    }))
}

fn spawn_daemon_event_bridge<M, F>(
    rt: &Arc<tokio::runtime::Runtime>,
    endpoint: DaemonEndpoint,
    initial_client: Option<DaemonClient>,
    auto_spawn: bool,
    tx: mpsc::UnboundedSender<M>,
    ctx: egui::Context,
    map: F,
) where
    M: Send + 'static,
    F: Fn(DaemonEvent) -> M + Send + 'static,
{
    let (daemon_tx, mut daemon_rx) = mpsc::unbounded_channel();
    rt.spawn(async move {
        DaemonClient::run_events_loop_from_endpoint(
            endpoint,
            initial_client,
            auto_spawn,
            daemon_tx,
        )
        .await;
    });
    rt.spawn(async move {
        while let Some(ev) = daemon_rx.recv().await {
            if tx.send(map(ev)).is_err() {
                break;
            }
            while let Ok(next_ev) = daemon_rx.try_recv() {
                if tx.send(map(next_ev)).is_err() {
                    return;
                }
            }
            ctx.request_repaint();
        }
    });
}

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

    let rt = build_runtime(2)?;
    let endpoint = opts.endpoint;
    let startup_action = opts.startup_action;

    // Acquire the OS instance lock first so cold launch never stalls 200ms on a stale
    // post-crash ui.instance file and lindm-tray never races with MainWindowApp.
    let (tx, rx) = mpsc::unbounded_channel();
    let ipc_ctx: Arc<OnceLock<egui::Context>> = Arc::new(OnceLock::new());
    let ipc_ctx_cb = Arc::clone(&ipc_ctx);
    let ipc_tx = tx.clone();
    let Some(instance_guard) =
        try_bind_instance_with_commands(&endpoint.config_dir, UI_INSTANCE_FILE, move |cmd| {
            if let Some(focus_ctx) = ipc_ctx_cb.get() {
                focus_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                focus_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                focus_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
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
            if let Some(focus_ctx) = ipc_ctx_cb.get() {
                focus_ctx.request_repaint();
            }
        })?
    else {
        let _ = send_ui_command_with_retry(&endpoint.config_dir, instance_cmd);
        return Ok(());
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([MAIN_WINDOW_DEFAULT_WIDTH, MAIN_WINDOW_DEFAULT_HEIGHT])
            .with_min_inner_size([MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT])
            .with_icon(app_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "LinDM",
        native_options,
        Box::new(move |cc| {
            let _ = ipc_ctx.set(cc.egui_ctx.clone());
            Ok(Box::new(MainWindowApp::new(
                cc.egui_ctx.clone(),
                endpoint,
                rt,
                startup_action,
                instance_guard,
                tx,
                rx,
            )))
        }),
    )
    .map_err(|err| anyhow::anyhow!("eframe error: {err}"))
}

mod actions;
mod chrome;
mod downloads_table;
mod modals;
mod settings_view;
mod standalone;

use standalone::{apply_raise_action, run_completed_dialog, run_progress_dialog};

enum UiMessage {
    Daemon(DaemonEvent),
    Status(String),
    AddDownloadResult(Result<DownloadItem, String>),
    RedownloadResult(Result<DownloadItem, String>),
    UrlUpdated(Result<DownloadItem, String>),
    DownloadOptionsUpdated {
        download_id: String,
        from_connections_tab: bool,
        success_msg: &'static str,
        result: Result<DownloadItem, String>,
    },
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

struct MainWindowApp {
    endpoint: DaemonEndpoint,
    rt: Arc<tokio::runtime::Runtime>,
    _instance_guard: InstanceGuard,
    client: Option<DaemonClient>,
    tx: mpsc::UnboundedSender<UiMessage>,
    rx: mpsc::UnboundedReceiver<UiMessage>,
    model: DownloadTableModel,
    selection: SelectionState,
    table_state: TableViewState,
    settings: Settings,
    settings_draft: SettingsDraft,
    settings_tab: SettingsTab,
    settings_error: Option<String>,
    settings_status_note: Option<&'static str>,
    settings_dirty: bool,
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
    search_open: bool,
    focus_search: bool,
    search_query: String,
    active_filter: QueueFilter,
    rail_compact_override: Option<bool>,
    cached_counts: QueueCounts,
    cached_counts_rev: u64,
    cached_visible_ids: Vec<String>,
    cached_visible_rev: u64,
    cached_visible_query: String,
    cached_visible_filter: QueueFilter,
    add_modal: AddUrlModalState,
    remove_modal: Option<RemoveModalState>,
    properties_modal: Option<PropertiesDraft>,
    progress_window_ids: Vec<String>,
    progress_opened_ids: ProgressDispatchTracker,
    progress_raise_pulses: HashMap<String, RaisePulse>,
    progress_ui_states: HashMap<String, ProgressUiState>,
    main_raise_pulse: Option<RaisePulse>,
    pairing_queue: PairingQueue,
    pairing_in_flight: bool,
    completion_popups: VecDeque<CompletionPopup>,
    confirm_quit_active: bool,
    shutting_down: bool,
    allow_close: bool,
    tray_bootstrapped: bool,
    refresh_in_flight: Arc<AtomicBool>,
    connection_state: ConnectionState,
    status_toast: StatusToast,
    theme_pref: ThemePreference,
    committed_theme_pref: ThemePreference,
    resolved_theme: ResolvedTheme,
    palette: ThemePalette,
}

impl MainWindowApp {
    fn new(
        ctx: egui::Context,
        endpoint: DaemonEndpoint,
        rt: Arc<tokio::runtime::Runtime>,
        startup_action: Option<StartupAction>,
        instance_guard: InstanceGuard,
        tx: mpsc::UnboundedSender<UiMessage>,
        rx: mpsc::UnboundedReceiver<UiMessage>,
    ) -> Self {
        install_windows_fonts(&ctx);
        let theme_pref = load_theme_preference(&endpoint.config_dir);
        let (resolved_theme, palette) = apply_theme(&ctx, theme_pref);
        let layout_prefs = load_ui_layout(&endpoint.config_dir);
        let mut model = DownloadTableModel::default();
        model.set_sort(layout_prefs.sort_column, layout_prefs.sort_direction);
        let table_state = TableViewState::from_prefs(&layout_prefs);

        spawn_daemon_event_bridge(
            &rt,
            endpoint.clone(),
            None,
            true,
            tx.clone(),
            ctx,
            UiMessage::Daemon,
        );

        let settings = Settings::default();
        let settings_draft = SettingsDraft::from_settings(&settings);
        let mut add_modal = AddUrlModalState::default();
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

        let status_toast = StatusToast::default();

        Self {
            endpoint,
            rt,
            _instance_guard: instance_guard,
            client: None,
            tx,
            rx,
            model,
            selection: SelectionState::default(),
            table_state,
            settings,
            settings_draft,
            settings_tab: SettingsTab::General,
            settings_error: None,
            settings_status_note: None,
            settings_dirty: false,
            settings_loading: false,
            settings_saving: false,
            token_copy_feedback: None,
            picking_folder: false,
            show_settings,
            daemon_version: None,
            update_checking: false,
            update_status_text: None,
            pending_update: None,
            startup_update_checked: false,
            search_open: false,
            focus_search: false,
            search_query: String::new(),
            active_filter: QueueFilter::All,
            rail_compact_override: None,
            cached_counts: QueueCounts::default(),
            cached_counts_rev: u64::MAX,
            cached_visible_ids: Vec::new(),
            cached_visible_rev: u64::MAX,
            cached_visible_query: String::new(),
            cached_visible_filter: QueueFilter::All,
            add_modal,
            remove_modal: None,
            properties_modal: None,
            progress_window_ids: Vec::new(),
            progress_opened_ids: ProgressDispatchTracker::default(),
            progress_raise_pulses: HashMap::new(),
            progress_ui_states: HashMap::new(),
            main_raise_pulse: None,
            pairing_queue: PairingQueue::default(),
            pairing_in_flight: false,
            completion_popups: VecDeque::new(),
            confirm_quit_active: false,
            shutting_down: false,
            allow_close: false,
            tray_bootstrapped: false,
            refresh_in_flight: Arc::new(AtomicBool::new(false)),
            connection_state: ConnectionState::Connecting,
            status_toast,
            theme_pref,
            committed_theme_pref: theme_pref,
            resolved_theme,
            palette,
        }
    }

    pub(super) fn set_transient_status(&mut self, ctx: &egui::Context, message: impl Into<String>) {
        self.status_toast.set_transient(message, Instant::now());
        if let Some(remaining) = self.status_toast.prune(Instant::now()) {
            ctx.request_repaint_after(remaining);
        }
    }

    pub(super) fn persist_ui_layout(&self) {
        let prefs = self
            .table_state
            .to_prefs(self.model.sort_column(), self.model.sort_direction());
        let _ = save_ui_layout(&self.endpoint.config_dir, &prefs);
    }

    pub(super) fn preview_theme(&mut self, ctx: &egui::Context, pref: ThemePreference) {
        if self.theme_pref == pref {
            return;
        }
        self.theme_pref = pref;
        let (resolved, palette) = apply_theme(ctx, pref);
        self.resolved_theme = resolved;
        self.palette = palette;
        if self.theme_pref != self.committed_theme_pref {
            self.settings_dirty = true;
        }
        ctx.request_repaint();
    }

    pub(super) fn discard_settings(&mut self, ctx: &egui::Context) {
        self.settings_draft = SettingsDraft::from_settings(&self.settings);
        self.settings_dirty = false;
        self.settings_error = None;
        self.settings_status_note = None;
        self.show_settings = false;
        self.preview_theme(ctx, self.committed_theme_pref);
    }

    pub(super) fn reset_settings_to_defaults(&mut self, ctx: &egui::Context) {
        let draft_changed = self.settings_draft.reset_preferences_to_defaults();
        let default_theme = ThemePreference::default();
        let theme_changed = self.theme_pref != default_theme;
        if theme_changed {
            self.preview_theme(ctx, default_theme);
        }
        if draft_changed || theme_changed {
            self.settings_dirty = true;
            self.settings_error = None;
            self.settings_status_note = Some(lindm_client::RESET_DEFAULTS_STAGED_NOTICE);
            ctx.request_repaint();
        }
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
        self.settings_dirty = false;
        self.settings_error = None;
        self.settings_status_note = None;
        self.token_copy_feedback = None;
        self.refresh_settings(ctx);
        self.refresh_daemon_health(ctx);
    }

    fn handle_created_download(&mut self, ctx: &egui::Context, item: DownloadItem, status: &str) {
        let id = item.id.clone();
        let started_active = item.status != PersistedStatus::Completed;
        let done = self.model.upsert_item(item);
        if let Some(completed) = done {
            self.enqueue_completion_popup(ctx, completed);
        } else if started_active && self.settings.general.show_progress_window {
            self.open_progress_window_auto(&id);
        }
        self.set_transient_status(ctx, status);
    }

    fn drain_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                UiMessage::Daemon(ev) => self.handle_daemon_event(ctx, ev),
                UiMessage::Status(text) => self.set_transient_status(ctx, text),
                UiMessage::AddDownloadResult(res) => match res {
                    Ok(item) => {
                        self.handle_created_download(ctx, item, "Download started");
                        apply_create_download_to_add_modal(
                            &mut self.add_modal,
                            CreateDownloadSource::AddModal,
                            Ok(()),
                        );
                    }
                    Err(err) => {
                        let was_open = self.add_modal.open;
                        apply_create_download_to_add_modal(
                            &mut self.add_modal,
                            CreateDownloadSource::AddModal,
                            Err(err.clone()),
                        );
                        if !was_open {
                            self.set_transient_status(ctx, format!("Add download failed: {err}"));
                        }
                    }
                },
                UiMessage::RedownloadResult(res) => match res {
                    Ok(item) => {
                        self.handle_created_download(ctx, item, "Redownload started");
                    }
                    Err(err) => {
                        self.set_transient_status(ctx, format!("Redownload failed: {err}"));
                    }
                },
                UiMessage::UrlUpdated(res) => match res {
                    Ok(item) => {
                        self.model.upsert_item(item);
                        self.properties_modal = None;
                        self.set_transient_status(ctx, "Download URL updated");
                    }
                    Err(err) => {
                        if let Some(modal) = &mut self.properties_modal {
                            modal.saving = false;
                            modal.error = Some(err);
                        }
                    }
                },
                UiMessage::DownloadOptionsUpdated {
                    download_id,
                    from_connections_tab,
                    success_msg,
                    result,
                } => match result {
                    Ok(item) => {
                        let global_conns = self.settings.general.max_connections;
                        if let Some(ui_state) = self.progress_ui_states.get_mut(&download_id) {
                            ui_state.saving_options = false;
                            if from_connections_tab {
                                ui_state.connections_dirty = false;
                                ui_state.connections_feedback =
                                    Some((success_msg.to_string(), false));
                            } else {
                                ui_state.options_dirty = false;
                                ui_state.options_feedback = Some((success_msg.to_string(), false));
                            }
                            ui_state.sync_from_item(&item.options, global_conns);
                        }
                        if let Some(done) = self.model.upsert_item(item) {
                            self.enqueue_completion_popup(ctx, done);
                        }
                    }
                    Err(err) => {
                        if let Some(ui_state) = self.progress_ui_states.get_mut(&download_id) {
                            ui_state.saving_options = false;
                            let msg = format!("Save failed: {err}");
                            if from_connections_tab {
                                ui_state.connections_feedback = Some((msg, true));
                            } else {
                                ui_state.options_feedback = Some((msg, true));
                            }
                        }
                    }
                },
                UiMessage::SettingsRefreshed(res) => {
                    self.settings_loading = false;
                    match res {
                        Ok(fresh) => {
                            if !self.settings_dirty {
                                self.settings_draft = SettingsDraft::from_settings(&fresh);
                            }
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
                            if self.theme_pref != self.committed_theme_pref {
                                save_theme_preference(&self.endpoint.config_dir, self.theme_pref);
                                self.committed_theme_pref = self.theme_pref;
                            }
                            if saved.general.close_to_tray {
                                self.spawn_tray_async();
                            }
                            self.settings_draft = SettingsDraft::from_settings(&saved);
                            self.settings_dirty = false;
                            self.settings = saved;
                            self.settings_error = None;
                            self.settings_status_note = None;
                            self.show_settings = false;
                            self.set_transient_status(ctx, "Settings saved");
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
                        self.settings_dirty = true;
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
                            let msg = if approve {
                                "Browser extension connected"
                            } else {
                                "Connection request denied"
                            };
                            self.set_transient_status(ctx, msg);
                        }
                        Err(err) => {
                            self.set_transient_status(
                                ctx,
                                format!("Connection update failed: {err}"),
                            );
                        }
                    }
                }
                UiMessage::FocusWindow => {
                    self.main_raise_pulse = Some(RaisePulse::start());
                }
                UiMessage::OpenAddUrl => {
                    self.main_raise_pulse = Some(RaisePulse::start());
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
                self.connection_state = ConnectionState::Connected;
                self.status_toast.clear();
            }
            DaemonEvent::ClientUpdated(client) => {
                self.client = Some(client);
                self.refresh_daemon_health(ctx);
                if self.show_settings {
                    self.refresh_settings(ctx);
                }
            }
            DaemonEvent::Disconnected(reason) => {
                self.client = None;
                reset_on_disconnect(
                    &mut self.daemon_version,
                    &mut self.settings_loading,
                    &mut self.connection_state,
                    &reason,
                );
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
                let active_non_completed: HashSet<String> = self
                    .model
                    .iter()
                    .filter(|v| v.item.status != PersistedStatus::Completed)
                    .map(|v| v.item.id.clone())
                    .collect();
                self.progress_opened_ids
                    .retain_existing(&active_non_completed);
                self.progress_window_ids
                    .retain(|id| active_non_completed.contains(id));
                self.progress_raise_pulses
                    .retain(|id, _| self.progress_window_ids.iter().any(|open| open == id));
                self.progress_ui_states
                    .retain(|id, _| self.progress_window_ids.iter().any(|open| open == id));
                if self.settings.general.show_progress_window {
                    for id in newly_started {
                        self.open_progress_window_auto(&id);
                    }
                }
                for item in completed {
                    self.enqueue_completion_popup(ctx, item);
                }
            }
            DaemonEvent::Progress(frame) => {
                let (needs_refresh, completed) = self.model.apply_progress(&frame);
                if frame.status == "cancelled" {
                    self.progress_opened_ids.release(&frame.download_id);
                    self.progress_window_ids
                        .retain(|id| id != &frame.download_id);
                    self.progress_raise_pulses.remove(&frame.download_id);
                    self.progress_ui_states.remove(&frame.download_id);
                    let existing: HashSet<String> =
                        self.model.iter().map(|v| v.item.id.clone()).collect();
                    self.selection.retain_existing(&existing);
                }
                if needs_refresh {
                    self.refresh_downloads(ctx);
                }
                if let Some(item) = completed {
                    self.enqueue_completion_popup(ctx, item);
                }
            }
            DaemonEvent::SettingsLoaded(settings) => {
                if !self.tray_bootstrapped && settings.general.close_to_tray {
                    self.tray_bootstrapped = true;
                    self.spawn_tray_async();
                }
                let should_check =
                    !self.startup_update_checked && settings.general.check_updates_on_startup;
                if !self.show_settings || !self.settings_dirty {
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
                self.set_transient_status(ctx, "Browser extension wants to connect");
            }
            DaemonEvent::Shutdown => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    pub(super) fn ensure_queue_counts(&mut self) -> QueueCounts {
        let rev = self.model.order_revision();
        if self.cached_counts_rev != rev {
            self.cached_counts = QueueCounts::from_model(&self.model);
            self.cached_counts_rev = rev;
        }
        self.cached_counts
    }

    pub(super) fn ensure_visible_ids(&mut self) {
        let rev = self.model.order_revision();
        if self.cached_visible_rev == rev
            && self.cached_visible_query == self.search_query
            && self.cached_visible_filter == self.active_filter
        {
            return;
        }
        self.cached_visible_ids.clear();
        let query_lower = self.search_query.trim().to_lowercase();
        let filter = self.active_filter;
        self.cached_visible_ids.extend(
            self.model
                .iter()
                .filter(|v| matches_queue_and_search(v, filter, &query_lower))
                .map(|v| v.item.id.clone()),
        );
        self.cached_visible_rev = rev;
        self.cached_visible_query.clone_from(&self.search_query);
        self.cached_visible_filter = filter;
    }

    pub(super) fn selected_summary_for_cached_visible(&self) -> SelectionSummary {
        summarize_visible_selection_for_filter(
            &self.model,
            &self.cached_visible_ids,
            &self.selection,
            self.active_filter,
            &self.search_query,
        )
    }

    fn selected_views(&self) -> Vec<&DownloadView> {
        visible_selected_views_for_filter(
            &self.model,
            &self.selection,
            self.active_filter,
            &self.search_query,
        )
    }

    fn open_progress_window_auto(&mut self, id: &str) {
        if !self.progress_opened_ids.claim_once(id) {
            return;
        }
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

    pub(super) fn open_or_focus_progress_window(&mut self, ctx: &egui::Context, id: &str) {
        let already_open = self
            .progress_window_ids
            .iter()
            .any(|existing| existing == id);
        if !already_open {
            self.progress_window_ids.push(id.to_string());
        } else {
            let vp_id = egui::ViewportId::from_hash_of(("lindm_progress_vp", id));
            ctx.send_viewport_cmd_to(vp_id, egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd_to(vp_id, egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd_to(vp_id, egui::ViewportCommand::Focus);
        }
        self.progress_raise_pulses
            .insert(id.to_string(), RaisePulse::start());
        ctx.request_repaint();
    }

    pub(super) fn submit_download_options(
        &mut self,
        ctx: &egui::Context,
        download_id: String,
        options: DownloadOptions,
        from_connections_tab: bool,
        success_msg: &'static str,
    ) {
        let Some(client) = self.client.clone() else {
            if let Some(ui_state) = self.progress_ui_states.get_mut(&download_id) {
                let err = ("Not connected to LinDM yet.".to_string(), true);
                if from_connections_tab {
                    ui_state.connections_feedback = Some(err);
                } else {
                    ui_state.options_feedback = Some(err);
                }
            }
            return;
        };
        if let Some(ui_state) = self.progress_ui_states.get_mut(&download_id) {
            if ui_state.saving_options {
                return;
            }
            ui_state.saving_options = true;
        }
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        let id_for_msg = download_id.clone();
        self.rt.spawn(async move {
            let result = client
                .update_download_options(&download_id, &options)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::DownloadOptionsUpdated {
                download_id: id_for_msg,
                from_connections_tab,
                success_msg,
                result,
            });
            repaint_ctx.request_repaint();
        });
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

    fn enqueue_completion_popup(&mut self, ctx: &egui::Context, item: DownloadItem) {
        self.progress_opened_ids.release(&item.id);
        self.progress_window_ids.retain(|id| id != &item.id);
        self.progress_raise_pulses.remove(&item.id);
        self.progress_ui_states.remove(&item.id);
        if item.options.open_folder_on_complete {
            open_folder(&item.dest_path);
        }
        self.set_transient_status(
            ctx,
            format!("Completed: {}", middle_truncate(&item.filename, 48)),
        );
        if self.settings.general.show_completion_dialog {
            self.completion_popups.push_back(CompletionPopup {
                item,
                never_show: false,
            });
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

        let any_popup_open = ctx.memory(|m| m.any_popup_open());
        if !any_popup_open
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            match resolve_escape_target(EscapeContext {
                any_popup_open,
                confirm_quit_active: self.confirm_quit_active,
                properties_open: self.properties_modal.is_some(),
                completion_open: !self.completion_popups.is_empty(),
                remove_open: self.remove_modal.is_some(),
                add_open: self.add_modal.open,
                search_open: self.search_open,
                show_settings: self.show_settings,
            }) {
                EscapeTarget::QuitModal => {
                    self.confirm_quit_active = false;
                    return;
                }
                EscapeTarget::PropertiesModal => {
                    self.properties_modal = None;
                    return;
                }
                EscapeTarget::CompletionPopup => {
                    if let Some(popped) = self.completion_popups.pop_front() {
                        if popped.never_show {
                            self.disable_completion_dialog(ctx);
                        }
                    }
                    return;
                }
                EscapeTarget::RemoveModal => {
                    self.remove_modal = None;
                    return;
                }
                EscapeTarget::AddModal => {
                    if !self.add_modal.submitting {
                        self.add_modal.open = false;
                    }
                    return;
                }
                EscapeTarget::SearchBar => {
                    self.search_query.clear();
                    self.search_open = false;
                    return;
                }
                EscapeTarget::Settings => {
                    self.discard_settings(ctx);
                    return;
                }
                EscapeTarget::None => {}
            }
        }

        if self.has_active_modal() {
            return;
        }

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma)) {
            if self.show_settings {
                self.discard_settings(ctx);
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
            self.ensure_visible_ids();
            self.selection.select_all(&self.cached_visible_ids);
            return;
        }

        if crate::views::can_handle_global_activation_key(ctx)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space))
        {
            let views = self.selected_views();
            let summary = SelectionSummary::from_views(&views);
            if summary.pausable > 0 {
                let ids = filter_view_ids(views, is_pausable_status);
                self.run_batch_pause(ctx, ids);
            } else if summary.resumable > 0 {
                let ids = filter_view_ids(views, is_resumable_status);
                self.run_batch_resume(ctx, ids);
            }
            return;
        }

        let shift_delete =
            ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::Delete));
        let plain_delete = !shift_delete
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Delete));
        if shift_delete || plain_delete {
            self.ensure_visible_ids();
            let ids = self.selection.ids_in_order(&self.cached_visible_ids);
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
}

impl eframe::App for MainWindowApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        sync_system_theme_if_needed(
            ctx,
            self.theme_pref,
            &mut self.resolved_theme,
            &mut self.palette,
        );
        if let Some(remaining) = self.status_toast.prune(Instant::now()) {
            ctx.request_repaint_after(remaining);
        }
        self.drain_messages(ctx);
        self.step_main_raise_pulse(ctx);
        self.prune_expired_pairing(ctx);

        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            match decide_close_action(
                self.settings.general.close_to_tray,
                self.model.active_or_queued_count(),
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
        self.ensure_visible_ids();
        let selected_summary = self.selected_summary_for_cached_visible();
        self.render_left_rail(ctx);
        if !self.show_settings {
            self.render_workspace_header(ctx, selected_summary);
            self.render_disconnected_banner(ctx);
            self.render_search_bar(ctx);
        }
        self.render_pairing_banner(ctx);
        self.render_update_banner(ctx);
        if !self.show_settings {
            self.render_contextual_toast(ctx);
        }
        if self.show_settings {
            self.render_settings_view(ctx);
        } else {
            self.render_downloads_view(ctx);
        }
        self.render_modals(ctx);
        self.render_progress_viewports(ctx);
    }
}
