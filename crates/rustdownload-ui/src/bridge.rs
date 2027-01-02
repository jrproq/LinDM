use std::collections::{HashMap, HashSet};
use std::path::Path;
#[cfg(any(windows, test))]
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Context as _;
use rustdownload_client::{
    classify_filename, detect_newly_started_ids, is_safe_open_path, matches_queue_and_search,
    parent_folder, sanitize_disconnect_message, CreateDownloadRequest, DaemonClient,
    DaemonEndpoint, DaemonEvent, DownloadItem, DownloadTableModel, DownloadView, FileKind,
    PairingQueue, PairingRequest, QueueCounts, QueueFilter, SortColumn, UpdateCheckResponse,
    PAIRING_BANNER_TTL,
};
use rustdownload_core::{DownloadOptions, PersistedStatus, Settings};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileTypeFilter {
    Videos,
    Music,
    Archives,
    Programs,
    Documents,
    Other,
}

impl FileTypeFilter {
    pub const ALL: [Self; 6] = [
        Self::Videos,
        Self::Music,
        Self::Archives,
        Self::Programs,
        Self::Documents,
        Self::Other,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Videos => "Videos",
            Self::Music => "Music",
            Self::Archives => "Archives",
            Self::Programs => "Programs",
            Self::Documents => "Documents",
            Self::Other => "Other",
        }
    }

    pub const fn from_file_kind(kind: FileKind) -> Self {
        match kind {
            FileKind::Video => Self::Videos,
            FileKind::Audio => Self::Music,
            FileKind::Archive => Self::Archives,
            FileKind::Executable | FileKind::DiskImage => Self::Programs,
            FileKind::Document => Self::Documents,
            FileKind::Image | FileKind::Generic => Self::Other,
        }
    }

    pub fn matches_filename(self, filename: &str) -> bool {
        Self::from_file_kind(classify_filename(filename)) == self
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileTypeCounts {
    pub videos: usize,
    pub music: usize,
    pub archives: usize,
    pub programs: usize,
    pub documents: usize,
    pub other: usize,
}

impl FileTypeCounts {
    pub fn from_model(model: &DownloadTableModel) -> Self {
        let mut counts = Self::default();
        for view in model.iter() {
            match FileTypeFilter::from_file_kind(classify_filename(&view.item.filename)) {
                FileTypeFilter::Videos => counts.videos += 1,
                FileTypeFilter::Music => counts.music += 1,
                FileTypeFilter::Archives => counts.archives += 1,
                FileTypeFilter::Programs => counts.programs += 1,
                FileTypeFilter::Documents => counts.documents += 1,
                FileTypeFilter::Other => counts.other += 1,
            }
        }
        counts
    }

    pub const fn for_filter(self, filter: FileTypeFilter) -> usize {
        match filter {
            FileTypeFilter::Videos => self.videos,
            FileTypeFilter::Music => self.music,
            FileTypeFilter::Archives => self.archives,
            FileTypeFilter::Programs => self.programs,
            FileTypeFilter::Documents => self.documents,
            FileTypeFilter::Other => self.other,
        }
    }
}

pub fn matches_all_filters(
    view: &DownloadView,
    queue_filter: QueueFilter,
    file_type: Option<FileTypeFilter>,
    query_lower: &str,
) -> bool {
    if !matches_queue_and_search(view, queue_filter, query_lower) {
        return false;
    }
    match file_type {
        Some(ft) => ft.matches_filename(&view.item.filename),
        None => true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected,
    Offline(String),
}

impl ConnectionState {
    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Connecting => "Daemon connecting",
            Self::Connected => "Daemon connected",
            Self::Offline(_) => "Daemon offline",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateCheckState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        current_version: String,
    },
    Available {
        latest_version: String,
        release_url: String,
    },
    Error(String),
}

#[derive(Debug, Clone)]
pub enum BridgeEvent {
    Daemon(DaemonEvent),
    ItemCreated(DownloadItem),
    ItemUpserted(DownloadItem),
    ItemRemoved(String),
    SettingsSaved {
        revision: u64,
        settings: Settings,
    },
    SettingsSaveFailed {
        revision: u64,
        error: String,
    },
    PairingResolved {
        request_id: String,
        approved: bool,
    },
    PairingReset,
    UpdateCheckFinished {
        manual: bool,
        result: Result<UpdateCheckResponse, String>,
    },
    ActionError(String),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BridgeEffects {
    pub refresh_downloads: bool,
    pub started_ids: Vec<String>,
    pub completed_items: Vec<DownloadItem>,
    pub failed_items: Vec<DownloadItem>,
    pub trigger_startup_update_check: bool,
    pub settings_loaded: Option<Settings>,
    pub settings_saved: Option<(u64, Settings)>,
    pub settings_save_failed: Option<(u64, String)>,
    pub pairing_changed: bool,
    pub new_active_pairing: Option<PairingRequest>,
}

#[derive(Debug)]
pub struct BridgeState {
    pub endpoint: DaemonEndpoint,
    pub connection: ConnectionState,
    pub client: Option<DaemonClient>,
    pub model: DownloadTableModel,
    pub settings: Option<Settings>,
    pub pairing_queue: PairingQueue,
    pub extension_connected: bool,
    pub update_status: UpdateCheckState,
    startup_update_checked: bool,
    pub notice: Option<String>,
}

impl BridgeState {
    pub fn new(endpoint: DaemonEndpoint) -> Self {
        Self {
            endpoint,
            connection: ConnectionState::Connecting,
            client: None,
            model: DownloadTableModel::default(),
            settings: None,
            pairing_queue: PairingQueue::default(),
            extension_connected: false,
            update_status: UpdateCheckState::Idle,
            startup_update_checked: false,
            notice: None,
        }
    }

    pub fn active_pairing(&self) -> Option<&PairingRequest> {
        self.pairing_queue.active()
    }

    pub fn apply_settings_snapshot(&mut self, settings: Settings) -> bool {
        self.settings = Some(settings);
        let mut effects = BridgeEffects::default();
        self.maybe_trigger_startup_update_check(&mut effects);
        effects.trigger_startup_update_check
    }

    fn maybe_trigger_startup_update_check(&mut self, effects: &mut BridgeEffects) {
        if self.startup_update_checked || self.client.is_none() {
            return;
        }
        if self
            .settings
            .as_ref()
            .is_some_and(|s| s.general.check_updates_on_startup)
        {
            self.startup_update_checked = true;
            effects.trigger_startup_update_check = true;
        }
    }

    fn should_show_progress_window(&self) -> bool {
        self.settings
            .as_ref()
            .is_none_or(|s| s.general.show_progress_window)
    }

    pub fn apply_event(&mut self, event: BridgeEvent) -> BridgeEffects {
        let mut effects = BridgeEffects::default();
        match event {
            BridgeEvent::Daemon(DaemonEvent::Connected) => {
                self.connection = ConnectionState::Connected;
                self.notice = None;
            }
            BridgeEvent::Daemon(DaemonEvent::ClientUpdated(client)) => {
                self.client = Some(client);
                self.maybe_trigger_startup_update_check(&mut effects);
            }
            BridgeEvent::Daemon(DaemonEvent::Disconnected(reason)) => {
                self.connection = ConnectionState::Offline(sanitize_disconnect_message(&reason));
            }
            BridgeEvent::Daemon(DaemonEvent::DownloadsLoaded(items)) => {
                let was_initialized = self.model.is_initialized();
                let prev_ids: HashSet<String> =
                    self.model.iter().map(|v| v.item.id.clone()).collect();
                let prev_statuses: HashMap<String, PersistedStatus> = self
                    .model
                    .iter()
                    .map(|v| (v.item.id.clone(), v.item.status))
                    .collect();

                if self.should_show_progress_window() {
                    effects.started_ids =
                        detect_newly_started_ids(was_initialized, &prev_ids, &items);
                }
                if was_initialized {
                    for item in &items {
                        if item.status == PersistedStatus::Failed
                            && prev_statuses.get(&item.id).copied() != Some(PersistedStatus::Failed)
                        {
                            effects.failed_items.push(item.clone());
                        }
                    }
                }
                effects.completed_items = self.model.sync_downloads(items);
            }
            BridgeEvent::Daemon(DaemonEvent::Progress(frame)) => {
                let prev_status = self.model.get(&frame.download_id).map(|v| v.item.status);
                let (needs_refresh, completed) = self.model.apply_progress(&frame);
                effects.refresh_downloads = needs_refresh;
                if let Some(item) = completed {
                    effects.completed_items.push(item);
                }
                if prev_status != Some(PersistedStatus::Failed) {
                    if let Some(view) = self.model.get(&frame.download_id) {
                        if view.item.status == PersistedStatus::Failed {
                            effects.failed_items.push(view.item.clone());
                        }
                    }
                }
            }
            BridgeEvent::Daemon(DaemonEvent::SettingsLoaded(settings)) => {
                effects.settings_loaded = Some(settings);
            }
            BridgeEvent::Daemon(DaemonEvent::PairingRequested(req)) => {
                if let Some(active) = self.pairing_queue.enqueue(req, Instant::now()) {
                    effects.new_active_pairing = Some(active);
                }
                effects.pairing_changed = true;
            }
            BridgeEvent::Daemon(DaemonEvent::PairingOverviewLoaded(overview)) => {
                self.extension_connected = overview.connected;
                if let Some(active) = self.pairing_queue.reconcile_pending(
                    &overview.pending,
                    Instant::now(),
                    PAIRING_BANNER_TTL,
                ) {
                    effects.new_active_pairing = Some(active);
                }
                effects.pairing_changed = true;
            }
            BridgeEvent::Daemon(DaemonEvent::Shutdown) => {
                self.connection =
                    ConnectionState::Offline("Background service stopped.".to_string());
            }
            BridgeEvent::ItemCreated(item) => {
                let id = item.id.clone();
                let open_progress =
                    item.status != PersistedStatus::Completed && self.should_show_progress_window();
                self.model.upsert_item(item);
                self.notice = None;
                if open_progress {
                    effects.started_ids.push(id);
                }
            }
            BridgeEvent::ItemUpserted(item) => {
                self.model.upsert_item(item);
                self.notice = None;
            }
            BridgeEvent::ItemRemoved(id) => {
                self.model.remove(&id);
                self.notice = None;
            }
            BridgeEvent::SettingsSaved { revision, settings } => {
                effects.settings_saved = Some((revision, settings));
            }
            BridgeEvent::SettingsSaveFailed { revision, error } => {
                effects.settings_save_failed = Some((revision, error));
            }
            BridgeEvent::PairingResolved {
                request_id,
                approved,
            } => {
                if let Some(Some((next, _))) =
                    self.pairing_queue
                        .remove_by_id(&request_id, Instant::now(), PAIRING_BANNER_TTL)
                {
                    effects.new_active_pairing = Some(next);
                }
                if approved {
                    self.notice = None;
                }
                effects.pairing_changed = true;
            }
            BridgeEvent::PairingReset => {
                self.extension_connected = false;
                self.pairing_queue.clear();
                self.notice = None;
                effects.pairing_changed = true;
            }
            BridgeEvent::UpdateCheckFinished { manual, result } => match result {
                Ok(resp) => {
                    if resp.update_available {
                        if let Some(latest_version) = resp.latest_version {
                            self.update_status = UpdateCheckState::Available {
                                latest_version,
                                release_url: resp.release_url,
                            };
                        } else {
                            self.update_status = UpdateCheckState::UpToDate {
                                current_version: resp.current_version,
                            };
                        }
                    } else {
                        self.update_status = UpdateCheckState::UpToDate {
                            current_version: resp.current_version,
                        };
                    }
                }
                Err(err) => {
                    if manual {
                        self.update_status = UpdateCheckState::Error(err);
                    } else if matches!(self.update_status, UpdateCheckState::Checking) {
                        self.update_status = UpdateCheckState::Idle;
                    }
                }
            },
            BridgeEvent::ActionError(msg) => {
                self.notice = Some(msg);
            }
        }
        effects
    }

    pub fn queue_counts(&self) -> QueueCounts {
        QueueCounts::from_model(&self.model)
    }

    pub fn file_type_counts(&self) -> FileTypeCounts {
        FileTypeCounts::from_model(&self.model)
    }

    pub fn downloading_and_queued_counts(&self) -> (usize, usize) {
        let mut downloading = 0usize;
        let mut queued = 0usize;
        for view in self.model.iter() {
            match view.item.status {
                PersistedStatus::Downloading => downloading += 1,
                PersistedStatus::Queued => queued += 1,
                _ => {}
            }
        }
        (downloading, queued)
    }

    pub fn aggregate_speed_bps(&self) -> u64 {
        self.model.aggregate_speed_bps()
    }

    pub fn set_sort(&mut self, column: SortColumn) {
        self.model.set_sort(column, column.default_direction());
    }

    pub fn filtered_views<'a>(
        &'a self,
        queue_filter: QueueFilter,
        file_type: Option<FileTypeFilter>,
        query_lower: &'a str,
    ) -> impl Iterator<Item = &'a DownloadView> + 'a {
        self.model
            .iter()
            .filter(move |view| matches_all_filters(view, queue_filter, file_type, query_lower))
    }

    #[cfg(test)]
    pub fn filtered_ids(
        &self,
        queue_filter: QueueFilter,
        file_type: Option<FileTypeFilter>,
        query_lower: &str,
    ) -> Vec<String> {
        self.filtered_views(queue_filter, file_type, query_lower)
            .map(|view| view.item.id.clone())
            .collect()
    }
}

/// Non-blocking Tokio runtime handle that drives `rustdownload-client` HTTP/WS operations
/// and pushes `BridgeEvent`s into GPUI without any idle polling.
pub struct DaemonBridge {
    runtime: Arc<tokio::runtime::Runtime>,
    tx: mpsc::UnboundedSender<BridgeEvent>,
}

impl DaemonBridge {
    #[cfg(test)]
    pub fn new_inert() -> (Self, mpsc::UnboundedReceiver<BridgeEvent>) {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test tokio runtime"),
        );
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { runtime, tx }, rx)
    }

    pub fn start(
        endpoint: DaemonEndpoint,
    ) -> anyhow::Result<(Self, mpsc::UnboundedReceiver<BridgeEvent>)> {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("rustdownload-ui-net")
                .build()
                .context("failed to initialize Tokio background runtime")?,
        );

        let (tx, rx) = mpsc::unbounded_channel();
        let (daemon_tx, mut daemon_rx) = mpsc::unbounded_channel();

        let forward_tx = tx.clone();
        runtime.spawn(async move {
            while let Some(ev) = daemon_rx.recv().await {
                if forward_tx.send(BridgeEvent::Daemon(ev)).is_err() {
                    break;
                }
            }
        });

        runtime.spawn(async move {
            DaemonClient::run_events_loop_from_endpoint(endpoint, None, true, daemon_tx).await;
        });

        Ok((Self { runtime, tx }, rx))
    }

    pub fn runtime(&self) -> Arc<tokio::runtime::Runtime> {
        Arc::clone(&self.runtime)
    }

    pub fn refresh_downloads(&self, client: DaemonClient) {
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            match client.list_downloads().await {
                Ok(items) => {
                    let _ = tx.send(BridgeEvent::Daemon(DaemonEvent::DownloadsLoaded(items)));
                }
                Err(err) => {
                    let _ = tx.send(BridgeEvent::ActionError(format!("Refresh failed: {err}")));
                }
            }
        });
    }

    pub fn create_download_request(
        &self,
        client: Option<DaemonClient>,
        req: CreateDownloadRequest,
        max_connections: Option<u8>,
    ) {
        let tx = self.tx.clone();
        let Some(client) = client else {
            let _ = tx.send(BridgeEvent::ActionError(
                "Daemon is offline. Start rustdownload-daemon and try again.".to_string(),
            ));
            return;
        };
        self.runtime.spawn(async move {
            match client.create_download(&req).await {
                Ok(mut item) => {
                    if let Some(conns) = max_connections {
                        let opts = DownloadOptions {
                            max_connections: Some(conns),
                            ..item.options.clone()
                        };
                        match client.update_download_options(&item.id, &opts).await {
                            Ok(updated) => item = updated,
                            Err(err) => {
                                let _ = tx.send(BridgeEvent::ActionError(format!(
                                    "Download started, but connection override failed: {err}"
                                )));
                            }
                        }
                    }
                    let _ = tx.send(BridgeEvent::ItemCreated(item));
                }
                Err(err) => {
                    let _ = tx.send(BridgeEvent::ActionError(format!(
                        "Could not add download: {err}"
                    )));
                }
            }
        });
    }

    pub fn update_download_options(
        &self,
        client: Option<DaemonClient>,
        id: String,
        options: DownloadOptions,
    ) {
        let tx = self.tx.clone();
        let Some(client) = client else {
            let _ = tx.send(BridgeEvent::ActionError("Daemon is offline.".to_string()));
            return;
        };
        self.runtime.spawn(async move {
            match client.update_download_options(&id, &options).await {
                Ok(item) => {
                    let _ = tx.send(BridgeEvent::ItemUpserted(item));
                }
                Err(err) => {
                    let _ = tx.send(BridgeEvent::ActionError(format!(
                        "Could not update download options: {err}"
                    )));
                }
            }
        });
    }

    pub fn save_settings(&self, client: Option<DaemonClient>, settings: Settings, revision: u64) {
        let tx = self.tx.clone();
        let Some(client) = client else {
            let _ = tx.send(BridgeEvent::SettingsSaveFailed {
                revision,
                error: "Daemon is offline. Settings could not be saved.".to_string(),
            });
            return;
        };
        self.runtime.spawn(async move {
            match client.update_settings(&settings).await {
                Ok(saved) => {
                    let _ = tx.send(BridgeEvent::SettingsSaved {
                        revision,
                        settings: saved,
                    });
                }
                Err(err) => {
                    let _ = tx.send(BridgeEvent::SettingsSaveFailed {
                        revision,
                        error: format!("Could not save settings: {err}"),
                    });
                }
            }
        });
    }

    pub fn approve_pairing(&self, client: Option<DaemonClient>, request_id: String) {
        let tx = self.tx.clone();
        let Some(client) = client else {
            let _ = tx.send(BridgeEvent::ActionError("Daemon is offline.".to_string()));
            return;
        };
        self.runtime.spawn(async move {
            match client.approve_pairing(&request_id).await {
                Ok(()) => {
                    let _ = tx.send(BridgeEvent::PairingResolved {
                        request_id,
                        approved: true,
                    });
                }
                Err(err) => {
                    let _ = tx.send(BridgeEvent::ActionError(format!(
                        "Could not approve browser pairing: {err}"
                    )));
                }
            }
        });
    }

    pub fn deny_pairing(&self, client: Option<DaemonClient>, request_id: String) {
        let tx = self.tx.clone();
        let Some(client) = client else {
            let _ = tx.send(BridgeEvent::ActionError("Daemon is offline.".to_string()));
            return;
        };
        self.runtime.spawn(async move {
            match client.deny_pairing(&request_id).await {
                Ok(()) => {
                    let _ = tx.send(BridgeEvent::PairingResolved {
                        request_id,
                        approved: false,
                    });
                }
                Err(err) => {
                    let _ = tx.send(BridgeEvent::ActionError(format!(
                        "Could not deny browser pairing: {err}"
                    )));
                }
            }
        });
    }

    pub fn reset_extension_pairing(&self, client: Option<DaemonClient>) {
        let tx = self.tx.clone();
        let Some(client) = client else {
            let _ = tx.send(BridgeEvent::ActionError("Daemon is offline.".to_string()));
            return;
        };
        self.runtime.spawn(async move {
            match client.reset_extension_pairing().await {
                Ok(_) => {
                    let _ = tx.send(BridgeEvent::PairingReset);
                }
                Err(err) => {
                    let _ = tx.send(BridgeEvent::ActionError(format!(
                        "Could not reset browser pairing: {err}"
                    )));
                }
            }
        });
    }

    pub fn pause_download(&self, client: Option<DaemonClient>, id: String) {
        let tx = self.tx.clone();
        let Some(client) = client else {
            let _ = tx.send(BridgeEvent::ActionError("Daemon is offline.".to_string()));
            return;
        };
        self.runtime.spawn(async move {
            match client.pause_download(&id).await {
                Ok(item) => {
                    let _ = tx.send(BridgeEvent::ItemUpserted(item));
                }
                Err(err) => {
                    let _ = tx.send(BridgeEvent::ActionError(format!(
                        "Could not pause download: {err}"
                    )));
                }
            }
        });
    }

    pub fn resume_download(&self, client: Option<DaemonClient>, id: String) {
        let tx = self.tx.clone();
        let Some(client) = client else {
            let _ = tx.send(BridgeEvent::ActionError("Daemon is offline.".to_string()));
            return;
        };
        self.runtime.spawn(async move {
            match client.resume_download(&id).await {
                Ok(item) => {
                    let _ = tx.send(BridgeEvent::ItemUpserted(item));
                }
                Err(err) => {
                    let _ = tx.send(BridgeEvent::ActionError(format!(
                        "Could not resume download: {err}"
                    )));
                }
            }
        });
    }

    pub fn pause_all(&self, client: Option<DaemonClient>, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let Some(client) = client else {
            return;
        };
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            for id in ids {
                if let Ok(item) = client.pause_download(&id).await {
                    let _ = tx.send(BridgeEvent::ItemUpserted(item));
                }
            }
        });
    }

    pub fn resume_all(&self, client: Option<DaemonClient>, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let Some(client) = client else {
            return;
        };
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            for id in ids {
                if let Ok(item) = client.resume_download(&id).await {
                    let _ = tx.send(BridgeEvent::ItemUpserted(item));
                }
            }
        });
    }

    pub fn check_updates(&self, client: Option<DaemonClient>, force: bool) {
        let tx = self.tx.clone();
        let Some(client) = client else {
            if force {
                let _ = tx.send(BridgeEvent::UpdateCheckFinished {
                    manual: true,
                    result: Err("Daemon is offline.".to_string()),
                });
            }
            return;
        };
        self.runtime.spawn(async move {
            let result = client
                .check_updates(force)
                .await
                .map_err(|err| format!("Update check failed: {err}"));
            let _ = tx.send(BridgeEvent::UpdateCheckFinished {
                manual: force,
                result,
            });
        });
    }

    pub fn remove_download_with_options(
        &self,
        client: Option<DaemonClient>,
        id: String,
        delete_file: bool,
    ) {
        let tx = self.tx.clone();
        let Some(client) = client else {
            let _ = tx.send(BridgeEvent::ActionError("Daemon is offline.".to_string()));
            return;
        };
        self.runtime.spawn(async move {
            match client.cancel_download_with_options(&id, delete_file).await {
                Ok(_) => {
                    let _ = tx.send(BridgeEvent::ItemRemoved(id));
                }
                Err(err) => {
                    let _ = tx.send(BridgeEvent::ActionError(format!(
                        "Could not remove download: {err}"
                    )));
                }
            }
        });
    }
}

pub fn open_downloaded_file(dest_path: &Path) -> Result<(), String> {
    if !dest_path.is_file() || !is_safe_open_path(dest_path) {
        return Err(format!("File not found: {}", dest_path.display()));
    }
    spawn_system_open(dest_path, "file")
}

pub fn open_destination_folder(dest_path: &Path) -> Result<(), String> {
    let target = parent_folder(dest_path);
    if !is_safe_open_path(target) {
        return Err(format!("Folder not found: {}", target.display()));
    }
    spawn_system_open(target, "folder")
}

fn spawn_system_open(target: &Path, kind: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let root = std::env::var_os("SystemRoot")
            .or_else(|| std::env::var_os("WINDIR"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let explorer = root.join("explorer.exe");
        let text = target
            .to_str()
            .ok_or_else(|| format!("Path contains non-UTF-8 characters ({kind})."))?;
        if text.is_empty()
            || text.starts_with('/')
            || text.starts_with('-')
            || text.contains('"')
            || text.chars().any(char::is_control)
        {
            return Err(format!("Could not open {kind} safely."));
        }
        let trailing = text.bytes().rev().take_while(|&b| b == b'\\').count();
        let mut quoted = String::with_capacity(text.len() + trailing + 2);
        quoted.push('"');
        quoted.push_str(text);
        for _ in 0..trailing {
            quoted.push('\\');
        }
        quoted.push('"');
        Command::new(explorer)
            .raw_arg(quoted)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("Could not open {kind}: {err}"))?;
    }
    #[cfg(not(windows))]
    {
        Command::new("xdg-open")
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("Could not open {kind}: {err}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdownload_core::{DownloadOptions, ProgressFrame};

    fn make_item(id: &str, filename: &str, status: PersistedStatus, speed: u64) -> DownloadItem {
        DownloadItem {
            id: id.to_string(),
            url: format!("https://cdn.example.org/files/{filename}"),
            filename: filename.to_string(),
            dest_path: PathBuf::from(format!("/tmp/{filename}")),
            category: None,
            referer: None,
            resumable: true,
            temp_path: None,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
            status,
            downloaded_bytes: 512,
            total_bytes: Some(1024),
            speed_bps: speed,
            active_workers: 1,
            segments: Vec::new(),
            last_error: None,
            file_missing: false,
            options: DownloadOptions::default(),
            adaptive_concurrency_cap: None,
        }
    }

    fn test_endpoint() -> DaemonEndpoint {
        DaemonEndpoint {
            port: 17900,
            config_dir: PathBuf::from("/tmp/rustdownload-ui-test"),
            daemon_bin: None,
        }
    }

    #[test]
    fn file_type_counts_and_combined_filters_match_ui_common() {
        let mut state = BridgeState::new(test_endpoint());
        state.apply_event(BridgeEvent::Daemon(DaemonEvent::DownloadsLoaded(vec![
            make_item("1", "demo.mp4", PersistedStatus::Downloading, 4096),
            make_item("2", "album.flac", PersistedStatus::Paused, 0),
            make_item("3", "bundle.tar.gz", PersistedStatus::Completed, 0),
            make_item("4", "ubuntu.iso", PersistedStatus::Queued, 0),
            make_item("5", "setup.exe", PersistedStatus::Failed, 0),
            make_item("6", "spec.pdf", PersistedStatus::Completed, 0),
            make_item("7", "cover.png", PersistedStatus::Completed, 0),
        ])));

        let q = state.queue_counts();
        assert_eq!(q.all, 7);
        assert_eq!(q.active, 2);
        assert_eq!(q.paused, 1);
        assert_eq!(q.completed, 3);
        assert_eq!(q.failed, 1);

        let ft = state.file_type_counts();
        assert_eq!(ft.videos, 1);
        assert_eq!(ft.music, 1);
        assert_eq!(ft.archives, 1);
        assert_eq!(ft.programs, 2); // .iso + .exe
        assert_eq!(ft.documents, 1);
        assert_eq!(ft.other, 1);

        assert_eq!(
            state.filtered_ids(QueueFilter::Active, Some(FileTypeFilter::Videos), ""),
            vec!["1"]
        );
        assert_eq!(
            state.filtered_ids(QueueFilter::All, Some(FileTypeFilter::Programs), "ubu"),
            vec!["4"]
        );
        assert!(state
            .filtered_ids(QueueFilter::Completed, Some(FileTypeFilter::Videos), "")
            .is_empty());
        assert_eq!(state.downloading_and_queued_counts(), (1, 1));
        assert_eq!(state.aggregate_speed_bps(), 4096);
    }

    #[test]
    fn bridge_state_transitions_and_progress_updates_work_deterministically() {
        let mut state = BridgeState::new(test_endpoint());
        assert_eq!(state.connection, ConnectionState::Connecting);
        assert_eq!(state.connection.short_label(), "Daemon connecting");

        state.apply_event(BridgeEvent::Daemon(DaemonEvent::Connected));
        assert_eq!(state.connection, ConnectionState::Connected);
        assert_eq!(state.connection.short_label(), "Daemon connected");

        state.apply_event(BridgeEvent::ItemUpserted(make_item(
            "dl-1",
            "archive.zip",
            PersistedStatus::Downloading,
            1000,
        )));
        assert_eq!(state.model.len(), 1);

        // Progress for unknown download asks for a resync refresh.
        let effect = state.apply_event(BridgeEvent::Daemon(DaemonEvent::Progress(ProgressFrame {
            download_id: "dl-missing".to_string(),
            status: "downloading".to_string(),
            downloaded_bytes: 100,
            total_bytes: Some(1000),
            total_speed_bps: 500,
            eta_seconds: Some(2),
            segments: Vec::new(),
            last_error: None,
            file_missing: false,
            adaptive_concurrency_cap: None,
        })));
        assert!(effect.refresh_downloads);

        // Progress for existing download updates bytes and speed in place.
        let effect = state.apply_event(BridgeEvent::Daemon(DaemonEvent::Progress(ProgressFrame {
            download_id: "dl-1".to_string(),
            status: "downloading".to_string(),
            downloaded_bytes: 900,
            total_bytes: Some(1000),
            total_speed_bps: 8192,
            eta_seconds: Some(1),
            segments: Vec::new(),
            last_error: None,
            file_missing: false,
            adaptive_concurrency_cap: None,
        })));
        assert_eq!(effect, BridgeEffects::default());
        assert_eq!(state.aggregate_speed_bps(), 8192);

        state.apply_event(BridgeEvent::ItemRemoved("dl-1".to_string()));
        assert!(state.model.is_empty());

        state.apply_event(BridgeEvent::Daemon(DaemonEvent::Disconnected(
            "connection refused 127.0.0.1:7890".to_string(),
        )));
        assert!(matches!(state.connection, ConnectionState::Offline(_)));
        assert_eq!(state.connection.short_label(), "Daemon offline");
    }
}
