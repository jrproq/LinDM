use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lindm_client::{
    clamp_metric_column_width, matches_search, sanitize_disconnect_message, DownloadItem,
    DownloadTableModel, DownloadView, SortColumn, SortDirection, UiLayoutPrefs,
    DEFAULT_METRIC_COLUMN_WIDTHS, FILE_NAME_MIN_WIDTH, MAX_METRIC_COLUMN_WIDTHS,
    METRIC_COLUMN_COUNT, MIN_METRIC_COLUMN_WIDTHS, TABLE_COLUMN_COUNT, UI_LAYOUT_VERSION,
};
use lindm_core::config::{MAX_CONCURRENT_DOWNLOADS, MIN_CONCURRENT_DOWNLOADS};
use lindm_core::{
    PasswordStore, ProxyAuth, ProxyMode, ProxySettings, Settings, SpawnMode, MAX_CONNECTIONS,
    MIN_CONNECTIONS,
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
pub const MAIN_WINDOW_DEFAULT_HEIGHT: f32 = 540.0;
pub const MAIN_WINDOW_MIN_WIDTH: f32 = 768.0;
pub const MAIN_WINDOW_MIN_HEIGHT: f32 = 440.0;
pub const COMPLETION_WINDOW_MIN_WIDTH: f32 = 480.0;
pub const COMPLETION_WINDOW_MIN_HEIGHT: f32 = 235.0;

pub const PROGRESS_WINDOW_WIDTH: f32 = 540.0;
pub const PROGRESS_WINDOW_HEIGHT: f32 = 436.0;
pub const PROGRESS_WINDOW_MIN_WIDTH: f32 = 480.0;
pub const PROGRESS_WINDOW_MIN_HEIGHT: f32 = 420.0;
pub const PROGRESS_BODY_MARGIN: i8 = 14;
pub const PROGRESS_FOOTER_PAD_Y: i8 = 10;
pub const PROGRESS_BUTTON_MIN_H: f32 = 30.0;
pub const PROGRESS_GRID_ROWS: usize = 7;
pub const PROGRESS_GRID_URL_ROW_H: f32 = 30.0;
pub const PROGRESS_GRID_ROW_H: f32 = 28.0;
pub const PROGRESS_GRID_SPACING_Y: f32 = 6.0;
pub const PROGRESS_ITEM_SPACING_Y: f32 = 6.0;
pub const PROGRESS_SECTION_GAP_MAIN: f32 = 10.0;
pub const PROGRESS_SECTION_GAP_SEGMENTS: f32 = 8.0;
pub const PROGRESS_MAIN_BAR_H: f32 = 10.0;
pub const PROGRESS_SEGMENTS_LABEL_H: f32 = 18.0;
pub const PROGRESS_SEGMENTS_BAR_H: f32 = 14.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProgressWindowLayout {
    pub viewport_height: f32,
    pub footer_height: f32,
    pub footer_top: f32,
    pub segments_bar_bottom: f32,
    pub body_required_height: f32,
}

impl ProgressWindowLayout {
    pub fn compute(viewport_height: f32) -> Self {
        let footer_height = f32::from(PROGRESS_FOOTER_PAD_Y) * 2.0 + PROGRESS_BUTTON_MIN_H + 2.0;
        let footer_top = (viewport_height - footer_height).max(0.0);
        let non_url_rows = PROGRESS_GRID_ROWS.saturating_sub(1) as f32;
        let grid_height = PROGRESS_GRID_URL_ROW_H
            + non_url_rows * PROGRESS_GRID_ROW_H
            + non_url_rows * PROGRESS_GRID_SPACING_Y;
        let body_margin = f32::from(PROGRESS_BODY_MARGIN);
        let segments_bar_bottom = body_margin
            + grid_height
            + PROGRESS_SECTION_GAP_MAIN
            + PROGRESS_ITEM_SPACING_Y * 2.0
            + PROGRESS_MAIN_BAR_H
            + PROGRESS_SECTION_GAP_SEGMENTS
            + PROGRESS_ITEM_SPACING_Y * 2.0
            + PROGRESS_SEGMENTS_LABEL_H
            + PROGRESS_ITEM_SPACING_Y
            + PROGRESS_SEGMENTS_BAR_H;
        let body_required_height = segments_bar_bottom + body_margin;

        Self {
            viewport_height,
            footer_height,
            footer_top,
            segments_bar_bottom,
            body_required_height,
        }
    }

    pub fn fits_without_clipping(self) -> bool {
        self.body_required_height <= self.footer_top
            && self.footer_height >= PROGRESS_BUTTON_MIN_H + f32::from(PROGRESS_FOOTER_PAD_Y) * 2.0
    }
}

pub const TABLE_HEADER_HEIGHT: f32 = 30.0;
pub const TABLE_ROW_HEIGHT: f32 = 30.0;
pub const TABLE_CELL_PAD_X: f32 = 10.0;
pub const TABLE_DIVIDER_HIT_W: f32 = 8.0;
pub const TABLE_AUTO_FIT_PAD_X: f32 = 24.0;
pub const TABLE_METRIC_DEFAULTS: [f32; METRIC_COLUMN_COUNT] = DEFAULT_METRIC_COLUMN_WIDTHS;
pub const TABLE_METRIC_MINS: [f32; METRIC_COLUMN_COUNT] = MIN_METRIC_COLUMN_WIDTHS;
pub const TABLE_METRIC_MAXS: [f32; METRIC_COLUMN_COUNT] = MAX_METRIC_COLUMN_WIDTHS;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColumnSpan {
    pub x: f32,
    pub width: f32,
}

impl ColumnSpan {
    pub fn right(self) -> f32 {
        self.x + self.width
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TableColumnLayout {
    pub columns: [ColumnSpan; TABLE_COLUMN_COUNT],
}

impl TableColumnLayout {
    pub fn compute(available_width: f32, metric_widths: [f32; METRIC_COLUMN_COUNT]) -> Self {
        let mut clamped_metrics = [0.0_f32; METRIC_COLUMN_COUNT];
        for (idx, raw) in metric_widths.into_iter().enumerate() {
            clamped_metrics[idx] = clamp_metric_column_width(idx, raw);
        }
        let metric_sum: f32 = clamped_metrics.iter().sum();
        let min_metrics_sum: f32 = MIN_METRIC_COLUMN_WIDTHS.iter().sum();
        let total_mins = FILE_NAME_MIN_WIDTH + min_metrics_sum;

        let viewport_w = if available_width.is_finite() {
            available_width.max(0.0)
        } else {
            FILE_NAME_MIN_WIDTH + DEFAULT_METRIC_COLUMN_WIDTHS.iter().sum::<f32>()
        };

        let mut widths = [0.0_f32; TABLE_COLUMN_COUNT];
        if viewport_w >= FILE_NAME_MIN_WIDTH + metric_sum {
            for (idx, w) in clamped_metrics.into_iter().enumerate() {
                widths[idx + 1] = w;
            }
            widths[0] = viewport_w - metric_sum;
        } else if viewport_w >= total_mins {
            let slack = metric_sum - min_metrics_sum;
            let target_excess = viewport_w - total_mins;
            let ratio = if slack > 0.0 {
                (target_excess / slack).clamp(0.0, 1.0)
            } else {
                0.0
            };
            for idx in 0..METRIC_COLUMN_COUNT {
                widths[idx + 1] = MIN_METRIC_COLUMN_WIDTHS[idx]
                    + (clamped_metrics[idx] - MIN_METRIC_COLUMN_WIDTHS[idx]) * ratio;
            }
            let scaled_metrics: f32 = widths[1..].iter().sum();
            widths[0] = (viewport_w - scaled_metrics).max(0.0);
        } else {
            let scale = (viewport_w / total_mins).max(0.0);
            for idx in 0..METRIC_COLUMN_COUNT {
                widths[idx + 1] = MIN_METRIC_COLUMN_WIDTHS[idx] * scale;
            }
            let scaled_metrics: f32 = widths[1..].iter().sum();
            widths[0] = (viewport_w - scaled_metrics).max(0.0);
        }

        let mut columns = [ColumnSpan { x: 0.0, width: 0.0 }; TABLE_COLUMN_COUNT];
        let mut cursor_x = 0.0_f32;
        for (idx, width) in widths.into_iter().enumerate() {
            columns[idx] = ColumnSpan { x: cursor_x, width };
            cursor_x += width;
        }
        Self { columns }
    }

    pub fn span(self, col: SortColumn) -> ColumnSpan {
        self.columns[col.index()]
    }

    pub fn divider_x(self, divider_idx: usize) -> f32 {
        if divider_idx >= METRIC_COLUMN_COUNT {
            return 0.0;
        }
        self.columns[divider_idx].right()
    }

    pub fn total_width(self) -> f32 {
        self.columns[TABLE_COLUMN_COUNT - 1].right()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableViewState {
    pub metric_widths: [f32; METRIC_COLUMN_COUNT],
    pub dragging_divider: Option<usize>,
    pub visible_row_range: std::ops::Range<usize>,
}

impl Default for TableViewState {
    fn default() -> Self {
        Self {
            metric_widths: TABLE_METRIC_DEFAULTS,
            dragging_divider: None,
            visible_row_range: 0..0,
        }
    }
}

impl TableViewState {
    pub fn from_prefs(prefs: &UiLayoutPrefs) -> Self {
        let clamped = prefs.clamped();
        Self {
            metric_widths: clamped.metric_widths,
            dragging_divider: None,
            visible_row_range: 0..0,
        }
    }

    pub fn layout(&self, available_width: f32) -> TableColumnLayout {
        TableColumnLayout::compute(available_width, self.metric_widths)
    }

    pub fn drag_divider(&mut self, divider_idx: usize, delta_x: f32, viewport_width: f32) -> bool {
        if !delta_x.is_finite() || delta_x == 0.0 || !viewport_width.is_finite() {
            return false;
        }
        let mut next_widths = self.metric_widths;
        let mut clamped_sum = 0.0_f32;
        for (idx, w) in next_widths.iter_mut().enumerate() {
            *w = clamp_metric_column_width(idx, *w);
            clamped_sum += *w;
        }
        if viewport_width < FILE_NAME_MIN_WIDTH + clamped_sum {
            let rendered = TableColumnLayout::compute(viewport_width, next_widths);
            for idx in 0..METRIC_COLUMN_COUNT {
                next_widths[idx] = clamp_metric_column_width(idx, rendered.columns[idx + 1].width);
            }
        }

        let changed = if divider_idx == 0 {
            let old_size = next_widths[0];
            let other_metrics: f32 = next_widths[1..].iter().sum();
            let next_size = if delta_x > 0.0 {
                (old_size - delta_x).max(MIN_METRIC_COLUMN_WIDTHS[0])
            } else {
                let room_cap = (viewport_width - FILE_NAME_MIN_WIDTH - other_metrics).max(old_size);
                let upper = MAX_METRIC_COLUMN_WIDTHS[0].min(room_cap);
                (old_size - delta_x).min(upper)
            };
            if (next_size - old_size).abs() > f32::EPSILON {
                next_widths[0] = next_size;
                true
            } else {
                false
            }
        } else if divider_idx < METRIC_COLUMN_COUNT {
            let left = divider_idx - 1;
            let right = divider_idx;
            let old_left = next_widths[left];
            let old_right = next_widths[right];
            let max_pos = (MAX_METRIC_COLUMN_WIDTHS[left] - old_left)
                .min(old_right - MIN_METRIC_COLUMN_WIDTHS[right])
                .max(0.0);
            let max_neg = (old_left - MIN_METRIC_COLUMN_WIDTHS[left])
                .min(MAX_METRIC_COLUMN_WIDTHS[right] - old_right)
                .max(0.0);
            let applied = delta_x.clamp(-max_neg, max_pos);
            if applied.abs() > f32::EPSILON {
                next_widths[left] = old_left + applied;
                next_widths[right] = old_right - applied;
                true
            } else {
                false
            }
        } else {
            false
        };

        if changed {
            self.metric_widths = next_widths;
        }
        changed
    }

    pub fn set_metric_width(&mut self, metric_idx: usize, new_width: f32) {
        if !new_width.is_finite() {
            return;
        }
        if let Some(width) = self.metric_widths.get_mut(metric_idx) {
            *width = clamp_metric_column_width(metric_idx, new_width);
        }
    }

    pub fn reset_divider(&mut self, divider_idx: usize) -> bool {
        if divider_idx == 0 {
            self.metric_widths[0] = TABLE_METRIC_DEFAULTS[0];
            true
        } else if divider_idx < METRIC_COLUMN_COUNT {
            self.metric_widths[divider_idx - 1] = TABLE_METRIC_DEFAULTS[divider_idx - 1];
            self.metric_widths[divider_idx] = TABLE_METRIC_DEFAULTS[divider_idx];
            true
        } else {
            false
        }
    }

    pub fn reset_widths(&mut self) {
        self.metric_widths = TABLE_METRIC_DEFAULTS;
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

pub fn visible_selected_views<'a>(
    model: &'a DownloadTableModel,
    selection: &SelectionState,
    search_query: &str,
) -> Vec<&'a DownloadView> {
    let query_lower = search_query.trim().to_lowercase();
    model
        .iter()
        .filter(|v| selection.is_selected(&v.item.id) && matches_search(v, &query_lower))
        .collect()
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
