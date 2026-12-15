use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use lindm_client::{format_bytes, DownloadItem, DownloadView, PairingRequest};
use lindm_core::config::{MAX_CONCURRENT_DOWNLOADS, MIN_CONCURRENT_DOWNLOADS};
use lindm_core::{
    PasswordStore, PersistedStatus, ProxyAuth, ProxyMode, ProxySettings, Settings, SpawnMode,
    MAX_CONNECTIONS, MIN_CONNECTIONS,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    ExitUiOnly,
    ConfirmActiveDownloads,
    ShutdownAll,
}

pub fn decide_close_action(close_to_tray: bool, active_downloads: usize) -> CloseAction {
    if close_to_tray {
        CloseAction::ExitUiOnly
    } else if active_downloads > 0 {
        CloseAction::ConfirmActiveDownloads
    } else {
        CloseAction::ShutdownAll
    }
}

pub fn should_tray_spawn_completion(show_completion_dialog: bool, main_ui_open: bool) -> bool {
    show_completion_dialog && !main_ui_open
}

pub fn should_tray_spawn_progress(show_progress_window: bool, main_ui_open: bool) -> bool {
    show_progress_window && !main_ui_open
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

pub const TABLE_PAD_X: f32 = 12.0;
pub const TABLE_COL_GAP: f32 = 8.0;
pub const TABLE_NAME_MIN_W: f32 = 180.0;
pub const TABLE_SIZE_W: f32 = 132.0;
pub const TABLE_PROGRESS_W: f32 = 176.0;
pub const TABLE_SPEED_W: f32 = 92.0;
pub const TABLE_ETA_W: f32 = 68.0;
pub const TABLE_CONNS_W: f32 = 50.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColumnSpan {
    pub x: f32,
    pub width: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TableColumnLayout {
    pub filename: ColumnSpan,
    pub size: ColumnSpan,
    pub progress: ColumnSpan,
    pub speed: ColumnSpan,
    pub eta: ColumnSpan,
    pub conns: ColumnSpan,
}

impl TableColumnLayout {
    pub fn compute(inner_width: f32) -> Self {
        let fixed_w = TABLE_SIZE_W
            + TABLE_PROGRESS_W
            + TABLE_SPEED_W
            + TABLE_ETA_W
            + TABLE_CONNS_W
            + TABLE_COL_GAP * 5.0;
        let name_w = (inner_width - fixed_w).max(TABLE_NAME_MIN_W);

        let filename = ColumnSpan {
            x: 0.0,
            width: name_w,
        };
        let size = ColumnSpan {
            x: filename.x + filename.width + TABLE_COL_GAP,
            width: TABLE_SIZE_W,
        };
        let progress = ColumnSpan {
            x: size.x + size.width + TABLE_COL_GAP,
            width: TABLE_PROGRESS_W,
        };
        let speed = ColumnSpan {
            x: progress.x + progress.width + TABLE_COL_GAP,
            width: TABLE_SPEED_W,
        };
        let eta = ColumnSpan {
            x: speed.x + speed.width + TABLE_COL_GAP,
            width: TABLE_ETA_W,
        };
        let conns = ColumnSpan {
            x: eta.x + eta.width + TABLE_COL_GAP,
            width: TABLE_CONNS_W,
        };

        Self {
            filename,
            size,
            progress,
            speed,
            eta,
            conns,
        }
    }

    pub fn total_width(self) -> f32 {
        self.conns.x + self.conns.width
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaiseAction {
    RaiseTopmost,
    RestoreNormal,
    Done,
}

// Pulses AlwaysOnTop briefly so Windows raises the window over a foreground browser
// without leaving it permanently pinned on top.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RaisePulse {
    remaining_topmost_frames: u8,
    needs_restore: bool,
}

impl RaisePulse {
    pub const fn start() -> Self {
        Self {
            remaining_topmost_frames: 2,
            needs_restore: true,
        }
    }

    pub fn step(&mut self) -> RaiseAction {
        if self.remaining_topmost_frames > 0 {
            self.remaining_topmost_frames -= 1;
            RaiseAction::RaiseTopmost
        } else if self.needs_restore {
            self.needs_restore = false;
            RaiseAction::RestoreNormal
        } else {
            RaiseAction::Done
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterTab {
    #[default]
    All,
    Active,
    Paused,
    Completed,
}

impl FilterTab {
    pub fn matches(self, status: PersistedStatus) -> bool {
        match self {
            Self::All => true,
            Self::Active => matches!(
                status,
                PersistedStatus::Downloading | PersistedStatus::Queued
            ),
            Self::Paused => matches!(status, PersistedStatus::Paused | PersistedStatus::Failed),
            Self::Completed => status == PersistedStatus::Completed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Proxy,
    Passwords,
    About,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsDraft {
    pub download_dir: String,
    pub temp_dir: String,
    pub create_category_folders: bool,
    pub preserve_server_mtime: bool,
    pub max_connections: u8,
    pub max_concurrent_downloads: u8,
    pub spawn_mode: SpawnMode,
    pub bandwidth_limit_kbps: u64,
    pub default_ua: String,
    pub force_default_ua: bool,
    pub autostart: bool,
    pub close_to_tray: bool,
    pub show_progress_window: bool,
    pub show_completion_dialog: bool,
    pub check_updates_on_startup: bool,
    pub proxy_mode: ProxyMode,
    pub proxy_host: String,
    pub proxy_port: u16,
    pub proxy_use_auth: bool,
    pub proxy_username: String,
    pub proxy_password: String,
    pub passwords: PasswordStore,
    pub new_cred_domain: String,
    pub new_cred_username: String,
    pub new_cred_password: String,
}

impl SettingsDraft {
    pub fn from_settings(settings: &Settings) -> Self {
        let (proxy_use_auth, proxy_username, proxy_password) = match &settings.proxy.auth {
            Some(auth) => (true, auth.username.clone(), auth.password.clone()),
            None => (false, String::new(), String::new()),
        };
        Self {
            download_dir: settings.general.download_dir.to_string_lossy().into_owned(),
            temp_dir: settings.general.temp_dir.to_string_lossy().into_owned(),
            create_category_folders: settings.general.create_category_folders,
            preserve_server_mtime: settings.general.preserve_server_mtime,
            max_connections: settings.general.max_connections,
            max_concurrent_downloads: settings.general.max_concurrent_downloads,
            spawn_mode: settings.general.spawn_mode,
            bandwidth_limit_kbps: settings.general.bandwidth_limit_kbps,
            default_ua: settings.general.default_ua.clone(),
            force_default_ua: settings.general.force_default_ua,
            autostart: settings.general.autostart,
            close_to_tray: settings.general.close_to_tray,
            show_progress_window: settings.general.show_progress_window,
            show_completion_dialog: settings.general.show_completion_dialog,
            check_updates_on_startup: settings.general.check_updates_on_startup,
            proxy_mode: settings.proxy.mode,
            proxy_host: settings.proxy.host.clone(),
            proxy_port: settings.proxy.port,
            proxy_use_auth,
            proxy_username,
            proxy_password,
            passwords: settings.passwords.clone(),
            new_cred_domain: String::new(),
            new_cred_username: String::new(),
            new_cred_password: String::new(),
        }
    }

    pub fn add_credential(&mut self) -> bool {
        let domain = self.new_cred_domain.trim().to_string();
        if domain.is_empty() {
            return false;
        }
        let user = self.new_cred_username.clone();
        let pass = self.new_cred_password.clone();
        self.passwords.upsert(domain, user, pass);
        self.new_cred_domain.clear();
        self.new_cred_username.clear();
        self.new_cred_password.clear();
        true
    }

    pub fn remove_credential(&mut self, domain: &str) -> bool {
        self.passwords.remove(domain)
    }

    pub fn apply_to(&self, base: &Settings) -> Result<Settings, String> {
        let mut next = base.clone();
        next.general.download_dir = PathBuf::from(self.download_dir.trim());
        next.general.temp_dir = PathBuf::from(self.temp_dir.trim());
        next.general.create_category_folders = self.create_category_folders;
        next.general.preserve_server_mtime = self.preserve_server_mtime;
        next.general.max_connections = self.max_connections.clamp(MIN_CONNECTIONS, MAX_CONNECTIONS);
        next.general.max_concurrent_downloads = self
            .max_concurrent_downloads
            .clamp(MIN_CONCURRENT_DOWNLOADS, MAX_CONCURRENT_DOWNLOADS);
        next.general.spawn_mode = self.spawn_mode;
        next.general.bandwidth_limit_kbps = self.bandwidth_limit_kbps;
        next.general.default_ua = self.default_ua.trim().to_string();
        next.general.force_default_ua = self.force_default_ua;
        next.general.autostart = self.autostart;
        next.general.close_to_tray = self.close_to_tray;
        next.general.show_progress_window = self.show_progress_window;
        next.general.show_completion_dialog = self.show_completion_dialog;
        next.general.check_updates_on_startup = self.check_updates_on_startup;

        let auth = if self.proxy_mode != ProxyMode::None && self.proxy_use_auth {
            Some(ProxyAuth {
                username: self.proxy_username.clone(),
                password: self.proxy_password.clone(),
            })
        } else {
            None
        };
        next.proxy = ProxySettings {
            mode: self.proxy_mode,
            host: self.proxy_host.trim().to_string(),
            port: self.proxy_port,
            auth,
        };
        next.passwords = self.passwords.clone();

        next.validate().map_err(|err| err.to_string())?;
        Ok(next)
    }
}

#[derive(Debug, Default, Clone)]
pub struct SelectionState {
    selected: HashSet<String>,
    anchor: Option<String>,
}

impl SelectionState {
    pub fn click_row(&mut self, id: &str, visible_order: &[String], ctrl: bool, shift: bool) {
        if shift {
            if let Some(anchor_id) = &self.anchor {
                let start = visible_order.iter().position(|item| item == anchor_id);
                let end = visible_order.iter().position(|item| item == id);
                if let (Some(a), Some(b)) = (start, end) {
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    if !ctrl {
                        self.selected.clear();
                    }
                    for item in &visible_order[lo..=hi] {
                        self.selected.insert(item.clone());
                    }
                    return;
                }
            }
        }
        if ctrl {
            if !self.selected.remove(id) {
                self.selected.insert(id.to_string());
                self.anchor = Some(id.to_string());
            }
        } else {
            self.selected.clear();
            self.selected.insert(id.to_string());
            self.anchor = Some(id.to_string());
        }
    }

    pub fn select_single(&mut self, id: &str) {
        self.selected.clear();
        self.selected.insert(id.to_string());
        self.anchor = Some(id.to_string());
    }

    pub fn select_all(&mut self, visible_order: &[String]) {
        self.selected.clear();
        for id in visible_order {
            self.selected.insert(id.clone());
        }
        self.anchor = visible_order.first().cloned();
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    pub fn retain_existing(&mut self, existing: &HashSet<String>) {
        self.selected.retain(|id| existing.contains(id));
        if let Some(anchor) = &self.anchor {
            if !existing.contains(anchor) {
                self.anchor = None;
            }
        }
    }

    pub fn is_selected(&self, id: &str) -> bool {
        self.selected.contains(id)
    }

    pub fn len(&self) -> usize {
        self.selected.len()
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn ids_in_order(&self, visible_order: &[String]) -> Vec<String> {
        visible_order
            .iter()
            .filter(|id| self.selected.contains(id.as_str()))
            .cloned()
            .collect()
    }
}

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

pub fn should_delete_file_for(
    id: &str,
    delete_disk: bool,
    completed_snapshot: &HashSet<String>,
) -> bool {
    delete_disk && completed_snapshot.contains(id)
}

pub fn matches_search(view: &DownloadView, query_lower: &str) -> bool {
    query_lower.is_empty()
        || view.item.filename.to_lowercase().contains(query_lower)
        || view.item.url.to_lowercase().contains(query_lower)
}

pub fn count_label(base: &str, count: usize, total: usize) -> String {
    if total > 1 && count > 0 {
        format!("{base} ({count})")
    } else {
        base.to_string()
    }
}

pub fn format_batch_status(verb: &str, ok: usize, failed: usize, suffix: &str) -> String {
    let noun = if ok == 1 { "download" } else { "downloads" };
    match (ok, failed) {
        (0, f) => format!("{verb} failed ({f} failed)"),
        (n, 0) => format!("{verb} {n} {noun}{suffix}"),
        (n, f) => format!("{verb} {n} {noun}{suffix} ({f} failed)"),
    }
}

pub fn format_speed_clean(bps: u64) -> String {
    if bps == 0 {
        "-".to_string()
    } else {
        format!("{}/s", format_bytes(bps))
    }
}

pub fn format_eta_clean(eta_seconds: Option<u64>) -> String {
    let Some(secs) = eta_seconds else {
        return "-".to_string();
    };
    if secs >= 3600 {
        format!(
            "{:02}:{:02}:{:02}",
            secs / 3600,
            (secs % 3600) / 60,
            secs % 60
        )
    } else if secs >= 60 {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

pub fn format_conns(view: &DownloadView) -> String {
    let active = view.active_connections();
    let total = view.item.segments.len();
    if total > 0 {
        format!("{active}/{total}")
    } else if active > 0 {
        format!("{active}/{active}")
    } else {
        "-".to_string()
    }
}

pub fn format_pairing_label_clean(req: &PairingRequest) -> String {
    if req.origin.is_empty() {
        format!("Connect {} | Code:", req.client_name)
    } else {
        format!("Connect {} ({}) | Code:", req.client_name, req.origin)
    }
}

pub struct AtomicFlagGuard {
    flag: Arc<AtomicBool>,
}

impl AtomicFlagGuard {
    pub fn try_acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self {
                flag: Arc::clone(flag),
            })
    }
}

impl Drop for AtomicFlagGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

pub fn completion_dialog_subtitle(item: &DownloadItem) -> String {
    let size = item
        .total_bytes
        .or(Some(item.downloaded_bytes))
        .map(format_bytes)
        .unwrap_or_else(|| "Unknown size".to_string());
    format!("{size} | Saved to {}", item.dest_path.display())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertiesDraft {
    pub download_id: String,
    pub url: String,
    pub original_url: String,
    pub saving: bool,
    pub error: Option<String>,
}

impl PropertiesDraft {
    pub fn from_item(item: &DownloadItem) -> Self {
        Self {
            download_id: item.id.clone(),
            url: item.url.clone(),
            original_url: item.url.clone(),
            saving: false,
            error: None,
        }
    }

    pub fn is_url_dirty(&self) -> bool {
        self.url.trim() != self.original_url.trim()
    }

    pub fn validate_url(&self) -> Result<(), String> {
        lindm_core::validate_download_url(self.url.trim()).map_err(|err| err.to_string())
    }
}
