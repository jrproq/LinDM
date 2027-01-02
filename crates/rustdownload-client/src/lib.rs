use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use futures_util::StreamExt;
use reqwest::header::{HeaderValue, AUTHORIZATION};
use reqwest::Method;
use rustdownload_core::api::CancelDownloadRequest;
use rustdownload_core::{
    validate_download_url, CancelResponse, ErrorBody, HealthResponse, PairDecisionResponse,
    PairingOverviewResponse, PairingRequestedEvent, PendingPairingItem, PersistedStatus, Settings,
    UpdateDownloadUrlRequest,
};
pub use rustdownload_core::{
    CreateDownloadRequest, DownloadItem, DownloadOptions, ProgressFrame, UpdateCheckResponse,
    AUTH_TOKEN_FILENAME, DEFAULT_PORT, EXTENSION_TOKEN_FILENAME,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

pub mod ui_common;
pub use ui_common::*;

pub const DAEMON_HOST: &str = "127.0.0.1";

pub const DEFAULT_DAEMON_PORT: u16 = DEFAULT_PORT;

const SPAWN_WAIT_TIMEOUT: Duration = Duration::from_secs(6);
const SPAWN_POLL_INTERVAL: Duration = Duration::from_millis(80);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const HEALTH_TIMEOUT: Duration = Duration::from_millis(800);
const WS_RECONNECT_DELAY: Duration = Duration::from_secs(2);

pub const PAIRING_APPROVE_DELAY: Duration = Duration::from_millis(500);
pub const PAIRING_BANNER_TTL: Duration = Duration::from_secs(120);

pub const ABOUT_LINKS: &[(&str, &str)] = &[
    (
        "GitHub Repository",
        "https://github.com/jrproq/rustdownload",
    ),
    (
        "Releases",
        "https://github.com/jrproq/rustdownload/releases",
    ),
    (
        "Report an Issue",
        "https://github.com/jrproq/rustdownload/issues",
    ),
    (
        "Privacy Policy",
        "https://jrproq.github.io/rustdownload/privacy.html",
    ),
];

pub const UI_THEME_FILENAME: &str = "ui-theme.txt";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiTheme {
    Light,
    Dark,
    #[default]
    System,
}

impl UiTheme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }

    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("dark") {
            Self::Dark
        } else if trimmed.eq_ignore_ascii_case("light") {
            Self::Light
        } else {
            Self::System
        }
    }
}

pub fn load_ui_theme(config_dir: &Path) -> UiTheme {
    fs::read_to_string(config_dir.join(UI_THEME_FILENAME))
        .map(|raw| UiTheme::parse(&raw))
        .unwrap_or(UiTheme::System)
}

pub fn save_ui_theme(config_dir: &Path, theme: UiTheme) -> std::io::Result<()> {
    fs::create_dir_all(config_dir)?;
    fs::write(config_dir.join(UI_THEME_FILENAME), theme.as_str())
}

pub fn load_ui_scale_percent(config_dir: &Path) -> u16 {
    let Ok(raw) = fs::read_to_string(config_dir.join("settings.json")) else {
        return rustdownload_core::UI_SCALE_AUTO;
    };
    serde_json::from_str::<Settings>(&raw).map_or(rustdownload_core::UI_SCALE_AUTO, |s| {
        rustdownload_core::clamp_ui_scale_percent(s.general.ui_scale_percent)
    })
}

pub const UI_LAYOUT_FILENAME: &str = "ui-layout.json";
pub const UI_LAYOUT_VERSION: u32 = 2;
pub const TABLE_COLUMN_COUNT: usize = 6;
pub const METRIC_COLUMN_COUNT: usize = 5;
pub const FILE_NAME_MIN_WIDTH: f32 = 80.0;
pub const DEFAULT_METRIC_COLUMN_WIDTHS: [f32; METRIC_COLUMN_COUNT] =
    [96.0, 118.0, 100.0, 118.0, 148.0];
pub const MIN_METRIC_COLUMN_WIDTHS: [f32; METRIC_COLUMN_COUNT] = [48.0, 56.0, 48.0, 56.0, 56.0];
pub const METRIC_COLUMN_SANITY_MAX: f32 = 4096.0;
pub const TABLE_TOTAL_MIN_WIDTH: f32 = FILE_NAME_MIN_WIDTH
    + MIN_METRIC_COLUMN_WIDTHS[0]
    + MIN_METRIC_COLUMN_WIDTHS[1]
    + MIN_METRIC_COLUMN_WIDTHS[2]
    + MIN_METRIC_COLUMN_WIDTHS[3]
    + MIN_METRIC_COLUMN_WIDTHS[4];

pub fn clamp_metric_column_width(metric_idx: usize, width: f32) -> f32 {
    if metric_idx >= METRIC_COLUMN_COUNT {
        return 0.0;
    }
    if width.is_finite() {
        width.clamp(
            MIN_METRIC_COLUMN_WIDTHS[metric_idx],
            METRIC_COLUMN_SANITY_MAX,
        )
    } else {
        DEFAULT_METRIC_COLUMN_WIDTHS[metric_idx]
    }
}

pub fn metric_widths_changed(
    before: [f32; METRIC_COLUMN_COUNT],
    after: [f32; METRIC_COLUMN_COUNT],
) -> bool {
    before
        .into_iter()
        .zip(after)
        .any(|(a, b)| (a - b).abs() > f32::EPSILON)
}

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
    pub fn dividers_resizable(viewport_width: f32) -> bool {
        viewport_width.is_finite() && viewport_width > TABLE_TOTAL_MIN_WIDTH
    }

    pub fn compute(available_width: f32, metric_widths: [f32; METRIC_COLUMN_COUNT]) -> Self {
        let mut clamped_metrics = [0.0_f32; METRIC_COLUMN_COUNT];
        for (idx, raw) in metric_widths.into_iter().enumerate() {
            clamped_metrics[idx] = clamp_metric_column_width(idx, raw);
        }
        let metric_sum: f32 = clamped_metrics.iter().sum();
        let min_metrics_sum: f32 = MIN_METRIC_COLUMN_WIDTHS.iter().sum();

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
        } else if viewport_w >= TABLE_TOTAL_MIN_WIDTH {
            let slack = metric_sum - min_metrics_sum;
            let target_excess = viewport_w - TABLE_TOTAL_MIN_WIDTH;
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
            let scale = (viewport_w / TABLE_TOTAL_MIN_WIDTH).max(0.0);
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

    pub fn hit_test_divider(self, x: f32, half_hit: f32) -> Option<usize> {
        if !x.is_finite() || !half_hit.is_finite() || half_hit <= 0.0 {
            return None;
        }
        let mut best: Option<(usize, f32)> = None;
        for idx in 0..METRIC_COLUMN_COUNT {
            let dist = (x - self.divider_x(idx)).abs();
            if dist <= half_hit && best.is_none_or(|(_, best_dist)| dist < best_dist) {
                best = Some((idx, dist));
            }
        }
        best.map(|(idx, _)| idx)
    }

    pub fn rounded_widths(self, available_width: i32) -> [i32; TABLE_COLUMN_COUNT] {
        if available_width <= 0 {
            return [0; TABLE_COLUMN_COUNT];
        }
        let mut widths = [0_i32; TABLE_COLUMN_COUNT];
        let mut metric_sum = 0_i32;
        for idx in 0..METRIC_COLUMN_COUNT {
            let w = (self.columns[idx + 1].width.round() as i32).max(0);
            let capped = w.min(available_width.saturating_sub(metric_sum));
            widths[idx + 1] = capped;
            metric_sum = metric_sum.saturating_add(capped);
        }
        widths[0] = available_width.saturating_sub(metric_sum);
        widths
    }
}

pub fn drag_divider_from_anchor(
    anchor_metrics: [f32; METRIC_COLUMN_COUNT],
    divider_idx: usize,
    total_delta_x: f32,
    viewport_width: f32,
) -> Option<[f32; METRIC_COLUMN_COUNT]> {
    if divider_idx >= METRIC_COLUMN_COUNT
        || !total_delta_x.is_finite()
        || !TableColumnLayout::dividers_resizable(viewport_width)
    {
        return None;
    }

    let clamped_anchor: [f32; METRIC_COLUMN_COUNT] =
        std::array::from_fn(|idx| clamp_metric_column_width(idx, anchor_metrics[idx]));
    if total_delta_x.abs() <= f32::EPSILON {
        return Some(clamped_anchor);
    }

    let rendered = TableColumnLayout::compute(viewport_width, clamped_anchor);
    let mut widths: [f32; TABLE_COLUMN_COUNT] =
        std::array::from_fn(|idx| rendered.columns[idx].width);
    let mins: [f32; TABLE_COLUMN_COUNT] = [
        FILE_NAME_MIN_WIDTH,
        MIN_METRIC_COLUMN_WIDTHS[0],
        MIN_METRIC_COLUMN_WIDTHS[1],
        MIN_METRIC_COLUMN_WIDTHS[2],
        MIN_METRIC_COLUMN_WIDTHS[3],
        MIN_METRIC_COLUMN_WIDTHS[4],
    ];

    let mut taken = 0.0_f32;
    if total_delta_x > 0.0 {
        let mut remaining = total_delta_x;
        for col in (divider_idx + 1)..TABLE_COLUMN_COUNT {
            let avail = (widths[col] - mins[col]).max(0.0);
            let take = avail.min(remaining);
            widths[col] -= take;
            taken += take;
            remaining -= take;
            if remaining <= f32::EPSILON {
                break;
            }
        }
        widths[divider_idx] += taken;
    } else {
        let mut remaining = -total_delta_x;
        for col in (0..=divider_idx).rev() {
            let avail = (widths[col] - mins[col]).max(0.0);
            let take = avail.min(remaining);
            widths[col] -= take;
            taken += take;
            remaining -= take;
            if remaining <= f32::EPSILON {
                break;
            }
        }
        widths[divider_idx + 1] += taken;
    }

    if taken > f32::EPSILON {
        Some(std::array::from_fn(|idx| widths[idx + 1]))
    } else {
        Some(clamped_anchor)
    }
}

fn default_metric_widths() -> [f32; METRIC_COLUMN_COUNT] {
    DEFAULT_METRIC_COLUMN_WIDTHS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortColumn {
    FileName,
    Size,
    Status,
    Bandwidth,
    RemainingTime,
    #[default]
    LastTry,
}

impl SortColumn {
    pub const ALL: [Self; TABLE_COLUMN_COUNT] = [
        Self::FileName,
        Self::Size,
        Self::Status,
        Self::Bandwidth,
        Self::RemainingTime,
        Self::LastTry,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::FileName => 0,
            Self::Size => 1,
            Self::Status => 2,
            Self::Bandwidth => 3,
            Self::RemainingTime => 4,
            Self::LastTry => 5,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::FileName => "File Name",
            Self::Size => "Size",
            Self::Status => "Status",
            Self::Bandwidth => "Bandwidth",
            Self::RemainingTime => "Remaining Time",
            Self::LastTry => "Last Try",
        }
    }

    pub const fn default_direction(self) -> SortDirection {
        match self {
            Self::LastTry => SortDirection::Desc,
            Self::FileName | Self::Size | Self::Status | Self::Bandwidth | Self::RemainingTime => {
                SortDirection::Asc
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    Asc,
    #[default]
    Desc,
}

impl SortDirection {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct UiLayoutPrefs {
    #[serde(default)]
    pub version: u32,
    #[serde(default = "default_metric_widths")]
    pub metric_widths: [f32; METRIC_COLUMN_COUNT],
    #[serde(default)]
    pub sort_column: SortColumn,
    #[serde(default)]
    pub sort_direction: SortDirection,
}

impl Default for UiLayoutPrefs {
    fn default() -> Self {
        Self {
            version: UI_LAYOUT_VERSION,
            metric_widths: DEFAULT_METRIC_COLUMN_WIDTHS,
            sort_column: SortColumn::LastTry,
            sort_direction: SortDirection::Desc,
        }
    }
}

impl UiLayoutPrefs {
    pub fn clamped(mut self) -> Self {
        self.version = UI_LAYOUT_VERSION;
        for (idx, width) in self.metric_widths.iter_mut().enumerate() {
            *width = clamp_metric_column_width(idx, *width);
        }
        self
    }
}

pub fn load_ui_layout_opt(config_dir: &Path) -> Option<UiLayoutPrefs> {
    fs::read_to_string(config_dir.join(UI_LAYOUT_FILENAME))
        .ok()
        .and_then(|raw| serde_json::from_str::<UiLayoutPrefs>(&raw).ok())
        .filter(|prefs| prefs.version == UI_LAYOUT_VERSION)
        .map(UiLayoutPrefs::clamped)
}

pub fn load_ui_layout(config_dir: &Path) -> UiLayoutPrefs {
    load_ui_layout_opt(config_dir).unwrap_or_default()
}

pub fn save_ui_layout(config_dir: &Path, prefs: &UiLayoutPrefs) -> std::io::Result<()> {
    fs::create_dir_all(config_dir)?;
    let normalized = prefs.clamped();
    let payload = serde_json::to_string_pretty(&normalized)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    fs::write(config_dir.join(UI_LAYOUT_FILENAME), payload)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Proxy,
    Passwords,
    About,
}

impl SettingsTab {
    pub const fn page_index(self) -> u32 {
        match self {
            Self::General => 0,
            Self::Proxy => 1,
            Self::Passwords => 2,
            Self::About => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveMode {
    RemoveFromList,
    DeleteFileKeepHistory,
    RemoveAndDeleteFile,
}

impl RemoveMode {
    pub const fn option_label(self) -> &'static str {
        match self {
            Self::RemoveFromList => "Remove from list (keep file on disk)",
            Self::DeleteFileKeepHistory => "Delete file (keep in history)",
            Self::RemoveAndDeleteFile => "Remove from list & delete file",
        }
    }

    pub const fn warning_text(self) -> &'static str {
        match self {
            Self::RemoveFromList => "",
            Self::DeleteFileKeepHistory => {
                "Permanent: completed file(s) will be deleted from disk. History entries remain marked File missing."
            }
            Self::RemoveAndDeleteFile => {
                "Permanent: history entries will be removed and completed file(s) will be deleted from disk."
            }
        }
    }

    pub const fn confirm_label(self) -> &'static str {
        match self {
            Self::RemoveFromList => "Remove from list",
            Self::DeleteFileKeepHistory => "Delete file",
            Self::RemoveAndDeleteFile => "Remove & delete file",
        }
    }
}

pub fn non_empty_trimmed(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub fn parent_folder(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(path)
}

pub fn redownload_request(item: &DownloadItem) -> CreateDownloadRequest {
    CreateDownloadRequest {
        url: item.url.clone(),
        filename: Some(item.filename.clone()),
        referer: item.referer.clone(),
        category: item.category.clone(),
        ..Default::default()
    }
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct DaemonEndpoint {
    pub port: u16,
    pub config_dir: PathBuf,
    pub daemon_bin: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct EndpointArgs {
    pub port: u16,
    pub config_dir: Option<PathBuf>,
    pub custom_target: bool,
}

impl EndpointArgs {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_raw_env(
            std::env::var("RUSTDOWNLOAD_PORT").ok().as_deref(),
            std::env::var("RUSTDOWNLOAD_CONFIG_DIR").ok().as_deref(),
        )
    }

    pub fn from_raw_env(raw_port: Option<&str>, raw_dir: Option<&str>) -> anyhow::Result<Self> {
        let port_str = raw_port.and_then(non_empty_trimmed);
        let config_dir = raw_dir.and_then(non_empty_trimmed).map(PathBuf::from);
        let custom_target = port_str.is_some() || config_dir.is_some();
        let port = match port_str {
            Some(raw) => raw
                .parse::<u16>()
                .with_context(|| format!("invalid RUSTDOWNLOAD_PORT value `{raw}`"))?,
            None => DEFAULT_DAEMON_PORT,
        };
        Ok(Self {
            port,
            config_dir,
            custom_target,
        })
    }

    pub fn try_consume<I>(&mut self, arg: &str, iter: &mut I) -> anyhow::Result<bool>
    where
        I: Iterator<Item = String>,
    {
        match arg {
            "--port" | "-p" => {
                let value = iter.next().context("expected port number after --port")?;
                self.port = value
                    .parse::<u16>()
                    .with_context(|| format!("invalid --port value `{value}`"))?;
                self.custom_target = true;
                Ok(true)
            }
            "--config-dir" => {
                let value = iter
                    .next()
                    .context("expected directory path after --config-dir")?;
                self.config_dir = Some(PathBuf::from(value));
                self.custom_target = true;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub fn resolve(self) -> anyhow::Result<(DaemonEndpoint, bool)> {
        let config_dir = match self.config_dir {
            Some(dir) => dir,
            None => default_config_dir()?,
        };
        Ok((
            DaemonEndpoint {
                port: self.port,
                config_dir,
                daemon_bin: None,
            },
            self.custom_target,
        ))
    }
}

impl DaemonEndpoint {
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(EndpointArgs::from_env()?.resolve()?.0)
    }

    pub fn base_url(&self) -> String {
        format!("http://{DAEMON_HOST}:{}", self.port)
    }

    pub fn events_ws_url(&self) -> String {
        format!("ws://{DAEMON_HOST}:{}/api/v1/events", self.port)
    }

    pub fn token_path(&self) -> PathBuf {
        self.config_dir.join(AUTH_TOKEN_FILENAME)
    }

    pub fn extension_token_path(&self) -> PathBuf {
        self.config_dir.join(EXTENSION_TOKEN_FILENAME)
    }

    pub fn read_extension_token(&self) -> anyhow::Result<String> {
        let path = self.extension_token_path();
        let raw = fs::read_to_string(&path).with_context(|| {
            format!(
                "failed to read daemon extension token at {}",
                path.display()
            )
        })?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            bail!("daemon extension token is empty");
        }
        Ok(trimmed.to_string())
    }
}

pub fn default_config_dir() -> anyhow::Result<PathBuf> {
    rustdownload_core::try_default_config_dir().map_err(anyhow::Error::from)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRequest {
    pub request_id: String,
    pub code: String,
    pub client_name: String,
    #[serde(default)]
    pub origin: String,
}

#[derive(Debug, Clone)]
struct QueuedPairing {
    request: PairingRequest,
    received_at: Instant,
}

#[derive(Debug, Default)]
pub struct PairingQueue {
    active: Option<QueuedPairing>,
    queued: VecDeque<QueuedPairing>,
}

impl PairingQueue {
    pub fn enqueue(&mut self, request: PairingRequest, now: Instant) -> Option<PairingRequest> {
        if self.active_id() == Some(request.request_id.as_str())
            || self
                .queued
                .iter()
                .any(|entry| entry.request.request_id == request.request_id)
        {
            return None;
        }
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

    pub fn active(&self) -> Option<&PairingRequest> {
        self.active.as_ref().map(|entry| &entry.request)
    }

    pub fn active_received_at(&self) -> Option<Instant> {
        self.active.as_ref().map(|entry| entry.received_at)
    }

    pub fn active_id(&self) -> Option<&str> {
        self.active
            .as_ref()
            .map(|entry| entry.request.request_id.as_str())
    }

    pub fn finish_active_and_next(
        &mut self,
        now: Instant,
        ttl: Duration,
    ) -> Option<(PairingRequest, Duration)> {
        self.active = None;
        self.promote_next(now, ttl)
    }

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

    pub fn queued_len(&self) -> usize {
        self.queued.len()
    }

    pub fn clear(&mut self) {
        self.active = None;
        self.queued.clear();
    }

    pub fn remove_by_id(
        &mut self,
        request_id: &str,
        now: Instant,
        ttl: Duration,
    ) -> Option<Option<(PairingRequest, Duration)>> {
        if self.active_id() == Some(request_id) {
            self.active = None;
            return Some(self.promote_next(now, ttl));
        }
        let before = self.queued.len();
        self.queued
            .retain(|entry| entry.request.request_id != request_id);
        if self.queued.len() != before {
            return Some(None);
        }
        None
    }

    /// Reconciles local queue state with the daemon's authoritative pending list.
    /// Returns the newly active request if the active pairing changed to a new ID.
    pub fn reconcile_pending(
        &mut self,
        pending: &[PendingPairingItem],
        now: Instant,
        ttl: Duration,
    ) -> Option<PairingRequest> {
        let prev_active_id = self.active_id().map(str::to_string);
        let live_ids: HashSet<&str> = pending.iter().map(|p| p.request_id.as_str()).collect();

        if self.active_id().is_some_and(|id| !live_ids.contains(id)) {
            self.active = None;
        }
        self.queued
            .retain(|entry| live_ids.contains(entry.request.request_id.as_str()));

        if self.active.is_none() {
            let _ = self.promote_next(now, ttl);
        }

        for item in pending {
            let _ = self.enqueue(
                PairingRequest {
                    request_id: item.request_id.clone(),
                    code: item.code.clone(),
                    client_name: item.client_name.clone(),
                    origin: item.origin.clone(),
                },
                now,
            );
        }

        let next_active = self.active().cloned();
        match (prev_active_id.as_deref(), next_active.as_ref()) {
            (prev, Some(curr)) if prev != Some(curr.request_id.as_str()) => next_active,
            _ => None,
        }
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

pub fn format_pairing_banner_label(req: &PairingRequest) -> String {
    if req.origin.is_empty() {
        format!("Connect {} | Code:", req.client_name)
    } else {
        format!("Connect {} ({}) | Code:", req.client_name, req.origin)
    }
}

pub fn apply_never_show_completion_dialog(settings: &mut Settings, never_show: bool) -> bool {
    if never_show && settings.general.show_completion_dialog {
        settings.general.show_completion_dialog = false;
        true
    } else {
        false
    }
}

pub async fn persist_disable_completion_dialog(client: &DaemonClient) -> anyhow::Result<Settings> {
    let mut updated = client.get_settings().await?;
    updated.general.show_completion_dialog = false;
    client.update_settings(&updated).await
}

pub fn clipboard_download_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    validate_download_url(trimmed)
        .ok()
        .map(|()| trimmed.to_string())
}

#[derive(Debug, Deserialize)]
struct WsTypeEnvelope {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum IncomingWsMessage {
    Progress(ProgressFrame),
    PairingRequested(PairingRequestedEvent),
    Control(WsTypeEnvelope),
}

#[derive(Debug, Clone)]
pub enum DaemonEvent {
    Connected,
    ClientUpdated(DaemonClient),
    Disconnected(String),
    DownloadsLoaded(Vec<DownloadItem>),
    Progress(ProgressFrame),
    SettingsLoaded(Settings),
    PairingRequested(PairingRequest),
    PairingOverviewLoaded(PairingOverviewResponse),
    Shutdown,
}

#[derive(Clone)]
pub struct DaemonClient {
    endpoint: DaemonEndpoint,
    auth_header: HeaderValue,
    http: reqwest::Client,
}

impl std::fmt::Debug for DaemonClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonClient")
            .field("endpoint", &self.endpoint)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl DaemonClient {
    pub async fn connect_or_spawn(endpoint: DaemonEndpoint) -> anyhow::Result<Self> {
        let probe_http = build_http_client(HEALTH_TIMEOUT)?;
        let health_url = format!("{}/health", endpoint.base_url());

        if !check_health(&probe_http, &health_url).await {
            let mut child = spawn_daemon(&endpoint)?;
            let deadline = Instant::now() + SPAWN_WAIT_TIMEOUT;
            loop {
                if check_health(&probe_http, &health_url).await {
                    tokio::spawn(async move {
                        let _ = child.wait().await;
                    });
                    break;
                }
                if let Ok(Some(status)) = child.try_wait() {
                    // Re-check once in case a peer daemon (e.g. systemd) just won the bind race.
                    if check_health(&probe_http, &health_url).await {
                        break;
                    }
                    bail!("rustdownload-daemon exited early ({status}) before becoming ready at {health_url}");
                }
                if Instant::now() >= deadline {
                    tokio::spawn(async move {
                        let _ = child.wait().await;
                    });
                    bail!("timed out waiting for rustdownload-daemon at {health_url}");
                }
                tokio::time::sleep(SPAWN_POLL_INTERVAL).await;
            }
        }

        let token_path = endpoint.token_path();
        let token = poll_until(
            SPAWN_WAIT_TIMEOUT,
            || {
                format!(
                    "timed out waiting for daemon auth token at {}",
                    token_path.display()
                )
            },
            || async {
                tokio::fs::read_to_string(&token_path)
                    .await
                    .ok()
                    .and_then(|raw| non_empty_trimmed(&raw))
            },
        )
        .await?;
        Self::with_token(endpoint, token)
    }

    pub async fn try_connect_existing(endpoint: DaemonEndpoint) -> anyhow::Result<Option<Self>> {
        let probe_http = build_http_client(HEALTH_TIMEOUT)?;
        let health_url = format!("{}/health", endpoint.base_url());
        if !check_health(&probe_http, &health_url).await {
            return Ok(None);
        }
        let raw = tokio::fs::read_to_string(endpoint.token_path())
            .await
            .with_context(|| {
                format!(
                    "failed to read daemon auth token at {}",
                    endpoint.token_path().display()
                )
            })?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            bail!("daemon auth token is empty");
        }
        Ok(Some(Self::with_token(endpoint, trimmed.to_string())?))
    }

    pub fn with_token(endpoint: DaemonEndpoint, token: String) -> anyhow::Result<Self> {
        let auth_header = HeaderValue::from_str(&format!("Bearer {token}"))
            .context("invalid Bearer auth header value")?;
        let http = build_http_client(HTTP_TIMEOUT)?;
        Ok(Self {
            endpoint,
            auth_header,
            http,
        })
    }

    pub fn endpoint(&self) -> &DaemonEndpoint {
        &self.endpoint
    }

    pub fn token(&self) -> &str {
        self.auth_header
            .to_str()
            .ok()
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or("")
    }

    async fn send_authed<T: for<'de> Deserialize<'de>>(
        &self,
        method: Method,
        path: &str,
    ) -> anyhow::Result<T> {
        let url = format!("{}{path}", self.endpoint.base_url());
        let resp = self
            .http
            .request(method.clone(), &url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .with_context(|| format!("{method} {url} failed"))?;
        parse_json_response(resp).await
    }

    async fn send_authed_json<B: Serialize + ?Sized, T: for<'de> Deserialize<'de>>(
        &self,
        method: Method,
        path: &str,
        body: &B,
    ) -> anyhow::Result<T> {
        let url = format!("{}{path}", self.endpoint.base_url());
        let resp = self
            .http
            .request(method.clone(), &url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .json(body)
            .send()
            .await
            .with_context(|| format!("{method} {url} failed"))?;
        parse_json_response(resp).await
    }

    async fn resolve_pairing(&self, action: &str, request_id: &str) -> anyhow::Result<()> {
        validate_path_segment("pairing request id", request_id)?;
        let _: PairDecisionResponse = self
            .send_authed(Method::POST, &format!("/api/v1/pair/{action}/{request_id}"))
            .await?;
        Ok(())
    }

    pub async fn health(&self) -> anyhow::Result<HealthResponse> {
        let url = format!("{}/health", self.endpoint.base_url());
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("failed to reach {url}"))?;
        parse_json_response(resp).await
    }

    pub async fn list_downloads(&self) -> anyhow::Result<Vec<DownloadItem>> {
        self.send_authed(Method::GET, "/api/v1/downloads").await
    }

    pub async fn create_download(
        &self,
        req: &CreateDownloadRequest,
    ) -> anyhow::Result<DownloadItem> {
        self.send_authed_json(Method::POST, "/api/v1/downloads", req)
            .await
    }

    pub async fn pause_download(&self, id: &str) -> anyhow::Result<DownloadItem> {
        validate_path_segment("download id", id)?;
        self.send_authed(Method::POST, &format!("/api/v1/downloads/{id}/pause"))
            .await
    }

    pub async fn resume_download(&self, id: &str) -> anyhow::Result<DownloadItem> {
        validate_path_segment("download id", id)?;
        self.send_authed(Method::POST, &format!("/api/v1/downloads/{id}/resume"))
            .await
    }

    pub async fn cancel_download_with_options(
        &self,
        id: &str,
        delete_file: bool,
    ) -> anyhow::Result<CancelResponse> {
        validate_path_segment("download id", id)?;
        self.send_authed_json(
            Method::POST,
            &format!("/api/v1/downloads/{id}/cancel"),
            &CancelDownloadRequest { delete_file },
        )
        .await
    }

    pub async fn delete_download_file(&self, id: &str) -> anyhow::Result<DownloadItem> {
        validate_path_segment("download id", id)?;
        self.send_authed(Method::DELETE, &format!("/api/v1/downloads/{id}/file"))
            .await
    }

    pub async fn update_download_url(
        &self,
        id: &str,
        new_url: &str,
    ) -> anyhow::Result<DownloadItem> {
        validate_path_segment("download id", id)?;
        validate_download_url(new_url)?;
        self.send_authed_json(
            Method::PATCH,
            &format!("/api/v1/downloads/{id}/url"),
            &UpdateDownloadUrlRequest {
                url: new_url.trim().to_string(),
            },
        )
        .await
    }

    pub async fn update_download_options(
        &self,
        id: &str,
        options: &DownloadOptions,
    ) -> anyhow::Result<DownloadItem> {
        validate_path_segment("download id", id)?;
        options.validate()?;
        self.send_authed_json(
            Method::PATCH,
            &format!("/api/v1/downloads/{id}/options"),
            options,
        )
        .await
    }

    pub async fn get_settings(&self) -> anyhow::Result<Settings> {
        self.send_authed(Method::GET, "/api/v1/settings").await
    }

    pub async fn update_settings(&self, settings: &Settings) -> anyhow::Result<Settings> {
        self.send_authed_json(Method::PUT, "/api/v1/settings", settings)
            .await
    }

    pub async fn check_updates(&self, force: bool) -> anyhow::Result<UpdateCheckResponse> {
        let path = if force {
            "/api/v1/updates/check?force=true"
        } else {
            "/api/v1/updates/check"
        };
        self.send_authed(Method::GET, path).await
    }

    pub async fn approve_pairing(&self, request_id: &str) -> anyhow::Result<()> {
        self.resolve_pairing("approve", request_id).await
    }

    pub async fn deny_pairing(&self, request_id: &str) -> anyhow::Result<()> {
        self.resolve_pairing("deny", request_id).await
    }

    pub async fn get_pairing_overview(&self) -> anyhow::Result<PairingOverviewResponse> {
        self.send_authed(Method::GET, "/api/v1/pair/pending").await
    }

    pub async fn reset_extension_pairing(&self) -> anyhow::Result<PairingOverviewResponse> {
        self.send_authed(Method::POST, "/api/v1/pair/reset").await
    }

    pub async fn shutdown_daemon(&self) -> anyhow::Result<()> {
        let _: serde_json::Value = self.send_authed(Method::POST, "/api/v1/shutdown").await?;
        Ok(())
    }

    pub async fn shutdown_if_running(client: Option<Self>, endpoint: DaemonEndpoint) {
        let resolved = match client {
            Some(c) => Some(c),
            None => Self::try_connect_existing(endpoint).await.ok().flatten(),
        };
        if let Some(c) = resolved {
            let _ = c.shutdown_daemon().await;
        }
    }

    pub async fn run_events_loop_from_endpoint(
        endpoint: DaemonEndpoint,
        mut client: Option<DaemonClient>,
        auto_spawn: bool,
        tx: mpsc::UnboundedSender<DaemonEvent>,
    ) {
        loop {
            if tx.is_closed() {
                return;
            }

            let active = match client.take() {
                Some(existing) => existing,
                None if auto_spawn => {
                    match DaemonClient::connect_or_spawn(endpoint.clone()).await {
                        Ok(reconnected) => {
                            if tx
                                .send(DaemonEvent::ClientUpdated(reconnected.clone()))
                                .is_err()
                            {
                                return;
                            }
                            reconnected
                        }
                        Err(err) => {
                            if tx.send(DaemonEvent::Disconnected(err.to_string())).is_err() {
                                return;
                            }
                            tokio::time::sleep(WS_RECONNECT_DELAY).await;
                            continue;
                        }
                    }
                }
                None => match DaemonClient::try_connect_existing(endpoint.clone()).await {
                    Ok(Some(reconnected)) => {
                        if tx
                            .send(DaemonEvent::ClientUpdated(reconnected.clone()))
                            .is_err()
                        {
                            return;
                        }
                        reconnected
                    }
                    Ok(None) => {
                        let _ = tx.send(DaemonEvent::Shutdown);
                        return;
                    }
                    Err(err) => {
                        if tx.send(DaemonEvent::Disconnected(err.to_string())).is_err() {
                            return;
                        }
                        tokio::time::sleep(WS_RECONNECT_DELAY).await;
                        continue;
                    }
                },
            };

            match active.connect_ws_once(&tx).await {
                Ok(true) => return,
                Ok(false) => {
                    let _ = tx.send(DaemonEvent::Disconnected(
                        "daemon event stream closed".to_string(),
                    ));
                }
                Err(err) => {
                    let _ = tx.send(DaemonEvent::Disconnected(err.to_string()));
                }
            }

            tokio::time::sleep(WS_RECONNECT_DELAY).await;
        }
    }

    async fn connect_ws_once(
        &self,
        tx: &mpsc::UnboundedSender<DaemonEvent>,
    ) -> anyhow::Result<bool> {
        let ws_url = self.endpoint.events_ws_url();
        let mut req = ws_url
            .into_client_request()
            .context("failed to build WebSocket request")?;
        req.headers_mut()
            .insert(AUTHORIZATION, self.auth_header.clone());

        let (mut ws_stream, _) = tokio_tungstenite::connect_async(req)
            .await
            .context("failed to connect to daemon event stream")?;

        let downloads = self
            .list_downloads()
            .await
            .context("failed to fetch initial downloads snapshot")?;
        let settings = self
            .get_settings()
            .await
            .context("failed to fetch initial settings snapshot")?;
        if tx.send(DaemonEvent::Connected).is_err()
            || tx.send(DaemonEvent::DownloadsLoaded(downloads)).is_err()
            || tx.send(DaemonEvent::SettingsLoaded(settings)).is_err()
        {
            return Ok(false);
        }
        if let Ok(overview) = self.get_pairing_overview().await {
            if tx
                .send(DaemonEvent::PairingOverviewLoaded(overview))
                .is_err()
            {
                return Ok(false);
            }
        }

        while let Some(msg) = ws_stream.next().await {
            if tx.is_closed() {
                break;
            }
            match msg {
                Ok(WsMessage::Text(text)) => {
                    if let Ok(incoming) = serde_json::from_str::<IncomingWsMessage>(&text) {
                        match incoming {
                            IncomingWsMessage::Progress(frame) => {
                                if tx.send(DaemonEvent::Progress(frame)).is_err() {
                                    break;
                                }
                            }
                            IncomingWsMessage::PairingRequested(ev) => {
                                if ev.kind == "pairing_requested"
                                    && tx
                                        .send(DaemonEvent::PairingRequested(PairingRequest {
                                            request_id: ev.request_id,
                                            code: ev.code,
                                            client_name: ev.client_name,
                                            origin: ev.origin,
                                        }))
                                        .is_err()
                                {
                                    break;
                                }
                            }
                            IncomingWsMessage::Control(ev) => match ev.kind.as_str() {
                                "resync" => {
                                    if let Ok(downloads) = self.list_downloads().await {
                                        if tx.send(DaemonEvent::DownloadsLoaded(downloads)).is_err()
                                        {
                                            break;
                                        }
                                    }
                                    if let Ok(settings) = self.get_settings().await {
                                        if tx.send(DaemonEvent::SettingsLoaded(settings)).is_err() {
                                            break;
                                        }
                                    }
                                    if let Ok(overview) = self.get_pairing_overview().await {
                                        if tx
                                            .send(DaemonEvent::PairingOverviewLoaded(overview))
                                            .is_err()
                                        {
                                            break;
                                        }
                                    }
                                }
                                "pairing_changed" => {
                                    if let Ok(overview) = self.get_pairing_overview().await {
                                        if tx
                                            .send(DaemonEvent::PairingOverviewLoaded(overview))
                                            .is_err()
                                        {
                                            break;
                                        }
                                    }
                                }
                                "settings_changed" => {
                                    if let Ok(settings) = self.get_settings().await {
                                        if tx.send(DaemonEvent::SettingsLoaded(settings)).is_err() {
                                            break;
                                        }
                                    }
                                }
                                "shutdown" => {
                                    let _ = tx.send(DaemonEvent::Shutdown);
                                    return Ok(true);
                                }
                                _ => {}
                            },
                        }
                    }
                }
                Ok(WsMessage::Close(_)) => break,
                Ok(_) => {}
                Err(err) => return Err(err).context("WebSocket read error"),
            }
        }

        Ok(false)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadView {
    pub item: DownloadItem,
    pub speed_bps: u64,
    pub eta_seconds: Option<u64>,
    pub verifying: bool,
    pub segment_speeds: BTreeMap<u32, u64>,
}

impl DownloadView {
    pub fn from_item(item: DownloadItem) -> Self {
        let speed_bps = if item.status == PersistedStatus::Downloading {
            item.speed_bps
        } else {
            0
        };
        Self {
            item,
            speed_bps,
            eta_seconds: None,
            verifying: false,
            segment_speeds: BTreeMap::new(),
        }
    }

    pub fn progress_fraction(&self) -> Option<f64> {
        if self.item.status == PersistedStatus::Completed {
            return Some(1.0);
        }
        let total = self.item.total_bytes?;
        if total == 0 {
            return Some(0.0);
        }
        sanitize_progress_fraction(self.item.downloaded_bytes as f64 / total as f64)
    }

    /// Determinate progress fraction for the inline Status column meter.
    /// Shown only for Downloading/Paused rows with a known non-zero size, never while verifying.
    pub fn inline_progress_fraction(&self) -> Option<f64> {
        if self.verifying {
            return None;
        }
        if !matches!(
            self.item.status,
            PersistedStatus::Downloading | PersistedStatus::Paused
        ) {
            return None;
        }
        let total = self.item.total_bytes.filter(|&t| t > 0)?;
        sanitize_progress_fraction(self.item.downloaded_bytes as f64 / total as f64)
    }

    pub fn active_connections(&self) -> usize {
        if self.item.status != PersistedStatus::Downloading {
            return 0;
        }
        let active_segments = self.item.segments.iter().filter(|s| !s.completed).count();
        if active_segments > 0 {
            active_segments
        } else {
            self.item.active_workers.max(1)
        }
    }
}

#[derive(Debug, Default)]
pub struct DownloadTableModel {
    order: Vec<String>,
    items: HashMap<String, DownloadView>,
    segment_samples: HashMap<String, (Instant, BTreeMap<u32, u64>)>,
    pending_refresh_ids: BTreeSet<String>,
    initialized: bool,
    sort_column: SortColumn,
    sort_direction: SortDirection,
    active_count: usize,
    queued_count: usize,
    order_revision: u64,
}

impl DownloadTableModel {
    fn adjust_status_counts(
        &mut self,
        prev: Option<PersistedStatus>,
        next: Option<PersistedStatus>,
    ) {
        if prev == next {
            return;
        }
        match prev {
            Some(PersistedStatus::Downloading) => {
                self.active_count = self.active_count.saturating_sub(1);
            }
            Some(PersistedStatus::Queued) => {
                self.queued_count = self.queued_count.saturating_sub(1);
            }
            _ => {}
        }
        match next {
            Some(PersistedStatus::Downloading) => {
                self.active_count += 1;
            }
            Some(PersistedStatus::Queued) => {
                self.queued_count += 1;
            }
            _ => {}
        }
    }

    pub fn sync_downloads(&mut self, incoming: Vec<DownloadItem>) -> Vec<DownloadItem> {
        let mut newly_completed = Vec::new();
        let mut next_order = Vec::with_capacity(incoming.len());
        let mut next_items = HashMap::with_capacity(incoming.len());
        let mut active_count = 0usize;
        let mut queued_count = 0usize;

        for item in incoming {
            let prev = self.items.get(&item.id);
            let prev_status = prev.map(|v| v.item.status);
            let was_pending = self.pending_refresh_ids.remove(&item.id);
            let was_pending_unseen = prev_status.is_none() && was_pending;
            if self.initialized
                && item.status == PersistedStatus::Completed
                && (prev_status.is_some_and(|s| s != PersistedStatus::Completed)
                    || was_pending_unseen)
            {
                newly_completed.push(item.clone());
            }

            match item.status {
                PersistedStatus::Downloading => active_count += 1,
                PersistedStatus::Queued => queued_count += 1,
                _ => {}
            }

            let (speed_bps, eta_seconds) = match prev {
                Some(old) if item.status == PersistedStatus::Downloading => (
                    if item.speed_bps > 0 {
                        item.speed_bps
                    } else {
                        old.speed_bps
                    },
                    old.eta_seconds,
                ),
                None if item.status == PersistedStatus::Downloading => (item.speed_bps, None),
                _ => (0, None),
            };

            let verifying = prev
                .is_some_and(|old| old.verifying && item.status == PersistedStatus::Downloading);
            let segment_speeds = if item.status == PersistedStatus::Downloading && !verifying {
                prev.map(|old| old.segment_speeds.clone())
                    .unwrap_or_default()
            } else {
                BTreeMap::new()
            };
            let id = item.id.clone();
            let view = DownloadView {
                item,
                speed_bps,
                eta_seconds,
                verifying,
                segment_speeds,
            };
            if let Some(replaced) = next_items.insert(id.clone(), view) {
                match replaced.item.status {
                    PersistedStatus::Downloading => active_count = active_count.saturating_sub(1),
                    PersistedStatus::Queued => queued_count = queued_count.saturating_sub(1),
                    _ => {}
                }
            } else {
                next_order.push(id);
            }
        }

        self.order = next_order;
        self.items = next_items;
        self.active_count = active_count;
        self.queued_count = queued_count;
        self.sort_order();
        self.initialized = true;
        newly_completed
    }

    fn upsert_item_unsorted(&mut self, item: DownloadItem) -> Option<DownloadItem> {
        let mut newly_completed = None;
        self.pending_refresh_ids.remove(&item.id);
        let new_status = item.status;
        let prev_status = if let Some(existing) = self.items.get_mut(&item.id) {
            let old_status = existing.item.status;
            if self.initialized
                && new_status == PersistedStatus::Completed
                && old_status != PersistedStatus::Completed
            {
                newly_completed = Some(item.clone());
            }
            if new_status != PersistedStatus::Downloading {
                existing.speed_bps = 0;
                existing.eta_seconds = None;
                existing.verifying = false;
                existing.segment_speeds.clear();
                self.segment_samples.remove(&item.id);
            }
            existing.item = item;
            Some(old_status)
        } else {
            if self.initialized && new_status == PersistedStatus::Completed {
                newly_completed = Some(item.clone());
            }
            let id = item.id.clone();
            self.order.push(id.clone());
            self.items.insert(id, DownloadView::from_item(item));
            None
        };
        self.adjust_status_counts(prev_status, Some(new_status));
        newly_completed
    }

    pub fn upsert_item(&mut self, item: DownloadItem) -> Option<DownloadItem> {
        let newly_completed = self.upsert_item_unsorted(item);
        self.sort_order();
        newly_completed
    }

    pub fn upsert_items(
        &mut self,
        incoming: impl IntoIterator<Item = DownloadItem>,
    ) -> Vec<DownloadItem> {
        let mut newly_completed = Vec::new();
        let mut touched = false;
        for item in incoming {
            touched = true;
            if let Some(done) = self.upsert_item_unsorted(item) {
                newly_completed.push(done);
            }
        }
        if touched {
            self.sort_order();
        }
        newly_completed
    }

    pub fn sort_column(&self) -> SortColumn {
        self.sort_column
    }

    pub fn sort_direction(&self) -> SortDirection {
        self.sort_direction
    }

    pub fn order_revision(&self) -> u64 {
        self.order_revision
    }

    pub fn set_sort(&mut self, column: SortColumn, direction: SortDirection) {
        self.sort_column = column;
        self.sort_direction = direction;
        self.sort_order();
    }

    pub fn toggle_sort(&mut self, column: SortColumn) -> (SortColumn, SortDirection) {
        if self.sort_column == column {
            self.sort_direction = self.sort_direction.toggle();
        } else {
            self.sort_column = column;
            self.sort_direction = column.default_direction();
        }
        self.sort_order();
        (self.sort_column, self.sort_direction)
    }

    fn sort_order(&mut self) {
        self.order_revision = self.order_revision.wrapping_add(1);
        if self.order.len() <= 1 {
            return;
        }
        let column = self.sort_column;
        let direction = self.sort_direction;
        let mut keys: Vec<(usize, Option<&DownloadView>)> = self
            .order
            .iter()
            .enumerate()
            .map(|(idx, id)| (idx, self.items.get(id)))
            .collect();
        keys.sort_by(|&(ia, va), &(ib, vb)| match (va, vb) {
            (Some(va), Some(vb)) => compare_download_views(va, vb, column, direction)
                .then_with(|| self.order[ia].cmp(&self.order[ib])),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => self.order[ia].cmp(&self.order[ib]),
        });
        let mut slots: Vec<Option<String>> = self.order.drain(..).map(Some).collect();
        for (idx, _) in keys {
            if let Some(id) = slots[idx].take() {
                self.order.push(id);
            }
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        self.segment_samples.remove(id);
        if let Some(removed) = self.items.remove(id) {
            self.adjust_status_counts(Some(removed.item.status), None);
            self.order.retain(|existing| existing != id);
            self.order_revision = self.order_revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    pub fn remove_many(&mut self, ids: &HashSet<String>) -> usize {
        if ids.is_empty() {
            return 0;
        }
        let mut removed_count = 0usize;
        for id in ids {
            if let Some(removed) = self.items.remove(id) {
                self.adjust_status_counts(Some(removed.item.status), None);
                removed_count += 1;
            }
        }
        if removed_count > 0 {
            self.order.retain(|existing| !ids.contains(existing));
            self.order_revision = self.order_revision.wrapping_add(1);
        }
        removed_count
    }

    pub fn apply_progress(&mut self, frame: &ProgressFrame) -> (bool, Option<DownloadItem>) {
        if frame.status == "cancelled" {
            self.pending_refresh_ids.remove(&frame.download_id);
            self.remove(&frame.download_id);
            return (false, None);
        }

        let Some(view) = self.items.get_mut(&frame.download_id) else {
            self.pending_refresh_ids.insert(frame.download_id.clone());
            return (true, None);
        };

        let prev_status = view.item.status;
        let prev_verifying = view.verifying;
        let prev_file_missing = view.item.file_missing;
        view.verifying = frame.status == "verifying";
        let parsed_status = if view.verifying {
            Some(PersistedStatus::Downloading)
        } else {
            PersistedStatus::parse(&frame.status).ok()
        };
        if let Some(parsed) = parsed_status {
            view.item.status = parsed;
        }
        let next_status = view.item.status;
        view.item.downloaded_bytes = frame.downloaded_bytes;
        if frame.total_bytes.is_some() {
            view.item.total_bytes = frame.total_bytes;
        }
        if !frame.segments.is_empty() {
            view.item.segments.clone_from(&frame.segments);
        }
        view.item.adaptive_concurrency_cap = frame.adaptive_concurrency_cap;
        if next_status == PersistedStatus::Completed {
            view.item.temp_path = None;
            view.item.file_missing = frame.file_missing;
        } else {
            view.item.file_missing = false;
        }
        view.item.active_workers = view.active_connections();
        if next_status == PersistedStatus::Failed {
            if frame.last_error.is_some() {
                view.item.last_error = frame.last_error.clone();
            }
        } else {
            view.item.last_error = None;
        }

        if next_status == PersistedStatus::Downloading && !view.verifying {
            view.speed_bps = frame.total_speed_bps;
            view.eta_seconds = frame.eta_seconds;
            let now = Instant::now();
            if let Some((prev_at, prev_map)) = self.segment_samples.get_mut(&frame.download_id) {
                let dt = now.saturating_duration_since(*prev_at).as_secs_f64();
                if dt >= 0.05 {
                    view.segment_speeds.clear();
                    for seg in &view.item.segments {
                        if !seg.completed {
                            let prev_w = prev_map
                                .get(&seg.segment_id)
                                .copied()
                                .unwrap_or(seg.start_byte);
                            let delta = seg.written_byte.saturating_sub(prev_w);
                            let bps = (delta as f64 / dt).round().max(0.0) as u64;
                            view.segment_speeds.insert(seg.segment_id, bps);
                        }
                    }
                    prev_map.clear();
                    for seg in &view.item.segments {
                        prev_map.insert(seg.segment_id, seg.written_byte);
                    }
                    *prev_at = now;
                }
            } else {
                let cur_written: BTreeMap<u32, u64> = view
                    .item
                    .segments
                    .iter()
                    .map(|s| (s.segment_id, s.written_byte))
                    .collect();
                self.segment_samples
                    .insert(frame.download_id.clone(), (now, cur_written));
            }
        } else {
            view.speed_bps = 0;
            view.eta_seconds = None;
            view.segment_speeds.clear();
            self.segment_samples.remove(&frame.download_id);
        }

        let state_changed = (next_status, view.verifying, view.item.file_missing)
            != (prev_status, prev_verifying, prev_file_missing);
        let completed = if self.initialized
            && next_status == PersistedStatus::Completed
            && prev_status != PersistedStatus::Completed
        {
            Some(view.item.clone())
        } else {
            None
        };

        self.adjust_status_counts(Some(prev_status), Some(next_status));

        if state_changed {
            self.sort_order();
        }

        (false, completed)
    }

    pub fn get(&self, id: &str) -> Option<&DownloadView> {
        self.items.get(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &DownloadView> {
        self.order.iter().filter_map(|id| self.items.get(id))
    }

    pub fn active_count(&self) -> usize {
        self.active_count
    }

    /// Aggregate live download speed across active downloading rows (excluding verifying rows).
    pub fn aggregate_speed_bps(&self) -> u64 {
        self.items
            .values()
            .filter(|v| v.item.status == PersistedStatus::Downloading && !v.verifying)
            .fold(0u64, |acc, v| acc.saturating_add(v.speed_bps))
    }

    pub fn active_or_queued_count(&self) -> usize {
        self.active_count + self.queued_count
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }
}

pub fn is_pausable_status(status: PersistedStatus) -> bool {
    matches!(
        status,
        PersistedStatus::Downloading | PersistedStatus::Queued
    )
}

pub fn is_resumable_status(status: PersistedStatus) -> bool {
    matches!(status, PersistedStatus::Paused | PersistedStatus::Failed)
}

pub fn filter_view_ids<'a>(
    views: impl IntoIterator<Item = &'a DownloadView>,
    pred: impl Fn(PersistedStatus) -> bool,
) -> Vec<String> {
    views
        .into_iter()
        .filter(|v| pred(v.item.status))
        .map(|v| v.item.id.clone())
        .collect()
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
        .filter(|item| !prev_ids.contains(&item.id) && is_pausable_status(item.status))
        .map(|item| item.id.clone())
        .collect()
}

pub fn run_daemon_check(
    binary_name: &str,
    endpoint: DaemonEndpoint,
    verify_api: bool,
) -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to start check runtime")?;
    let (health, count) = rt.block_on(async {
        let client = DaemonClient::connect_or_spawn(endpoint).await?;
        let health = client.health().await?;
        let count = if verify_api {
            let downloads = client.list_downloads().await?;
            let _settings = client.get_settings().await?;
            Some(downloads.len())
        } else {
            None
        };
        anyhow::Ok((health, count))
    })?;
    match count {
        Some(count) => println!(
            "{binary_name} connected to rustdownload-daemon v{} (status={}, downloads={count})",
            health.version, health.status
        ),
        None => println!(
            "{binary_name} connected to rustdownload-daemon v{} (status={})",
            health.version, health.status
        ),
    }
    Ok(())
}

fn build_http_client(timeout: Duration) -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
        .context("failed to initialize HTTP client")
}

async fn check_health(http: &reqwest::Client, health_url: &str) -> bool {
    let Ok(resp) = http.get(health_url).send().await else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    resp.json::<HealthResponse>()
        .await
        .is_ok_and(|body| body.status == "ok")
}

fn daemon_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "rustdownload-daemon.exe"
    }
    #[cfg(not(windows))]
    {
        "rustdownload-daemon"
    }
}

pub fn resolve_sibling_binary(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return None;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(name);
            if sibling.is_absolute() && sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    #[cfg(unix)]
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            if !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn resolve_daemon_binary(override_path: Option<&Path>) -> anyhow::Result<PathBuf> {
    if let Some(explicit) = override_path {
        return Ok(explicit.to_path_buf());
    }
    if let Ok(env_bin) = std::env::var("RUSTDOWNLOAD_DAEMON_BIN") {
        let trimmed = env_bin.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    resolve_sibling_binary(daemon_binary_name()).ok_or_else(|| {
        anyhow::anyhow!(
            "could not locate {} next to current executable",
            daemon_binary_name()
        )
    })
}

fn spawn_daemon(endpoint: &DaemonEndpoint) -> anyhow::Result<tokio::process::Child> {
    let bin = resolve_daemon_binary(endpoint.daemon_bin.as_deref())?;
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg("--port")
        .arg(endpoint.port.to_string())
        .arg("--config-dir")
        .arg(&endpoint.config_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.spawn().with_context(|| {
        format!(
            "failed to auto-spawn rustdownload-daemon from `{}`",
            bin.display()
        )
    })
}

async fn poll_until<T, Fut>(
    timeout: Duration,
    timeout_msg: impl FnOnce() -> String,
    mut poll: impl FnMut() -> Fut,
) -> anyhow::Result<T>
where
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(val) = poll().await {
            return Ok(val);
        }
        if Instant::now() >= deadline {
            bail!("{}", timeout_msg());
        }
        tokio::time::sleep(SPAWN_POLL_INTERVAL).await;
    }
}

async fn parse_json_response<T: for<'de> Deserialize<'de>>(
    resp: reqwest::Response,
) -> anyhow::Result<T> {
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .context("failed to read response body from rustdownload-daemon")?;

    if !status.is_success() {
        if let Ok(err_body) = serde_json::from_slice::<ErrorBody>(&bytes) {
            bail!("daemon error ({status}): {}", err_body.error);
        }
        let text = String::from_utf8_lossy(&bytes);
        bail!("daemon error ({status}): {}", text.trim());
    }

    serde_json::from_slice(&bytes)
        .context("failed to decode JSON response from rustdownload-daemon")
}

pub fn is_safe_open_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    !text.is_empty()
        && !text.starts_with('-')
        && !text.chars().any(char::is_control)
        && path.is_absolute()
        && path.exists()
}

fn validate_path_segment(label: &str, value: &str) -> anyhow::Result<()> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.chars().any(|c| {
            c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#' | '%')
        })
    {
        bail!("invalid {label}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_ws_message_decodes_all_event_types_with_exact_parity() {
        let progress_json = r#"{"download_id":"dl-1","status":"downloading","downloaded_bytes":512,"total_bytes":1024,"total_speed_bps":256,"eta_seconds":2,"segments":[]}"#;
        assert!(matches!(
            serde_json::from_str::<IncomingWsMessage>(progress_json),
            Ok(IncomingWsMessage::Progress(f)) if f.download_id == "dl-1" && f.downloaded_bytes == 512
        ));

        let pair_json = r#"{"type":"pairing_requested","request_id":"req-1","code":"123456","client_name":"Chrome","origin":"chrome-extension://abc"}"#;
        assert!(matches!(
            serde_json::from_str::<IncomingWsMessage>(pair_json),
            Ok(IncomingWsMessage::PairingRequested(ev))
                if ev.kind == "pairing_requested" && ev.request_id == "req-1" && ev.code == "123456"
        ));

        let resync_json = r#"{"type":"resync"}"#;
        assert!(matches!(
            serde_json::from_str::<IncomingWsMessage>(resync_json),
            Ok(IncomingWsMessage::Control(ev)) if ev.kind == "resync"
        ));

        let shutdown_json = r#"{"type":"shutdown"}"#;
        assert!(matches!(
            serde_json::from_str::<IncomingWsMessage>(shutdown_json),
            Ok(IncomingWsMessage::Control(ev)) if ev.kind == "shutdown"
        ));

        assert!(serde_json::from_str::<IncomingWsMessage>(r#"{"unknown":1}"#).is_err());
        assert!(serde_json::from_str::<IncomingWsMessage>("not json").is_err());
    }

    #[test]
    fn resolve_sibling_binary_never_returns_bare_relative_name() {
        assert_eq!(
            resolve_sibling_binary("definitely-nonexistent-rustdownload-binary-xyz"),
            None
        );
        assert_eq!(resolve_sibling_binary("../evil"), None);
        assert_eq!(resolve_sibling_binary("sub/evil"), None);
        assert_eq!(resolve_sibling_binary("sub\\evil"), None);
        assert_eq!(resolve_sibling_binary(""), None);
    }

    #[test]
    fn apply_progress_resorts_on_state_transitions_and_skips_speed_only_ticks() {
        fn make_item(id: &str, status: PersistedStatus, speed_bps: u64) -> DownloadItem {
            DownloadItem {
                id: id.to_string(),
                url: format!("https://example.com/{id}.bin"),
                filename: format!("{id}.bin"),
                dest_path: PathBuf::from(format!("/tmp/{id}.bin")),
                category: None,
                referer: None,
                resumable: true,
                temp_path: None,
                created_at: 100,
                updated_at: 100,
                status,
                downloaded_bytes: 500,
                total_bytes: Some(1000),
                speed_bps,
                active_workers: 1,
                segments: Vec::new(),
                last_error: None,
                file_missing: false,
                options: DownloadOptions::default(),
                adaptive_concurrency_cap: None,
            }
        }

        let mut model = DownloadTableModel::default();
        model.sync_downloads(vec![
            make_item("dl-a", PersistedStatus::Downloading, 100),
            make_item("dl-b", PersistedStatus::Paused, 0),
        ]);
        model.set_sort(SortColumn::Status, SortDirection::Asc);
        let initial_order: Vec<&str> = model.iter().map(|v| v.item.id.as_str()).collect();
        assert_eq!(initial_order, vec!["dl-a", "dl-b"]);

        // Transition dl-a from Downloading -> Completed; Status Asc must re-sort (Paused < Completed).
        let (needs_refresh, completed) = model.apply_progress(&ProgressFrame {
            download_id: "dl-a".to_string(),
            status: "completed".to_string(),
            downloaded_bytes: 1000,
            total_bytes: Some(1000),
            total_speed_bps: 0,
            eta_seconds: Some(0),
            segments: Vec::new(),
            last_error: None,
            file_missing: false,
            adaptive_concurrency_cap: None,
        });
        assert!(!needs_refresh);
        assert!(completed.is_some());
        let after_complete: Vec<&str> = model.iter().map(|v| v.item.id.as_str()).collect();
        assert_eq!(
            after_complete,
            vec!["dl-b", "dl-a"],
            "apply_progress must re-sort when status transitions"
        );

        // Speed-only tick must NOT re-sort even when sorted by Bandwidth.
        let mut speed_model = DownloadTableModel::default();
        speed_model.sync_downloads(vec![
            make_item("dl-1", PersistedStatus::Downloading, 500),
            make_item("dl-2", PersistedStatus::Downloading, 100),
        ]);
        speed_model.set_sort(SortColumn::Bandwidth, SortDirection::Desc);
        let before_tick: Vec<&str> = speed_model.iter().map(|v| v.item.id.as_str()).collect();
        assert_eq!(before_tick, vec!["dl-1", "dl-2"]);

        speed_model.apply_progress(&ProgressFrame {
            download_id: "dl-2".to_string(),
            status: "downloading".to_string(),
            downloaded_bytes: 700,
            total_bytes: Some(1000),
            total_speed_bps: 9000,
            eta_seconds: Some(1),
            segments: Vec::new(),
            last_error: None,
            file_missing: false,
            adaptive_concurrency_cap: None,
        });
        let after_tick: Vec<&str> = speed_model.iter().map(|v| v.item.id.as_str()).collect();
        assert_eq!(
            after_tick,
            vec!["dl-1", "dl-2"],
            "speed-only progress ticks must not jump rows"
        );
    }

    #[test]
    fn anchored_divider_drag_cascades_and_prevents_overshoot_rebound() {
        // Overshoot past all available right-side slack (124+52+62+92 = 330px), then reverse slightly: must stay clamped.
        let anchor = [96.0, 180.0, 100.0, 118.0, 148.0];
        let max_size = 96.0 + (180.0 - 56.0) + (100.0 - 48.0) + (118.0 - 56.0) + (148.0 - 56.0);
        let at_overshoot = drag_divider_from_anchor(anchor, 1, 500.0, 1040.0)
            .expect("overshoot drag should return clamped widths");
        assert_eq!(at_overshoot[0], max_size);
        assert_eq!(at_overshoot[1..], MIN_METRIC_COLUMN_WIDTHS[1..]);

        let after_small_reverse = drag_divider_from_anchor(anchor, 1, 490.0, 1040.0)
            .expect("reversed overshoot should stay clamped");
        assert_eq!(after_small_reverse, at_overshoot);

        // Once cursor returns within the drag range (+30px), divider follows smoothly.
        let after_return = drag_divider_from_anchor(anchor, 1, 30.0, 1040.0)
            .expect("in-range drag should apply delta");
        assert_eq!(after_return[0], 126.0);
        assert_eq!(after_return[1], 150.0);

        // Zero-delta returns anchor unchanged.
        let zero = drag_divider_from_anchor(anchor, 1, 0.0, 1040.0).expect("zero delta");
        assert!(!metric_widths_changed(anchor, zero));

        // Narrow viewport (<= TABLE_TOTAL_MIN_WIDTH = 344) is non-resizable.
        assert!(!TableColumnLayout::dividers_resizable(300.0));
        assert!(!TableColumnLayout::dividers_resizable(
            TABLE_TOTAL_MIN_WIDTH
        ));
        assert!(TableColumnLayout::dividers_resizable(512.0));
        assert_eq!(drag_divider_from_anchor(anchor, 1, 20.0, 300.0), None);
        assert_eq!(
            drag_divider_from_anchor(anchor, 1, 20.0, TABLE_TOTAL_MIN_WIDTH),
            None
        );

        // Rounded integer widths always sum to exact viewport width with remainder in File Name.
        for avail in [300, 344, 512, 768, 780, 980, 1366, 1920] {
            let layout = TableColumnLayout::compute(avail as f32, anchor);
            let rounded = layout.rounded_widths(avail);
            let sum: i32 = rounded.iter().sum();
            assert_eq!(sum, avail, "rounded_widths({avail}) drifted: {rounded:?}");
            assert!(rounded.iter().all(|&w| w > 0));
        }

        // Hit testing selects the divider within +/-6px and ignores clicks away from dividers.
        let layout = TableColumnLayout::compute(980.0, DEFAULT_METRIC_COLUMN_WIDTHS);
        for idx in 0..METRIC_COLUMN_COUNT {
            let dx = layout.divider_x(idx);
            assert_eq!(layout.hit_test_divider(dx, 6.0), Some(idx));
            assert_eq!(layout.hit_test_divider(dx - 5.9, 6.0), Some(idx));
            assert_eq!(layout.hit_test_divider(dx + 5.9, 6.0), Some(idx));
        }
        assert_eq!(layout.hit_test_divider(200.0, 6.0), None);
    }

    #[test]
    fn batch_mutations_track_counts_revisions_and_case_insensitive_search() {
        let mk = |id: &str, filename: &str, status: PersistedStatus| DownloadItem {
            id: id.to_string(),
            url: format!("https://example.com/{id}.bin"),
            filename: filename.to_string(),
            dest_path: PathBuf::from(format!("/tmp/{id}.bin")),
            category: None,
            referer: None,
            resumable: true,
            temp_path: None,
            created_at: 100,
            updated_at: 100,
            status,
            downloaded_bytes: 500,
            total_bytes: Some(1000),
            speed_bps: 0,
            active_workers: 0,
            segments: Vec::new(),
            last_error: None,
            file_missing: false,
            options: DownloadOptions::default(),
            adaptive_concurrency_cap: None,
        };

        let mut model = DownloadTableModel::default();
        let rev0 = model.order_revision();
        let dl_a = mk(
            "dl-a",
            "Release_Café_2026.TAR.GZ",
            PersistedStatus::Downloading,
        );
        let dl_b = mk("dl-b", "archive-beta.iso", PersistedStatus::Queued);
        let dl_c = mk("dl-c", "done.zip", PersistedStatus::Completed);
        let dl_d = mk("dl-d", "paused.bin", PersistedStatus::Paused);

        model.upsert_items(vec![dl_a, dl_b, dl_c, dl_d]);
        let rev1 = model.order_revision();
        assert!(rev1 > rev0);
        assert_eq!(model.len(), 4);
        assert_eq!(model.active_count(), 1);
        assert_eq!(model.active_or_queued_count(), 2);

        // ASCII and Unicode case-insensitive search match (query_lower contract).
        let view_a = model.get("dl-a").expect("dl-a present");
        assert!(matches_search(view_a, "release_café"));
        assert!(matches_search(view_a, "tar.gz"));
        assert!(matches_search(view_a, "café_2026"));
        assert!(!matches_search(view_a, "missing-token"));
        let view_b = model.get("dl-b").expect("dl-b present");
        assert!(matches_search(view_b, "archive-beta"));
        assert!(matches_search(view_b, ".iso"));
        assert!(!matches_search(view_b, "café"));

        let mut to_remove = HashSet::new();
        to_remove.insert("dl-a".to_string());
        to_remove.insert("dl-b".to_string());
        let removed = model.remove_many(&to_remove);
        assert_eq!(removed, 2);
        assert!(model.order_revision() > rev1);
        assert_eq!(model.len(), 2);
        assert_eq!(model.active_count(), 0);
        assert_eq!(model.active_or_queued_count(), 0);
    }

    #[test]
    fn v081_settings_json_deserializes_with_default_category_folders() {
        let v081_json = r#"{
            "general": {
                "max_connections": 8,
                "max_concurrent_downloads": 3,
                "spawn_mode": "all_at_once",
                "bandwidth_limit_kbps": 0,
                "default_ua": "rustdownload/0.8.1",
                "force_default_ua": false,
                "download_dir": "/tmp/dl",
                "create_category_folders": true,
                "temp_dir": "/tmp/parts",
                "preserve_server_mtime": false,
                "show_completion_dialog": true,
                "show_progress_window": true,
                "autostart": false,
                "close_to_tray": true,
                "check_updates_on_startup": true
            }
        }"#;
        let parsed: Settings =
            serde_json::from_str(v081_json).expect("v0.8.1 settings json must deserialize");
        assert_eq!(
            *parsed.general.category_folders,
            rustdownload_core::CategoryFolders::default()
        );
        assert_eq!(
            parsed.general.target_directory_for("demo.mp4"),
            PathBuf::from("/tmp/dl/Videos")
        );
        assert_eq!(
            parsed.general.target_directory_for("notes.unknown"),
            PathBuf::from("/tmp/dl")
        );
        assert_eq!(
            parsed.general.ui_scale_percent,
            rustdownload_core::UI_SCALE_AUTO
        );
    }

    #[test]
    fn v100_settings_json_deserializes_with_auto_ui_scale() -> anyhow::Result<()> {
        let v100_json = r#"{
            "general": {
                "max_connections": 8,
                "max_concurrent_downloads": 3,
                "spawn_mode": "all_at_once",
                "bandwidth_limit_kbps": 0,
                "default_ua": "rustdownload/1.0.0",
                "force_default_ua": false,
                "download_dir": "/tmp/dl",
                "create_category_folders": false,
                "temp_dir": "/tmp/parts",
                "preserve_server_mtime": false,
                "show_completion_dialog": true,
                "show_progress_window": true,
                "autostart": false,
                "close_to_tray": true,
                "check_updates_on_startup": true
            }
        }"#;
        let parsed: Settings = serde_json::from_str(v100_json)?;
        assert_eq!(
            parsed.general.ui_scale_percent,
            rustdownload_core::UI_SCALE_AUTO
        );

        let dir = tempfile::tempdir()?;
        assert_eq!(
            load_ui_scale_percent(dir.path()),
            rustdownload_core::UI_SCALE_AUTO
        );
        fs::write(dir.path().join("settings.json"), v100_json)?;
        assert_eq!(
            load_ui_scale_percent(dir.path()),
            rustdownload_core::UI_SCALE_AUTO
        );

        let mut custom = Settings::default();
        custom.general.ui_scale_percent = 125;
        fs::write(
            dir.path().join("settings.json"),
            serde_json::to_string(&custom)?,
        )?;
        assert_eq!(load_ui_scale_percent(dir.path()), 125);
        Ok(())
    }
}
