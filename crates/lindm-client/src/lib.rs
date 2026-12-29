use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use chrono::{Datelike, Local, TimeZone, Timelike};
use futures_util::StreamExt;
use lindm_core::api::CancelDownloadRequest;
use lindm_core::{
    validate_download_url, CancelResponse, ErrorBody, HealthResponse, PairDecisionResponse,
    PairingRequestedEvent, PersistedStatus, SegmentSnapshot, Settings, UpdateDownloadUrlRequest,
};
pub use lindm_core::{
    CreateDownloadRequest, DownloadItem, DownloadOptions, ProgressFrame, UpdateCheckResponse,
    AUTH_TOKEN_FILENAME, DEFAULT_PORT, EXTENSION_TOKEN_FILENAME,
};
use reqwest::header::{HeaderValue, AUTHORIZATION};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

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
    ("GitHub Repository", "https://github.com/jrproq/LinDM"),
    ("Releases", "https://github.com/jrproq/LinDM/releases"),
    ("Report an Issue", "https://github.com/jrproq/LinDM/issues"),
    (
        "Privacy Policy",
        "https://jrproq.github.io/LinDM/privacy.html",
    ),
];

pub const UI_THEME_FILENAME: &str = "ui-theme.txt";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiTheme {
    #[default]
    Light,
    Dark,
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
        } else if trimmed.eq_ignore_ascii_case("system") {
            Self::System
        } else {
            Self::Light
        }
    }
}

pub fn load_ui_theme(config_dir: &Path) -> UiTheme {
    fs::read_to_string(config_dir.join(UI_THEME_FILENAME))
        .map(|raw| UiTheme::parse(&raw))
        .unwrap_or(UiTheme::Light)
}

pub fn save_ui_theme(config_dir: &Path, theme: UiTheme) -> std::io::Result<()> {
    fs::create_dir_all(config_dir)?;
    fs::write(config_dir.join(UI_THEME_FILENAME), theme.as_str())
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

pub fn reset_divider_metrics(
    metric_widths: &mut [f32; METRIC_COLUMN_COUNT],
    divider_idx: usize,
) -> bool {
    if divider_idx == 0 {
        metric_widths[0] = DEFAULT_METRIC_COLUMN_WIDTHS[0];
        true
    } else if divider_idx < METRIC_COLUMN_COUNT {
        metric_widths[divider_idx - 1] = DEFAULT_METRIC_COLUMN_WIDTHS[divider_idx - 1];
        metric_widths[divider_idx] = DEFAULT_METRIC_COLUMN_WIDTHS[divider_idx];
        true
    } else {
        false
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
            std::env::var("LINDM_PORT").ok().as_deref(),
            std::env::var("LINDM_CONFIG_DIR").ok().as_deref(),
        )
    }

    pub fn from_raw_env(raw_port: Option<&str>, raw_dir: Option<&str>) -> anyhow::Result<Self> {
        let port_str = raw_port.and_then(non_empty_trimmed);
        let config_dir = raw_dir.and_then(non_empty_trimmed).map(PathBuf::from);
        let custom_target = port_str.is_some() || config_dir.is_some();
        let port = match port_str {
            Some(raw) => raw
                .parse::<u16>()
                .with_context(|| format!("invalid LINDM_PORT value `{raw}`"))?,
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
    lindm_core::try_default_config_dir().map_err(anyhow::Error::from)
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
                    bail!("lindm-daemon exited early ({status}) before becoming ready at {health_url}");
                }
                if Instant::now() >= deadline {
                    tokio::spawn(async move {
                        let _ = child.wait().await;
                    });
                    bail!("timed out waiting for lindm-daemon at {health_url}");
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

fn contains_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle_lower.as_bytes();
        if n.len() > h.len() {
            return false;
        }
        let first_lo = n[0].to_ascii_lowercase();
        let first_hi = first_lo.to_ascii_uppercase();
        let limit = h.len() - n.len();
        let mut i = 0;
        while i <= limit {
            let b = h[i];
            if (b == first_lo || b == first_hi) && h[i..i + n.len()].eq_ignore_ascii_case(n) {
                return true;
            }
            i += 1;
        }
        return false;
    }
    haystack.to_lowercase().contains(needle_lower)
}

pub fn matches_search(view: &DownloadView, query_lower: &str) -> bool {
    query_lower.is_empty()
        || contains_ignore_case(&view.item.filename, query_lower)
        || contains_ignore_case(&view.item.url, query_lower)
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SegmentBarSlice {
    pub start_frac: f64,
    pub span_frac: f64,
    pub fill_frac: f64,
    pub completed: bool,
}

pub fn segment_bar_slices(
    segs: &[SegmentSnapshot],
    total_bytes: Option<u64>,
) -> Vec<SegmentBarSlice> {
    if segs.is_empty() || total_bytes == Some(0) {
        return Vec::new();
    }
    let Some(total) = total_bytes
        .filter(|&t| t > 0)
        .or_else(|| segs.iter().map(|s| s.end_byte).max().filter(|&m| m > 0))
    else {
        return Vec::new();
    };
    let total_f = total as f64;
    let mut slices: Vec<SegmentBarSlice> = segs
        .iter()
        .filter(|seg| seg.end_byte > seg.start_byte)
        .map(|seg| {
            let start_frac = (seg.start_byte as f64 / total_f).clamp(0.0, 1.0);
            let span_frac = ((seg.end_byte - seg.start_byte) as f64 / total_f)
                .clamp(0.0, (1.0 - start_frac).max(0.0));
            let fill_frac = (span_frac * segment_fraction(seg)).clamp(0.0, span_frac);
            SegmentBarSlice {
                start_frac,
                span_frac,
                fill_frac,
                completed: seg.completed,
            }
        })
        .collect();
    slices.sort_by(|a, b| a.start_frac.total_cmp(&b.start_frac));
    slices
}

pub fn segment_fraction(seg: &SegmentSnapshot) -> f64 {
    if seg.completed {
        return 1.0;
    }
    let span = seg.end_byte.saturating_sub(seg.start_byte);
    if span == 0 {
        return 0.0;
    }
    let done = seg.written_byte.saturating_sub(seg.start_byte);
    (done as f64 / span as f64).clamp(0.0, 1.0)
}

fn format_bytes_with(bytes: u64, sub_gb_decimals: usize) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.*} MB", sub_gb_decimals, b / MB)
    } else if b >= KB {
        format!("{:.*} KB", sub_gb_decimals, b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_bytes(bytes: u64) -> String {
    format_bytes_with(bytes, 1)
}

pub fn format_bytes_precise(bytes: u64) -> String {
    format_bytes_with(bytes, 2)
}

pub fn format_with_commas(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub fn format_exact_bytes(bytes: u64) -> String {
    format!(
        "{} bytes ({})",
        format_with_commas(bytes),
        format_bytes_precise(bytes)
    )
}

pub fn sanitize_progress_fraction(frac: f64) -> Option<f64> {
    frac.is_finite().then(|| frac.clamp(0.0, 1.0))
}

pub fn format_speed(bps: u64) -> String {
    if bps == 0 {
        "-".to_string()
    } else {
        format!("{}/s", format_bytes(bps))
    }
}

pub fn format_speed_precise(bps: u64) -> String {
    if bps == 0 {
        "-".to_string()
    } else {
        format!("{}/s", format_bytes_precise(bps))
    }
}

pub fn format_eta_verbose(eta_seconds: Option<u64>) -> String {
    let Some(secs) = eta_seconds else {
        return "-".to_string();
    };
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if hours > 0 {
        format!("{hours} hr {mins} min")
    } else if mins > 0 {
        format!("{mins} min {rem} sec")
    } else {
        format!("{rem} sec")
    }
}

pub fn format_progress_window_title(view: &DownloadView) -> String {
    match view.progress_fraction() {
        Some(frac) => format!(
            "{:.0}% {}",
            (frac * 100.0).clamp(0.0, 100.0),
            view.item.filename
        ),
        None => view.item.filename.clone(),
    }
}

fn civil_datetime_from_unix(unix_secs: i64) -> (i64, u64, u64, i64, i64, i64) {
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    (year, m, d, hour, minute, second)
}

pub fn format_timestamp_utc(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "-".to_string();
    }
    let (year, m, d, hour, minute, second) = civil_datetime_from_unix(unix_secs);
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02} UTC")
}

pub fn format_timestamp_local(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "-".to_string();
    }
    if let Some(dt) = Local.timestamp_opt(unix_secs, 0).earliest() {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        )
    } else {
        format_timestamp_utc(unix_secs)
    }
}

fn cmp_case_insensitive(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        for (&ba, &bb) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
            match ba.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase()) {
                std::cmp::Ordering::Equal => continue,
                ord => return ord,
            }
        }
        return a.len().cmp(&b.len()).then_with(|| a.cmp(b));
    }
    let mut ia = a.chars().flat_map(char::to_lowercase);
    let mut ib = b.chars().flat_map(char::to_lowercase);
    loop {
        match (ia.next(), ib.next()) {
            (Some(ca), Some(cb)) => match ca.cmp(&cb) {
                std::cmp::Ordering::Equal => continue,
                ord => return ord,
            },
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, None) => return a.cmp(b),
        }
    }
}

fn status_sort_key(view: &DownloadView) -> (u8, i64) {
    let group = if view.verifying {
        0
    } else {
        match view.item.status {
            PersistedStatus::Downloading => 1,
            PersistedStatus::Queued => 2,
            PersistedStatus::Paused => 3,
            PersistedStatus::Failed => 4,
            PersistedStatus::Completed if view.item.file_missing => 5,
            PersistedStatus::Completed => 6,
        }
    };
    let progress_bps = view
        .progress_fraction()
        .map_or(-1, |frac| (frac * 10_000.0).round() as i64);
    (group, progress_bps)
}

fn effective_speed_bps(view: &DownloadView) -> u64 {
    if view.item.status == PersistedStatus::Downloading && !view.verifying {
        view.speed_bps
    } else {
        0
    }
}

fn effective_eta_seconds(view: &DownloadView) -> Option<u64> {
    if view.item.status == PersistedStatus::Downloading && !view.verifying {
        view.eta_seconds
    } else {
        None
    }
}

pub fn compare_download_views(
    va: &DownloadView,
    vb: &DownloadView,
    column: SortColumn,
    direction: SortDirection,
) -> std::cmp::Ordering {
    // Keep downloads without an active ETA at the bottom regardless of sort direction.
    if column == SortColumn::RemainingTime {
        return match (effective_eta_seconds(va), effective_eta_seconds(vb)) {
            (Some(a), Some(b)) => match direction {
                SortDirection::Asc => a.cmp(&b),
                SortDirection::Desc => b.cmp(&a),
            },
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
    }

    let asc_ord = match column {
        SortColumn::FileName => cmp_case_insensitive(&va.item.filename, &vb.item.filename),
        SortColumn::Size => va
            .item
            .total_bytes
            .unwrap_or(va.item.downloaded_bytes)
            .cmp(&vb.item.total_bytes.unwrap_or(vb.item.downloaded_bytes))
            .then_with(|| va.item.downloaded_bytes.cmp(&vb.item.downloaded_bytes)),
        SortColumn::Status => status_sort_key(va).cmp(&status_sort_key(vb)),
        SortColumn::Bandwidth => effective_speed_bps(va).cmp(&effective_speed_bps(vb)),
        SortColumn::RemainingTime => std::cmp::Ordering::Equal,
        SortColumn::LastTry => last_try_timestamp(&va.item)
            .cmp(&last_try_timestamp(&vb.item))
            .then_with(|| va.item.created_at.cmp(&vb.item.created_at)),
    };

    match direction {
        SortDirection::Asc => asc_ord,
        SortDirection::Desc => asc_ord.reverse(),
    }
}

pub fn last_try_timestamp(item: &DownloadItem) -> i64 {
    item.updated_at.max(item.created_at)
}

pub fn format_table_size(view: &DownloadView) -> String {
    match view.item.total_bytes {
        Some(total) => format_bytes(total),
        None if view.item.downloaded_bytes > 0
            || view.item.status == PersistedStatus::Completed =>
        {
            format_bytes(view.item.downloaded_bytes)
        }
        None => "-".to_string(),
    }
}

pub fn format_table_status(view: &DownloadView) -> String {
    if view.verifying {
        return "Verifying...".to_string();
    }
    match view.item.status {
        PersistedStatus::Completed => {
            if view.item.file_missing {
                "File missing".to_string()
            } else {
                "Complete".to_string()
            }
        }
        PersistedStatus::Downloading => match view.progress_fraction() {
            Some(frac) => format!("Downloading ({:.1}%)", (frac * 100.0).clamp(0.0, 100.0)),
            None => "Downloading".to_string(),
        },
        PersistedStatus::Paused => match view.progress_fraction() {
            Some(frac) => format!("Paused ({:.0}%)", (frac * 100.0).clamp(0.0, 100.0)),
            None => "Paused".to_string(),
        },
        PersistedStatus::Queued => "Queued".to_string(),
        PersistedStatus::Failed => "Failed".to_string(),
    }
}

pub fn format_bandwidth(view: &DownloadView) -> String {
    if view.item.status == PersistedStatus::Downloading && !view.verifying && view.speed_bps > 0 {
        format!("{}/s", format_bytes(view.speed_bps))
    } else {
        String::new()
    }
}

pub fn format_remaining_time(view: &DownloadView) -> String {
    if view.item.status != PersistedStatus::Downloading || view.verifying {
        return String::new();
    }
    let Some(secs) = view.eta_seconds else {
        return String::new();
    };
    if secs >= 3600 {
        format!(
            "{:02}:{:02}:{:02}",
            secs / 3600,
            (secs % 3600) / 60,
            secs % 60
        )
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

pub fn format_last_try_with_offset(unix_secs: i64, utc_offset_secs: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if unix_secs <= 0 {
        return String::new();
    }
    let adjusted = unix_secs.saturating_add(utc_offset_secs);
    let (_year, m, d, hour, minute, second) = civil_datetime_from_unix(adjusted);
    let month = m
        .checked_sub(1)
        .and_then(|idx| MONTHS.get(idx as usize))
        .copied()
        .unwrap_or("Jan");
    format!("{month} {d:02} {hour:02}:{minute:02}:{second:02}")
}

pub fn format_last_try(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return String::new();
    }
    format_last_try_with_offset(unix_secs, local_utc_offset_secs(unix_secs))
}

fn local_utc_offset_secs(unix_secs: i64) -> i64 {
    Local
        .timestamp_opt(unix_secs, 0)
        .earliest()
        .map_or(0, |dt| i64::from(dt.offset().local_minus_utc()))
}

pub fn completion_dialog_subtitle(item: &DownloadItem) -> String {
    let size = format_bytes(item.total_bytes.unwrap_or(item.downloaded_bytes));
    format!("{size} | Saved to {}", item.dest_path.display())
}

pub fn middle_truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars < 5 {
        return text.to_string();
    }
    let keep = max_chars - 3;
    let head_len = keep / 2;
    let tail_len = keep - head_len;
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text.chars().skip(count.saturating_sub(tail_len)).collect();
    format!("{head}...{tail}")
}

/// Maps raw transport/daemon disconnect errors into concise user-facing text
/// without leaking loopback endpoint URLs or repeating "Disconnected".
pub fn sanitize_disconnect_message(reason: &str) -> String {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("127.0.0.1")
        || lower.contains("localhost")
        || lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("ws://")
        || lower.contains("connection refused")
        || lower.contains("error sending request")
    {
        return "Background service unavailable; retrying...".to_string();
    }
    let trimmed = reason.trim();
    if trimmed.is_empty() || trimmed.to_ascii_lowercase().starts_with("disconnected") {
        "Background service unavailable; retrying...".to_string()
    } else {
        format!("{trimmed}; retrying...")
    }
}

pub fn format_progress_status(view: &DownloadView) -> String {
    if view.verifying {
        return "Verifying...".to_string();
    }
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
}

pub fn format_progress_file_size(total_bytes: Option<u64>) -> String {
    match total_bytes {
        Some(total) => format_bytes_precise(total),
        None => "Unknown".to_string(),
    }
}

pub fn format_progress_downloaded(view: &DownloadView) -> String {
    match view.progress_fraction() {
        Some(frac) => format!(
            "{} ({:.2}%)",
            format_bytes_precise(view.item.downloaded_bytes),
            (frac * 100.0).clamp(0.0, 100.0)
        ),
        None => format_bytes_precise(view.item.downloaded_bytes),
    }
}

pub fn format_properties_file_size(item: &DownloadItem) -> String {
    match item.total_bytes {
        Some(total) => format_exact_bytes(total),
        None if item.downloaded_bytes > 0 => format!(
            "Unknown ({} downloaded)",
            format_exact_bytes(item.downloaded_bytes)
        ),
        None => "Unknown".to_string(),
    }
}

pub fn format_properties_status(item: &DownloadItem) -> &'static str {
    match item.status {
        PersistedStatus::Completed if item.file_missing => "File missing",
        PersistedStatus::Completed => "Completed",
        PersistedStatus::Downloading => "Downloading",
        PersistedStatus::Queued => "Queued",
        PersistedStatus::Paused => "Paused",
        PersistedStatus::Failed => "Failed",
    }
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
            "{binary_name} connected to lindm-daemon v{} (status={}, downloads={count})",
            health.version, health.status
        ),
        None => println!(
            "{binary_name} connected to lindm-daemon v{} (status={})",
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
        "lindm-daemon.exe"
    }
    #[cfg(not(windows))]
    {
        "lindm-daemon"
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
    if let Ok(env_bin) = std::env::var("LINDM_DAEMON_BIN") {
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

    cmd.spawn()
        .with_context(|| format!("failed to auto-spawn lindm-daemon from `{}`", bin.display()))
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
        .context("failed to read response body from lindm-daemon")?;

    if !status.is_success() {
        if let Ok(err_body) = serde_json::from_slice::<ErrorBody>(&bytes) {
            bail!("daemon error ({status}): {}", err_body.error);
        }
        let text = String::from_utf8_lossy(&bytes);
        bail!("daemon error ({status}): {}", text.trim());
    }

    serde_json::from_slice(&bytes).context("failed to decode JSON response from lindm-daemon")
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
            resolve_sibling_binary("definitely-nonexistent-lindm-binary-xyz"),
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
}
