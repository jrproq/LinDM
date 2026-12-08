use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use futures_util::StreamExt;
use lindm_core::api::CancelDownloadRequest;
pub use lindm_core::{
    CancelResponse, CreateDownloadRequest, DownloadItem, HealthResponse, ProgressFrame,
};
use lindm_core::{
    ErrorBody, PairDecisionResponse, PairingRequestedEvent, PersistedStatus, SegmentSnapshot,
    Settings,
};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// Default loopback host for `lindm-daemon`.
pub const DAEMON_HOST: &str = "127.0.0.1";

/// Default loopback port for `lindm-daemon`.
pub const DEFAULT_DAEMON_PORT: u16 = 47291;

/// Filename for the daemon Bearer token inside the config directory.
pub const AUTH_TOKEN_FILENAME: &str = "auth.token";

const SPAWN_WAIT_TIMEOUT: Duration = Duration::from_secs(6);
const SPAWN_POLL_INTERVAL: Duration = Duration::from_millis(80);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const HEALTH_TIMEOUT: Duration = Duration::from_millis(800);
const WS_RECONNECT_DELAY: Duration = Duration::from_secs(2);

/// Connection target and auto-spawn parameters for `lindm-daemon`.
#[derive(Debug, Clone)]
pub struct DaemonEndpoint {
    pub port: u16,
    pub config_dir: PathBuf,
    pub daemon_bin: Option<PathBuf>,
}

impl DaemonEndpoint {
    /// Builds an endpoint from default XDG config paths and `DEFAULT_DAEMON_PORT`.
    pub fn default_local() -> anyhow::Result<Self> {
        Ok(Self {
            port: DEFAULT_DAEMON_PORT,
            config_dir: default_config_dir()?,
            daemon_bin: None,
        })
    }

    /// Base HTTP URL (`http://127.0.0.1:<port>`).
    pub fn base_url(&self) -> String {
        format!("http://{DAEMON_HOST}:{}", self.port)
    }

    /// WebSocket events URL (`ws://127.0.0.1:<port>/api/v1/events`).
    pub fn events_ws_url(&self) -> String {
        format!("ws://{DAEMON_HOST}:{}/api/v1/events", self.port)
    }

    /// Path to `auth.token` inside `config_dir`.
    pub fn token_path(&self) -> PathBuf {
        self.config_dir.join(AUTH_TOKEN_FILENAME)
    }
}

/// Returns the default `lindm` configuration directory (`$XDG_CONFIG_HOME/lindm` or `~/.config/lindm`).
pub fn default_config_dir() -> anyhow::Result<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed).join("lindm"));
        }
    }
    let home = std::env::var("HOME").context("HOME environment variable is not set")?;
    let trimmed = home.trim();
    if trimmed.is_empty() {
        bail!("HOME environment variable is empty");
    }
    Ok(PathBuf::from(trimmed).join(".config").join("lindm"))
}

/// Incoming browser pairing request pushed over `WS /api/v1/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRequest {
    pub request_id: String,
    pub code: String,
    pub client_name: String,
    #[serde(default)]
    pub origin: String,
}

#[derive(Debug, Deserialize)]
struct WsTypeEnvelope {
    #[serde(rename = "type")]
    kind: String,
}

/// Events forwarded from background daemon/WebSocket tasks to the GTK main thread.
#[derive(Debug, Clone)]
pub enum DaemonEvent {
    Connected,
    ClientUpdated(DaemonClient),
    Disconnected(String),
    DownloadsLoaded(Vec<DownloadItem>),
    Progress(ProgressFrame),
    SettingsLoaded(Settings),
    PairingRequested(PairingRequest),
}

/// Authenticated HTTP + WebSocket client for `lindm-daemon`.
#[derive(Debug, Clone)]
pub struct DaemonClient {
    endpoint: DaemonEndpoint,
    token: String,
    http: reqwest::Client,
}

impl DaemonClient {
    /// Connects to a running `lindm-daemon`, auto-spawning it first if `/health` fails.
    pub async fn connect_or_spawn(endpoint: DaemonEndpoint) -> anyhow::Result<Self> {
        let probe_http = build_http_client(HEALTH_TIMEOUT)?;
        let health_url = format!("{}/health", endpoint.base_url());

        if !check_health(&probe_http, &health_url).await {
            spawn_daemon(&endpoint)?;
            wait_for_health(&probe_http, &health_url, SPAWN_WAIT_TIMEOUT).await?;
        }

        let token = wait_for_token(&endpoint.token_path(), SPAWN_WAIT_TIMEOUT).await?;
        Self::with_token(endpoint, token)
    }

    /// Constructs a client for an already-running daemon with a known Bearer token.
    pub fn with_token(endpoint: DaemonEndpoint, token: String) -> anyhow::Result<Self> {
        let http = build_http_client(HTTP_TIMEOUT)?;
        Ok(Self {
            endpoint,
            token,
            http,
        })
    }

    /// Returns the configured daemon endpoint.
    pub fn endpoint(&self) -> &DaemonEndpoint {
        &self.endpoint
    }

    /// Returns the daemon Bearer token currently held by this client.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Queries `GET /health`.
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

    /// Queries `GET /api/v1/downloads`.
    pub async fn list_downloads(&self) -> anyhow::Result<Vec<DownloadItem>> {
        let url = format!("{}/api/v1/downloads", self.endpoint.base_url());
        let resp = self
            .http
            .get(&url)
            .headers(self.auth_headers()?)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        parse_json_response(resp).await
    }

    /// Calls `POST /api/v1/downloads`.
    pub async fn create_download(
        &self,
        req: &CreateDownloadRequest,
    ) -> anyhow::Result<DownloadItem> {
        let url = format!("{}/api/v1/downloads", self.endpoint.base_url());
        let resp = self
            .http
            .post(&url)
            .headers(self.auth_headers()?)
            .json(req)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        parse_json_response(resp).await
    }

    /// Calls `POST /api/v1/downloads/:id/pause`.
    pub async fn pause_download(&self, id: &str) -> anyhow::Result<DownloadItem> {
        let url = format!("{}/api/v1/downloads/{id}/pause", self.endpoint.base_url());
        let resp = self
            .http
            .post(&url)
            .headers(self.auth_headers()?)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        parse_json_response(resp).await
    }

    /// Calls `POST /api/v1/downloads/:id/resume`.
    pub async fn resume_download(&self, id: &str) -> anyhow::Result<DownloadItem> {
        let url = format!("{}/api/v1/downloads/{id}/resume", self.endpoint.base_url());
        let resp = self
            .http
            .post(&url)
            .headers(self.auth_headers()?)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        parse_json_response(resp).await
    }

    /// Calls `POST /api/v1/downloads/:id/cancel` (pauses if active, deletes partial file & record).
    pub async fn cancel_download(&self, id: &str) -> anyhow::Result<CancelResponse> {
        self.cancel_download_with_options(id, false).await
    }

    /// Calls `POST /api/v1/downloads/:id/cancel`, optionally deleting a completed file from disk.
    pub async fn cancel_download_with_options(
        &self,
        id: &str,
        delete_file: bool,
    ) -> anyhow::Result<CancelResponse> {
        let url = format!("{}/api/v1/downloads/{id}/cancel", self.endpoint.base_url());
        let resp = self
            .http
            .post(&url)
            .headers(self.auth_headers()?)
            .json(&CancelDownloadRequest { delete_file })
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        parse_json_response(resp).await
    }

    /// Calls `GET /api/v1/settings`.
    pub async fn get_settings(&self) -> anyhow::Result<Settings> {
        let url = format!("{}/api/v1/settings", self.endpoint.base_url());
        let resp = self
            .http
            .get(&url)
            .headers(self.auth_headers()?)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        parse_json_response(resp).await
    }

    /// Calls `PUT /api/v1/settings`.
    pub async fn update_settings(&self, settings: &Settings) -> anyhow::Result<Settings> {
        let url = format!("{}/api/v1/settings", self.endpoint.base_url());
        let resp = self
            .http
            .put(&url)
            .headers(self.auth_headers()?)
            .json(settings)
            .send()
            .await
            .with_context(|| format!("PUT {url} failed"))?;
        parse_json_response(resp).await
    }

    /// Calls `POST /api/v1/pair/approve/:request_id`.
    pub async fn approve_pairing(&self, request_id: &str) -> anyhow::Result<()> {
        let url = format!(
            "{}/api/v1/pair/approve/{request_id}",
            self.endpoint.base_url()
        );
        let resp = self
            .http
            .post(&url)
            .headers(self.auth_headers()?)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let _: PairDecisionResponse = parse_json_response(resp).await?;
        Ok(())
    }

    /// Calls `POST /api/v1/pair/deny/:request_id`.
    pub async fn deny_pairing(&self, request_id: &str) -> anyhow::Result<()> {
        let url = format!("{}/api/v1/pair/deny/{request_id}", self.endpoint.base_url());
        let resp = self
            .http
            .post(&url)
            .headers(self.auth_headers()?)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let _: PairDecisionResponse = parse_json_response(resp).await?;
        Ok(())
    }

    /// Runs a reconnecting WebSocket subscriber for `WS /api/v1/events`.
    pub async fn run_events_loop(self, tx: mpsc::UnboundedSender<DaemonEvent>) {
        let endpoint = self.endpoint.clone();
        Self::run_events_loop_from_endpoint(endpoint, Some(self), tx).await;
    }

    /// Runs a reconnecting WebSocket subscriber starting from an endpoint (connecting or
    /// auto-spawning `lindm-daemon` if `initial` is `None` or after any disconnect).
    pub async fn run_events_loop_from_endpoint(
        endpoint: DaemonEndpoint,
        mut client: Option<DaemonClient>,
        tx: mpsc::UnboundedSender<DaemonEvent>,
    ) {
        loop {
            if tx.is_closed() {
                return;
            }

            let active = match client.take() {
                Some(existing) => existing,
                None => match DaemonClient::connect_or_spawn(endpoint.clone()).await {
                    Ok(reconnected) => {
                        if tx.send(DaemonEvent::ClientUpdated(reconnected.clone())).is_err() {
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
                },
            };

            match active.connect_ws_once(&tx).await {
                Ok(()) => {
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
    ) -> anyhow::Result<()> {
        let ws_url = self.endpoint.events_ws_url();
        let mut req = ws_url
            .into_client_request()
            .context("failed to build WebSocket request")?;
        let auth_val = HeaderValue::from_str(&format!("Bearer {}", self.token))
            .context("invalid auth token header value")?;
        req.headers_mut().insert(AUTHORIZATION, auth_val);

        let (mut ws_stream, _) = tokio_tungstenite::connect_async(req)
            .await
            .context("failed to connect to daemon event stream")?;

        let _ = tx.send(DaemonEvent::Connected);
        if let Ok(downloads) = self.list_downloads().await {
            let _ = tx.send(DaemonEvent::DownloadsLoaded(downloads));
        }
        if let Ok(settings) = self.get_settings().await {
            let _ = tx.send(DaemonEvent::SettingsLoaded(settings));
        }

        while let Some(msg) = ws_stream.next().await {
            if tx.is_closed() {
                break;
            }
            match msg {
                Ok(WsMessage::Text(text)) => {
                    if let Ok(frame) = serde_json::from_str::<ProgressFrame>(&text) {
                        if tx.send(DaemonEvent::Progress(frame)).is_err() {
                            break;
                        }
                    } else if let Ok(ev) = serde_json::from_str::<PairingRequestedEvent>(&text) {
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
                    } else if let Ok(ev) = serde_json::from_str::<WsTypeEnvelope>(&text) {
                        if ev.kind == "resync" {
                            if let Ok(downloads) = self.list_downloads().await {
                                if tx.send(DaemonEvent::DownloadsLoaded(downloads)).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
                Ok(WsMessage::Close(_)) => break,
                Ok(_) => {}
                Err(err) => return Err(err).context("WebSocket read error"),
            }
        }

        Ok(())
    }

    fn auth_headers(&self) -> anyhow::Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        let val = HeaderValue::from_str(&format!("Bearer {}", self.token))
            .context("invalid Bearer auth header value")?;
        headers.insert(AUTHORIZATION, val);
        Ok(headers)
    }
}

/// Live UI view model for a single download row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadView {
    pub item: DownloadItem,
    pub speed_bps: u64,
    pub eta_seconds: Option<u64>,
    pub verifying: bool,
}

impl DownloadView {
    /// Creates a view row from a REST `DownloadItem`.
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
        }
    }

    /// Progress fraction in `[0.0, 1.0]`, or `None` when total size is unknown and not completed.
    pub fn progress_fraction(&self) -> Option<f64> {
        if self.item.status == PersistedStatus::Completed {
            return Some(1.0);
        }
        let total = self.item.total_bytes?;
        if total == 0 {
            return Some(0.0);
        }
        Some((self.item.downloaded_bytes as f64 / total as f64).clamp(0.0, 1.0))
    }

    /// Number of active (incomplete) connections/segments while downloading.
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

/// Pure-Rust table model tracking live downloads and detecting completion transitions.
#[derive(Debug, Default)]
pub struct DownloadTableModel {
    order: Vec<String>,
    items: BTreeMap<String, DownloadView>,
    initialized: bool,
}

impl DownloadTableModel {
    /// Replaces the tracked set from a full `GET /api/v1/downloads` snapshot.
    ///
    /// Returns items that transitioned into `Completed` after initial load.
    pub fn sync_downloads(&mut self, incoming: Vec<DownloadItem>) -> Vec<DownloadItem> {
        let mut newly_completed = Vec::new();
        let mut next_order = Vec::with_capacity(incoming.len());
        let mut next_items = BTreeMap::new();

        for item in incoming {
            let prev = self.items.get(&item.id);
            let prev_status = prev.map(|v| v.item.status);
            if self.initialized
                && item.status == PersistedStatus::Completed
                && prev_status.is_some_and(|s| s != PersistedStatus::Completed)
            {
                newly_completed.push(item.clone());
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

            let verifying =
                prev.is_some_and(|old| old.verifying && item.status == PersistedStatus::Downloading);
            next_order.push(item.id.clone());
            next_items.insert(
                item.id.clone(),
                DownloadView {
                    item,
                    speed_bps,
                    eta_seconds,
                    verifying,
                },
            );
        }

        self.order = next_order;
        self.items = next_items;
        self.initialized = true;
        newly_completed
    }

    /// Upserts a single `DownloadItem` (e.g. after `Add`, `Pause`, or `Resume`).
    pub fn upsert_item(&mut self, item: DownloadItem) -> Option<DownloadItem> {
        let mut newly_completed = None;
        if let Some(existing) = self.items.get_mut(&item.id) {
            if self.initialized
                && item.status == PersistedStatus::Completed
                && existing.item.status != PersistedStatus::Completed
            {
                newly_completed = Some(item.clone());
            }
            if item.status != PersistedStatus::Downloading {
                existing.speed_bps = 0;
                existing.eta_seconds = None;
                existing.verifying = false;
            }
            existing.item = item;
        } else {
            let id = item.id.clone();
            self.order.insert(0, id.clone());
            self.items.insert(id, DownloadView::from_item(item));
        }
        newly_completed
    }

    /// Removes a download by ID (e.g. after cancel/delete).
    pub fn remove(&mut self, id: &str) -> bool {
        self.order.retain(|existing| existing != id);
        self.items.remove(id).is_some()
    }

    /// Applies a live WebSocket `ProgressFrame`.
    ///
    /// Returns `(needs_full_refresh, newly_completed_item)`.
    pub fn apply_progress(&mut self, frame: &ProgressFrame) -> (bool, Option<DownloadItem>) {
        if frame.status == "cancelled" {
            self.remove(&frame.download_id);
            return (false, None);
        }

        let Some(view) = self.items.get_mut(&frame.download_id) else {
            // Download was added externally (e.g. from browser extension); trigger a REST sync.
            return (true, None);
        };

        let prev_status = view.item.status;
        view.verifying = frame.status == "verifying";
        if let Some(parsed) = parse_status_str(&frame.status) {
            view.item.status = parsed;
        }
        view.item.downloaded_bytes = frame.downloaded_bytes;
        if frame.total_bytes.is_some() {
            view.item.total_bytes = frame.total_bytes;
        }
        if !frame.segments.is_empty() {
            view.item.segments = frame.segments.clone();
        }
        view.item.active_workers = view.active_connections();
        if view.item.status == PersistedStatus::Failed {
            if frame.last_error.is_some() {
                view.item.last_error = frame.last_error.clone();
            }
        } else {
            view.item.last_error = None;
        }

        if view.item.status == PersistedStatus::Downloading && !view.verifying {
            view.speed_bps = frame.total_speed_bps;
            view.eta_seconds = frame.eta_seconds;
        } else {
            view.speed_bps = 0;
            view.eta_seconds = None;
        }

        let completed = if self.initialized
            && view.item.status == PersistedStatus::Completed
            && prev_status != PersistedStatus::Completed
        {
            Some(view.item.clone())
        } else {
            None
        };

        (false, completed)
    }

    /// Returns a tracked download view by ID.
    pub fn get(&self, id: &str) -> Option<&DownloadView> {
        self.items.get(id)
    }

    /// Iterates tracked downloads in display order.
    pub fn iter(&self) -> impl Iterator<Item = &DownloadView> {
        self.order.iter().filter_map(|id| self.items.get(id))
    }

    /// Number of currently active (downloading) entries.
    pub fn active_count(&self) -> usize {
        self.items
            .values()
            .filter(|v| v.item.status == PersistedStatus::Downloading)
            .count()
    }

    /// Total number of tracked downloads.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether no downloads are currently tracked.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Computes the completion fraction `[0.0, 1.0]` of an individual byte-range segment.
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

/// Formats a byte count into a compact human-readable string (`B`, `KB`, `MB`, `GB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats transfer speed in bytes/sec (`—` when idle).
pub fn format_speed(bps: u64) -> String {
    if bps == 0 {
        "—".to_string()
    } else {
        format!("{}/s", format_bytes(bps))
    }
}

/// Formats ETA seconds into `HH:MM:SS` / `MM:SS` / `Xs` (`—` when unknown).
pub fn format_eta(eta_seconds: Option<u64>) -> String {
    let Some(secs) = eta_seconds else {
        return "—".to_string();
    };
    if secs >= 3600 {
        format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else if secs >= 60 {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// Formats download status and progress percentage for the table column.
pub fn format_status_label(view: &DownloadView) -> String {
    if view.verifying {
        return "Verifying…".to_string();
    }
    match view.item.status {
        PersistedStatus::Queued => "Queued".to_string(),
        PersistedStatus::Downloading => match view.progress_fraction() {
            Some(frac) => format!("{:.1}%", frac * 100.0),
            None => format_bytes(view.item.downloaded_bytes),
        },
        PersistedStatus::Paused => match view.progress_fraction() {
            Some(frac) => format!("Paused ({:.0}%)", frac * 100.0),
            None => "Paused".to_string(),
        },
        PersistedStatus::Completed => "Completed".to_string(),
        PersistedStatus::Failed => "Failed".to_string(),
    }
}

fn parse_status_str(raw: &str) -> Option<PersistedStatus> {
    match raw {
        "queued" => Some(PersistedStatus::Queued),
        "downloading" | "verifying" => Some(PersistedStatus::Downloading),
        "paused" => Some(PersistedStatus::Paused),
        "completed" => Some(PersistedStatus::Completed),
        "failed" => Some(PersistedStatus::Failed),
        _ => None,
    }
}

fn build_http_client(timeout: Duration) -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
        .context("failed to initialize HTTP client")
}

async fn check_health(http: &reqwest::Client, health_url: &str) -> bool {
    matches!(http.get(health_url).send().await, Ok(resp) if resp.status().is_success())
}

fn resolve_daemon_binary(override_path: Option<&Path>) -> PathBuf {
    if let Some(explicit) = override_path {
        return explicit.to_path_buf();
    }
    if let Ok(env_bin) = std::env::var("LINDM_DAEMON_BIN") {
        let trimmed = env_bin.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("lindm-daemon");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from("lindm-daemon")
}

fn spawn_daemon(endpoint: &DaemonEndpoint) -> anyhow::Result<()> {
    let bin = resolve_daemon_binary(endpoint.daemon_bin.as_deref());
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg("--port")
        .arg(endpoint.port.to_string())
        .arg("--config-dir")
        .arg(&endpoint.config_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "failed to auto-spawn lindm-daemon from `{}`",
            bin.display()
        )
    })?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

async fn wait_for_health(
    http: &reqwest::Client,
    health_url: &str,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if check_health(http, health_url).await {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for lindm-daemon at {health_url}");
        }
        tokio::time::sleep(SPAWN_POLL_INTERVAL).await;
    }
}

async fn wait_for_token(token_path: &Path, timeout: Duration) -> anyhow::Result<String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(raw) = fs::read_to_string(token_path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out waiting for daemon auth token at {}",
                token_path.display()
            );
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
