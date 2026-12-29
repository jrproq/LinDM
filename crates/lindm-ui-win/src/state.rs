use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lindm_client::{
    drag_divider_from_anchor, metric_widths_changed, reset_divider_metrics,
    sanitize_disconnect_message, DownloadItem, DownloadTableModel, DownloadView, SelectionSummary,
    SortColumn, SortDirection, UiLayoutPrefs, DEFAULT_METRIC_COLUMN_WIDTHS, METRIC_COLUMN_COUNT,
    MIN_METRIC_COLUMN_WIDTHS, UI_LAYOUT_VERSION,
};
pub use lindm_client::{
    matches_queue_and_search, ColumnSpan, QueueCounts, QueueFilter, TableColumnLayout,
};
use lindm_core::config::{MAX_CONCURRENT_DOWNLOADS, MIN_CONCURRENT_DOWNLOADS};
use lindm_core::{
    DownloadOptions, PasswordStore, PersistedStatus, ProxyAuth, ProxyMode, ProxySettings, Settings,
    SpawnMode, MAX_CONNECTIONS, MIN_CONNECTIONS,
};

use crate::instance::{is_instance_running, UI_INSTANCE_FILE};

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

pub fn should_tray_spawn_popup(enabled: bool, main_ui_open: bool) -> bool {
    enabled && !main_ui_open
}

pub fn should_standalone_progress_run(config_dir: &Path) -> bool {
    !is_instance_running(config_dir, UI_INSTANCE_FILE)
}

#[derive(Debug, Default, Clone)]
pub struct ProgressDispatchTracker {
    claimed_ids: HashSet<String>,
}

impl ProgressDispatchTracker {
    pub fn claim_once(&mut self, download_id: &str) -> bool {
        self.claimed_ids.insert(download_id.to_string())
    }

    pub fn claim_tray_spawn(
        &mut self,
        download_id: &str,
        enabled: bool,
        main_ui_open: bool,
    ) -> bool {
        if !should_tray_spawn_popup(enabled, main_ui_open) {
            return false;
        }
        self.claim_once(download_id)
    }

    pub fn release(&mut self, download_id: &str) {
        self.claimed_ids.remove(download_id);
    }

    pub fn retain_existing(&mut self, existing: &HashSet<String>) {
        self.claimed_ids.retain(|id| existing.contains(id));
    }

    pub fn is_claimed(&self, download_id: &str) -> bool {
        self.claimed_ids.contains(download_id)
    }
}

pub fn should_tray_spawn_progress_window(
    tracker: &mut ProgressDispatchTracker,
    config_dir: &Path,
    download_id: &str,
    enabled: bool,
) -> bool {
    let main_ui_open = is_instance_running(config_dir, UI_INSTANCE_FILE);
    tracker.claim_tray_spawn(download_id, enabled, main_ui_open)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConnectionState {
    #[default]
    Connecting,
    Connected,
    Disconnected(String),
}

pub const MAIN_WINDOW_DEFAULT_WIDTH: f32 = 980.0;
pub const MAIN_WINDOW_DEFAULT_HEIGHT: f32 = 560.0;
pub const MAIN_WINDOW_MIN_WIDTH: f32 = 768.0;
pub const MAIN_WINDOW_MIN_HEIGHT: f32 = 440.0;
pub const RAIL_EXPANDED_WIDTH: f32 = 224.0;
pub const RAIL_COMPACT_WIDTH: f32 = 56.0;
pub const NARROW_RAIL_BREAKPOINT: f32 = 780.0;
pub const TRANSFER_ROW_HEIGHT: f32 = 88.0;
pub const COMPLETION_WINDOW_MIN_WIDTH: f32 = 480.0;
pub const COMPLETION_WINDOW_MIN_HEIGHT: f32 = 235.0;

pub const PROGRESS_WINDOW_WIDTH: f32 = lindm_client::PROGRESS_WINDOW_DEFAULT_WIDTH as f32;
pub const PROGRESS_WINDOW_HEIGHT: f32 = lindm_client::PROGRESS_WINDOW_DEFAULT_HEIGHT as f32;
pub const PROGRESS_WINDOW_MIN_WIDTH: f32 = lindm_client::PROGRESS_WINDOW_MIN_WIDTH as f32;
pub const PROGRESS_WINDOW_MIN_HEIGHT: f32 = lindm_client::PROGRESS_WINDOW_MIN_HEIGHT as f32;
pub const PROGRESS_WINDOW_MAX_WIDTH: f32 = lindm_client::PROGRESS_WINDOW_MAX_WIDTH as f32;
pub const PROGRESS_WINDOW_MAX_HEIGHT: f32 = lindm_client::PROGRESS_WINDOW_MAX_HEIGHT as f32;
pub const PROGRESS_BODY_MARGIN: i8 = 22;
pub const PROGRESS_BODY_PAD_Y: i8 = 20;
pub const PROGRESS_FOOTER_PAD_Y: i8 = 12;
pub const PROGRESS_HEADER_H: f32 = 48.0;
pub const PROGRESS_BUTTON_MIN_H: f32 = 30.0;
pub const PROGRESS_IDENTITY_H: f32 = 54.0;
pub const PROGRESS_DIVIDER_BLOCK_H: f32 = 29.0;
pub const PROGRESS_METRICS_BLOCK_H: f32 = 70.0;
pub const PROGRESS_SECTION_GAP_MAIN: f32 = 16.0;
pub const PROGRESS_SECTION_GAP_SEGMENTS: f32 = 16.0;
pub const PROGRESS_MAIN_BAR_H: f32 = 12.0;
pub const PROGRESS_SEGMENTS_BLOCK_H: f32 = 34.0;
pub const PROGRESS_SEGMENTS_BAR_H: f32 = 10.0;

pub fn progress_window_default_size(monitor_size: Option<egui::Vec2>) -> egui::Vec2 {
    let workarea = monitor_size
        .filter(|s| s.x.is_finite() && s.y.is_finite() && s.x > 0.0 && s.y > 0.0)
        .map(|s| (s.x.round() as u32, s.y.round() as u32));
    let (w, h) = lindm_client::compute_progress_window_size(workarea);
    egui::vec2(w as f32, h as f32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProgressTab {
    #[default]
    Download,
    Options,
    Connections,
}

impl ProgressTab {
    pub const ALL: [Self; 3] = [Self::Download, Self::Options, Self::Connections];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Download => "Download",
            Self::Options => "Options",
            Self::Connections => "Connections",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProxyOverrideChoice {
    #[default]
    InheritGlobal,
    Direct,
    Http,
    Socks5,
}

impl ProxyOverrideChoice {
    pub const ALL: [Self; 4] = [Self::InheritGlobal, Self::Direct, Self::Http, Self::Socks5];

    pub const fn label(self) -> &'static str {
        match self {
            Self::InheritGlobal => "Inherit global",
            Self::Direct => "Direct (no proxy)",
            Self::Http => "HTTP proxy",
            Self::Socks5 => "SOCKS5 proxy",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProgressUiState {
    pub active_tab: ProgressTab,
    pub speed_limit_enabled: bool,
    pub speed_limit_kbps: u64,
    pub proxy_choice: ProxyOverrideChoice,
    pub proxy_host: String,
    pub proxy_port: u16,
    pub open_folder_on_complete: bool,
    pub options_dirty: bool,
    pub options_feedback: Option<(String, bool)>,
    pub use_global_connections: bool,
    pub max_connections: u8,
    pub connections_dirty: bool,
    pub connections_feedback: Option<(String, bool)>,
    pub saving_options: bool,
    pub initial_inner_size: Option<egui::Vec2>,
}

impl Default for ProgressUiState {
    fn default() -> Self {
        Self {
            active_tab: ProgressTab::Download,
            speed_limit_enabled: false,
            speed_limit_kbps: 0,
            proxy_choice: ProxyOverrideChoice::InheritGlobal,
            proxy_host: String::new(),
            proxy_port: 8080,
            open_folder_on_complete: false,
            options_dirty: false,
            options_feedback: None,
            use_global_connections: true,
            max_connections: lindm_core::config::DEFAULT_MAX_CONNECTIONS,
            connections_dirty: false,
            connections_feedback: None,
            saving_options: false,
            initial_inner_size: None,
        }
    }
}

impl ProgressUiState {
    pub fn sync_from_item(&mut self, options: &DownloadOptions, global_max_connections: u8) {
        if !self.options_dirty {
            self.speed_limit_enabled = options.bandwidth_limit_kbps.is_some();
            self.speed_limit_kbps = options.bandwidth_limit_kbps.unwrap_or(0);
            match &options.proxy {
                None => {
                    self.proxy_choice = ProxyOverrideChoice::InheritGlobal;
                    self.proxy_host.clear();
                    self.proxy_port = 8080;
                }
                Some(p) => match p.mode {
                    ProxyMode::None => {
                        self.proxy_choice = ProxyOverrideChoice::Direct;
                        self.proxy_host.clear();
                        self.proxy_port = 8080;
                    }
                    ProxyMode::Http => {
                        self.proxy_choice = ProxyOverrideChoice::Http;
                        self.proxy_host = p.host.clone();
                        self.proxy_port = p.port.max(1);
                    }
                    ProxyMode::Socks5 => {
                        self.proxy_choice = ProxyOverrideChoice::Socks5;
                        self.proxy_host = p.host.clone();
                        self.proxy_port = p.port.max(1);
                    }
                },
            }
            self.open_folder_on_complete = options.open_folder_on_complete;
        }
        if !self.connections_dirty {
            self.use_global_connections = options.max_connections.is_none();
            self.max_connections = options.max_connections.unwrap_or(global_max_connections);
        }
    }

    pub fn build_options_from_options_tab(
        &self,
        existing: &DownloadOptions,
    ) -> Result<DownloadOptions, String> {
        let bandwidth_limit_kbps = if self.speed_limit_enabled && self.speed_limit_kbps > 0 {
            Some(self.speed_limit_kbps)
        } else {
            None
        };
        let proxy = match self.proxy_choice {
            ProxyOverrideChoice::InheritGlobal => None,
            ProxyOverrideChoice::Direct => Some(ProxySettings {
                mode: ProxyMode::None,
                host: String::new(),
                port: 0,
                auth: None,
            }),
            ProxyOverrideChoice::Http => Some(ProxySettings {
                mode: ProxyMode::Http,
                host: self.proxy_host.trim().to_string(),
                port: self.proxy_port,
                auth: None,
            }),
            ProxyOverrideChoice::Socks5 => Some(ProxySettings {
                mode: ProxyMode::Socks5,
                host: self.proxy_host.trim().to_string(),
                port: self.proxy_port,
                auth: None,
            }),
        };
        let next = DownloadOptions {
            bandwidth_limit_kbps,
            max_connections: existing.max_connections,
            proxy,
            open_folder_on_complete: self.open_folder_on_complete,
        }
        .normalized();
        next.validate().map_err(|err| err.to_string())?;
        Ok(next)
    }

    pub fn build_options_from_connections_tab(
        &self,
        existing: &DownloadOptions,
    ) -> Result<DownloadOptions, String> {
        let mut next = existing.clone();
        next.max_connections = if self.use_global_connections {
            None
        } else {
            Some(self.max_connections.clamp(MIN_CONNECTIONS, MAX_CONNECTIONS))
        };
        let next = next.normalized();
        next.validate().map_err(|err| err.to_string())?;
        Ok(next)
    }
}

pub fn progress_viewport_builder(
    title: String,
    window_level: egui::WindowLevel,
    icon: Arc<egui::IconData>,
    monitor_size: Option<egui::Vec2>,
) -> egui::ViewportBuilder {
    let default_size = progress_window_default_size(monitor_size);
    egui::ViewportBuilder::default()
        .with_title(title)
        .with_inner_size(default_size)
        .with_min_inner_size([PROGRESS_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_MIN_HEIGHT])
        .with_max_inner_size([PROGRESS_WINDOW_MAX_WIDTH, PROGRESS_WINDOW_MAX_HEIGHT])
        .with_resizable(true)
        .with_minimize_button(true)
        .with_maximize_button(false)
        .with_close_button(true)
        .with_visible(true)
        .with_taskbar(true)
        .with_clamp_size_to_monitor_size(true)
        .with_window_level(window_level)
        .with_icon(icon)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProgressWindowLayout {
    pub viewport_height: f32,
    pub footer_height: f32,
    pub footer_top: f32,
    pub body_required_height: f32,
}

impl ProgressWindowLayout {
    pub fn compute(viewport_height: f32) -> Self {
        let footer_height = f32::from(PROGRESS_FOOTER_PAD_Y) * 2.0 + PROGRESS_BUTTON_MIN_H + 2.0;
        let footer_top = (viewport_height - footer_height).max(0.0);
        let body_pad_y = f32::from(PROGRESS_BODY_PAD_Y);
        let segments_bar_bottom = PROGRESS_HEADER_H
            + body_pad_y
            + PROGRESS_IDENTITY_H
            + PROGRESS_DIVIDER_BLOCK_H
            + PROGRESS_METRICS_BLOCK_H
            + PROGRESS_SECTION_GAP_MAIN
            + PROGRESS_MAIN_BAR_H
            + PROGRESS_SECTION_GAP_SEGMENTS
            + PROGRESS_SEGMENTS_BLOCK_H;
        let body_required_height = segments_bar_bottom + body_pad_y;

        Self {
            viewport_height,
            footer_height,
            footer_top,
            body_required_height,
        }
    }

    pub fn fits_without_clipping(self) -> bool {
        self.body_required_height <= self.footer_top
            && self.footer_height >= PROGRESS_BUTTON_MIN_H + f32::from(PROGRESS_FOOTER_PAD_Y) * 2.0
    }
}

pub const TABLE_HEADER_HEIGHT: f32 = 32.0;
pub const TABLE_ROW_HEIGHT: f32 = 34.0;
pub const TABLE_CELL_PAD_X: f32 = 10.0;
pub const TABLE_METRIC_DEFAULTS: [f32; METRIC_COLUMN_COUNT] = DEFAULT_METRIC_COLUMN_WIDTHS;
pub const TABLE_METRIC_MINS: [f32; METRIC_COLUMN_COUNT] = MIN_METRIC_COLUMN_WIDTHS;

#[derive(Debug, Clone, PartialEq)]
pub struct TableViewState {
    pub metric_widths: [f32; METRIC_COLUMN_COUNT],
    pub visible_row_range: std::ops::Range<usize>,
    pub search_active: bool,
    pub queue_filter: QueueFilter,
}

impl Default for TableViewState {
    fn default() -> Self {
        Self {
            metric_widths: TABLE_METRIC_DEFAULTS,
            visible_row_range: 0..0,
            search_active: false,
            queue_filter: QueueFilter::All,
        }
    }
}

impl TableViewState {
    pub fn from_prefs(prefs: &UiLayoutPrefs) -> Self {
        let clamped = prefs.clamped();
        Self {
            metric_widths: clamped.metric_widths,
            visible_row_range: 0..0,
            search_active: false,
            queue_filter: QueueFilter::All,
        }
    }

    pub fn layout(&self, available_width: f32) -> TableColumnLayout {
        TableColumnLayout::compute(available_width, self.metric_widths)
    }

    pub fn drag_divider(&mut self, divider_idx: usize, delta_x: f32, viewport_width: f32) -> bool {
        let Some(next) =
            drag_divider_from_anchor(self.metric_widths, divider_idx, delta_x, viewport_width)
        else {
            return false;
        };
        let changed = metric_widths_changed(self.metric_widths, next);
        if changed {
            self.metric_widths = next;
        }
        changed
    }

    pub fn reset_divider(&mut self, divider_idx: usize) -> bool {
        reset_divider_metrics(&mut self.metric_widths, divider_idx)
    }

    pub fn to_prefs(
        &self,
        sort_column: SortColumn,
        sort_direction: SortDirection,
    ) -> UiLayoutPrefs {
        UiLayoutPrefs {
            version: UI_LAYOUT_VERSION,
            metric_widths: self.metric_widths,
            sort_column,
            sort_direction,
        }
        .clamped()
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

    pub fn is_preferences_default(&self, theme: crate::theme::ThemePreference) -> bool {
        let defaults = Settings::default();
        theme == crate::theme::ThemePreference::default()
            && Path::new(self.download_dir.trim()) == defaults.general.download_dir
            && Path::new(self.temp_dir.trim()) == defaults.general.temp_dir
            && self.create_category_folders == defaults.general.create_category_folders
            && self.preserve_server_mtime == defaults.general.preserve_server_mtime
            && self.max_connections == defaults.general.max_connections
            && self.max_concurrent_downloads == defaults.general.max_concurrent_downloads
            && self.spawn_mode == defaults.general.spawn_mode
            && self.bandwidth_limit_kbps == defaults.general.bandwidth_limit_kbps
            && self.default_ua.trim() == defaults.general.default_ua
            && self.force_default_ua == defaults.general.force_default_ua
            && self.autostart == defaults.general.autostart
            && self.close_to_tray == defaults.general.close_to_tray
            && self.show_progress_window == defaults.general.show_progress_window
            && self.show_completion_dialog == defaults.general.show_completion_dialog
            && self.check_updates_on_startup == defaults.general.check_updates_on_startup
            && self.proxy_mode == defaults.proxy.mode
            && self.proxy_host.trim() == defaults.proxy.host
            && self.proxy_port == defaults.proxy.port
            && !self.proxy_use_auth
            && self.proxy_username.is_empty()
            && self.proxy_password.is_empty()
    }

    /// Resets user-configurable General and Proxy preferences to `Settings::default()`.
    /// Preserves saved site logins (`passwords`) and never touches daemon/extension auth tokens.
    pub fn reset_preferences_to_defaults(&mut self) -> bool {
        let defaults = Settings::default();
        let mut next = Self::from_settings(&defaults);
        next.passwords = self.passwords.clone();
        next.new_cred_domain = self.new_cred_domain.clone();
        next.new_cred_username = self.new_cred_username.clone();
        next.new_cred_password = self.new_cred_password.clone();
        let changed = *self != next;
        *self = next;
        changed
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

    pub fn has_saveable_change_since(&self, previous: &Self) -> bool {
        let mut curr = self.clone();
        let mut prev = previous.clone();
        let _ = curr.add_credential();
        let _ = prev.add_credential();
        curr.new_cred_domain.clear();
        curr.new_cred_username.clear();
        curr.new_cred_password.clear();
        prev.new_cred_domain.clear();
        prev.new_cred_username.clear();
        prev.new_cred_password.clear();
        curr != prev
    }

    pub fn apply_to(&self, base: &Settings) -> Result<Settings, String> {
        let mut committed = self.clone();
        let _ = committed.add_credential();
        let mut next = base.clone();
        next.general.download_dir = PathBuf::from(committed.download_dir.trim());
        next.general.temp_dir = PathBuf::from(committed.temp_dir.trim());
        next.general.create_category_folders = committed.create_category_folders;
        next.general.preserve_server_mtime = committed.preserve_server_mtime;
        next.general.max_connections = committed
            .max_connections
            .clamp(MIN_CONNECTIONS, MAX_CONNECTIONS);
        next.general.max_concurrent_downloads = committed
            .max_concurrent_downloads
            .clamp(MIN_CONCURRENT_DOWNLOADS, MAX_CONCURRENT_DOWNLOADS);
        next.general.spawn_mode = committed.spawn_mode;
        next.general.bandwidth_limit_kbps = committed.bandwidth_limit_kbps;
        next.general.default_ua = committed.default_ua.trim().to_string();
        next.general.force_default_ua = committed.force_default_ua;
        next.general.autostart = committed.autostart;
        next.general.close_to_tray = committed.close_to_tray;
        next.general.show_progress_window = committed.show_progress_window;
        next.general.show_completion_dialog = committed.show_completion_dialog;
        next.general.check_updates_on_startup = committed.check_updates_on_startup;

        let auth = if committed.proxy_mode != ProxyMode::None && committed.proxy_use_auth {
            Some(ProxyAuth {
                username: committed.proxy_username.clone(),
                password: committed.proxy_password.clone(),
            })
        } else {
            None
        };
        next.proxy = ProxySettings {
            mode: committed.proxy_mode,
            host: committed.proxy_host.trim().to_string(),
            port: committed.proxy_port,
            auth,
        };
        next.passwords = committed.passwords;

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

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.selected.iter().map(String::as_str)
    }

    pub fn ids_in_order(&self, visible_order: &[String]) -> Vec<String> {
        visible_order
            .iter()
            .filter(|id| self.selected.contains(id.as_str()))
            .cloned()
            .collect()
    }

    pub fn primary_selected(&self, visible_order: &[String]) -> Option<String> {
        if let Some(anchor) = &self.anchor {
            if self.selected.contains(anchor) && visible_order.iter().any(|id| id == anchor) {
                return Some(anchor.clone());
            }
        }
        visible_order
            .iter()
            .find(|id| self.selected.contains(id.as_str()))
            .cloned()
    }

    pub fn move_selection(&mut self, visible_order: &[String], delta: isize) -> Option<String> {
        if visible_order.is_empty() {
            return None;
        }
        let current_idx = self
            .primary_selected(visible_order)
            .and_then(|id| visible_order.iter().position(|item| item == &id));
        let next_idx = match current_idx {
            Some(idx) => {
                let target = idx as isize + delta;
                target.clamp(0, (visible_order.len() - 1) as isize) as usize
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    visible_order.len() - 1
                }
            }
        };
        let next_id = visible_order[next_idx].clone();
        self.select_single(&next_id);
        Some(next_id)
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

pub const STATUS_TOAST_TTL: Duration = Duration::from_secs(4);

#[derive(Debug, Default, Clone)]
pub struct StatusToast {
    message: Option<String>,
    expires_at: Option<Instant>,
}

impl StatusToast {
    pub fn set_transient(&mut self, message: impl Into<String>, now: Instant) {
        self.message = Some(message.into());
        self.expires_at = Some(now + STATUS_TOAST_TTL);
    }

    pub fn set_sticky(&mut self, message: impl Into<String>) {
        self.message = Some(message.into());
        self.expires_at = None;
    }

    pub fn clear(&mut self) {
        self.message = None;
        self.expires_at = None;
    }

    pub fn prune(&mut self, now: Instant) -> Option<Duration> {
        let exp = self.expires_at?;
        if now >= exp {
            self.clear();
            None
        } else {
            Some(exp.saturating_duration_since(now))
        }
    }

    pub fn text(&self) -> &str {
        self.message.as_deref().unwrap_or("")
    }
}

#[derive(Debug, Default, Clone)]
pub struct AddUrlModalState {
    pub open: bool,
    pub focus_url: bool,
    pub url: String,
    pub filename: String,
    pub referer: String,
    pub checksum: String,
    pub error: Option<String>,
    pub submitting: bool,
}

pub fn visible_selected_views_for_filter<'a>(
    model: &'a DownloadTableModel,
    selection: &SelectionState,
    filter: QueueFilter,
    search_query: &str,
) -> Vec<&'a DownloadView> {
    if selection.is_empty() {
        return Vec::new();
    }
    let query_lower = search_query.trim().to_lowercase();
    model
        .iter()
        .filter(|v| {
            selection.is_selected(&v.item.id) && matches_queue_and_search(v, filter, &query_lower)
        })
        .collect()
}

pub fn visible_selected_views<'a>(
    model: &'a DownloadTableModel,
    selection: &SelectionState,
    search_query: &str,
) -> Vec<&'a DownloadView> {
    visible_selected_views_for_filter(model, selection, QueueFilter::All, search_query)
}

fn accumulate_selection_summary(summary: &mut SelectionSummary, view: &DownloadView) {
    summary.total += 1;
    match view.item.status {
        PersistedStatus::Downloading | PersistedStatus::Queued => summary.pausable += 1,
        PersistedStatus::Paused | PersistedStatus::Failed => summary.resumable += 1,
        PersistedStatus::Completed => {
            summary.completed += 1;
            if !view.item.file_missing {
                summary.completed_present += 1;
            }
        }
    }
}

pub fn summarize_visible_selection(
    model: &DownloadTableModel,
    cached_visible_ids: &[String],
    selection: &SelectionState,
    search_query: &str,
) -> SelectionSummary {
    summarize_visible_selection_for_filter(
        model,
        cached_visible_ids,
        selection,
        QueueFilter::All,
        search_query,
    )
}

pub fn summarize_visible_selection_for_filter(
    model: &DownloadTableModel,
    cached_visible_ids: &[String],
    selection: &SelectionState,
    filter: QueueFilter,
    search_query: &str,
) -> SelectionSummary {
    if selection.is_empty() || cached_visible_ids.is_empty() {
        return SelectionSummary::default();
    }
    let mut s = SelectionSummary::default();
    let trimmed = search_query.trim();
    if trimmed.is_empty() && filter == QueueFilter::All {
        for id in selection.iter() {
            if let Some(v) = model.get(id) {
                accumulate_selection_summary(&mut s, v);
            }
        }
    } else if selection.len() < cached_visible_ids.len() {
        let query_lower = trimmed.to_lowercase();
        for id in selection.iter() {
            if let Some(v) = model.get(id) {
                if matches_queue_and_search(v, filter, &query_lower) {
                    accumulate_selection_summary(&mut s, v);
                }
            }
        }
    } else {
        for id in cached_visible_ids {
            if selection.is_selected(id) {
                if let Some(v) = model.get(id) {
                    accumulate_selection_summary(&mut s, v);
                }
            }
        }
    }
    s.single_openable = s.total == 1 && s.completed_present == 1;
    s.single_redownloadable = s.total == 1 && s.completed == 1;
    s
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscapeTarget {
    QuitModal,
    PropertiesModal,
    CompletionPopup,
    RemoveModal,
    AddModal,
    SearchBar,
    Settings,
    None,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct EscapeContext {
    pub any_popup_open: bool,
    pub confirm_quit_active: bool,
    pub properties_open: bool,
    pub completion_open: bool,
    pub remove_open: bool,
    pub add_open: bool,
    pub search_open: bool,
    pub show_settings: bool,
}

// Matches reverse modal paint order in app/modals.rs so Escape dismisses the topmost overlay.
pub const fn resolve_escape_target(ctx: EscapeContext) -> EscapeTarget {
    if ctx.any_popup_open {
        return EscapeTarget::None;
    }
    if ctx.confirm_quit_active {
        EscapeTarget::QuitModal
    } else if ctx.properties_open {
        EscapeTarget::PropertiesModal
    } else if ctx.completion_open {
        EscapeTarget::CompletionPopup
    } else if ctx.remove_open {
        EscapeTarget::RemoveModal
    } else if ctx.add_open {
        EscapeTarget::AddModal
    } else if ctx.search_open {
        EscapeTarget::SearchBar
    } else if ctx.show_settings {
        EscapeTarget::Settings
    } else {
        EscapeTarget::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateDownloadSource {
    AddModal,
    Redownload,
}

pub fn apply_create_download_to_add_modal(
    add_modal: &mut AddUrlModalState,
    source: CreateDownloadSource,
    result: Result<(), String>,
) {
    if source != CreateDownloadSource::AddModal {
        return;
    }
    add_modal.submitting = false;
    match result {
        Ok(()) => *add_modal = AddUrlModalState::default(),
        Err(err) => add_modal.error = Some(err),
    }
}

pub fn reset_on_disconnect(
    daemon_version: &mut Option<String>,
    settings_loading: &mut bool,
    connection_state: &mut ConnectionState,
    reason: &str,
) {
    *daemon_version = None;
    *settings_loading = false;
    *connection_state = ConnectionState::Disconnected(sanitize_disconnect_message(reason));
}

pub fn should_cancel_standalone_close(http_in_flight: bool, close_requested: bool) -> bool {
    http_in_flight && close_requested
}

pub fn resolve_context_batch_ids(
    model: &DownloadTableModel,
    selection: &mut SelectionState,
    visible_ids: &[String],
    clicked_ids: &[String],
    predicate: fn(lindm_core::PersistedStatus) -> bool,
) -> Vec<String> {
    if let Some(first) = clicked_ids.first() {
        if !selection.is_selected(first) {
            selection.select_single(first);
        }
    }
    let selected_ids = selection.ids_in_order(visible_ids);
    let source = if selected_ids.is_empty() {
        clicked_ids
    } else {
        selected_ids.as_slice()
    };
    source
        .iter()
        .filter(|id| model.get(id).is_some_and(|v| predicate(v.item.status)))
        .cloned()
        .collect()
}
