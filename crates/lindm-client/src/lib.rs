use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use futures_util::StreamExt;
use lindm_core::api::CancelDownloadRequest;
use lindm_core::{
    validate_download_url, ErrorBody, PairDecisionResponse, PairingRequestedEvent, PersistedStatus,
    SegmentSnapshot, Settings,
};
pub use lindm_core::{
    CancelResponse, CreateDownloadRequest, DownloadItem, HealthResponse, ProgressFrame,
    SegmentProgress, SegmentState, UpdateCheckResponse, UpdateDownloadUrlRequest,
};
use reqwest::header::{HeaderValue, AUTHORIZATION};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

pub const DAEMON_HOST: &str = "127.0.0.1";

pub const DEFAULT_DAEMON_PORT: u16 = 47291;

pub const AUTH_TOKEN_FILENAME: &str = "auth.token";

pub const EXTENSION_TOKEN_FILENAME: &str = "extension.token";

const SPAWN_WAIT_TIMEOUT: Duration = Duration::from_secs(6);
const SPAWN_POLL_INTERVAL: Duration = Duration::from_millis(80);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const HEALTH_TIMEOUT: Duration = Duration::from_millis(800);
const WS_RECONNECT_DELAY: Duration = Duration::from_secs(2);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct DaemonEndpoint {
    pub port: u16,
    pub config_dir: PathBuf,
    pub daemon_bin: Option<PathBuf>,
}

impl DaemonEndpoint {
    pub fn default_local() -> anyhow::Result<Self> {
        Ok(Self {
            port: DEFAULT_DAEMON_PORT,
            config_dir: default_config_dir()?,
            daemon_bin: None,
        })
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

pub async fn persist_disable_completion_dialog(
    client: &DaemonClient,
    fallback: Settings,
) -> anyhow::Result<Settings> {
    let mut updated = client.get_settings().await.unwrap_or(fallback);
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
    token: String,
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
            spawn_daemon(&endpoint)?;
            wait_for_health(&probe_http, &health_url, SPAWN_WAIT_TIMEOUT).await?;
        }

        let token = wait_for_token(&endpoint.token_path(), SPAWN_WAIT_TIMEOUT).await?;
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
            token,
            auth_header,
            http,
        })
    }

    pub fn endpoint(&self) -> &DaemonEndpoint {
        &self.endpoint
    }

    pub fn token(&self) -> &str {
        &self.token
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
        let url = format!("{}/api/v1/downloads", self.endpoint.base_url());
        let resp = self
            .http
            .get(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        parse_json_response(resp).await
    }

    pub async fn create_download(
        &self,
        req: &CreateDownloadRequest,
    ) -> anyhow::Result<DownloadItem> {
        let url = format!("{}/api/v1/downloads", self.endpoint.base_url());
        let resp = self
            .http
            .post(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .json(req)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        parse_json_response(resp).await
    }

    pub async fn pause_download(&self, id: &str) -> anyhow::Result<DownloadItem> {
        validate_path_segment("download id", id)?;
        let url = format!("{}/api/v1/downloads/{id}/pause", self.endpoint.base_url());
        let resp = self
            .http
            .post(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        parse_json_response(resp).await
    }

    pub async fn resume_download(&self, id: &str) -> anyhow::Result<DownloadItem> {
        validate_path_segment("download id", id)?;
        let url = format!("{}/api/v1/downloads/{id}/resume", self.endpoint.base_url());
        let resp = self
            .http
            .post(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        parse_json_response(resp).await
    }

    pub async fn cancel_download(&self, id: &str) -> anyhow::Result<CancelResponse> {
        self.cancel_download_with_options(id, false).await
    }

    pub async fn cancel_download_with_options(
        &self,
        id: &str,
        delete_file: bool,
    ) -> anyhow::Result<CancelResponse> {
        validate_path_segment("download id", id)?;
        let url = format!("{}/api/v1/downloads/{id}/cancel", self.endpoint.base_url());
        let resp = self
            .http
            .post(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .json(&CancelDownloadRequest { delete_file })
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        parse_json_response(resp).await
    }

    pub async fn delete_download_file(&self, id: &str) -> anyhow::Result<DownloadItem> {
        validate_path_segment("download id", id)?;
        let url = format!("{}/api/v1/downloads/{id}/file", self.endpoint.base_url());
        let resp = self
            .http
            .delete(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .with_context(|| format!("DELETE {url} failed"))?;
        parse_json_response(resp).await
    }

    pub async fn update_download_url(
        &self,
        id: &str,
        new_url: &str,
    ) -> anyhow::Result<DownloadItem> {
        validate_path_segment("download id", id)?;
        validate_download_url(new_url)?;
        let url = format!("{}/api/v1/downloads/{id}/url", self.endpoint.base_url());
        let resp = self
            .http
            .patch(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .json(&UpdateDownloadUrlRequest {
                url: new_url.trim().to_string(),
            })
            .send()
            .await
            .with_context(|| format!("PATCH {url} failed"))?;
        parse_json_response(resp).await
    }

    pub async fn get_settings(&self) -> anyhow::Result<Settings> {
        let url = format!("{}/api/v1/settings", self.endpoint.base_url());
        let resp = self
            .http
            .get(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        parse_json_response(resp).await
    }

    pub async fn update_settings(&self, settings: &Settings) -> anyhow::Result<Settings> {
        let url = format!("{}/api/v1/settings", self.endpoint.base_url());
        let resp = self
            .http
            .put(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .json(settings)
            .send()
            .await
            .with_context(|| format!("PUT {url} failed"))?;
        parse_json_response(resp).await
    }

    pub async fn check_updates(&self, force: bool) -> anyhow::Result<UpdateCheckResponse> {
        let url = if force {
            format!(
                "{}/api/v1/updates/check?force=true",
                self.endpoint.base_url()
            )
        } else {
            format!("{}/api/v1/updates/check", self.endpoint.base_url())
        };
        let resp = self
            .http
            .get(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        parse_json_response(resp).await
    }

    pub async fn approve_pairing(&self, request_id: &str) -> anyhow::Result<()> {
        validate_path_segment("pairing request id", request_id)?;
        let url = format!(
            "{}/api/v1/pair/approve/{request_id}",
            self.endpoint.base_url()
        );
        let resp = self
            .http
            .post(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let _: PairDecisionResponse = parse_json_response(resp).await?;
        Ok(())
    }

    pub async fn deny_pairing(&self, request_id: &str) -> anyhow::Result<()> {
        validate_path_segment("pairing request id", request_id)?;
        let url = format!("{}/api/v1/pair/deny/{request_id}", self.endpoint.base_url());
        let resp = self
            .http
            .post(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let _: PairDecisionResponse = parse_json_response(resp).await?;
        Ok(())
    }

    pub async fn shutdown_daemon(&self) -> anyhow::Result<()> {
        let url = format!("{}/api/v1/shutdown", self.endpoint.base_url());
        let resp = self
            .http
            .post(&url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let _: serde_json::Value = parse_json_response(resp).await?;
        Ok(())
    }

    pub async fn run_events_loop(self, tx: mpsc::UnboundedSender<DaemonEvent>) {
        let endpoint = self.endpoint.clone();
        Self::run_events_loop_from_endpoint(endpoint, Some(self), tx).await;
    }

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
                        } else if ev.kind == "shutdown" {
                            let _ = tx.send(DaemonEvent::Shutdown);
                            return Ok(true);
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
        Some((self.item.downloaded_bytes as f64 / total as f64).clamp(0.0, 1.0))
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
    items: BTreeMap<String, DownloadView>,
    initialized: bool,
}

impl DownloadTableModel {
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

            let verifying = prev
                .is_some_and(|old| old.verifying && item.status == PersistedStatus::Downloading);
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

    pub fn remove(&mut self, id: &str) -> bool {
        self.order.retain(|existing| existing != id);
        self.items.remove(id).is_some()
    }

    pub fn apply_progress(&mut self, frame: &ProgressFrame) -> (bool, Option<DownloadItem>) {
        if frame.status == "cancelled" {
            self.remove(&frame.download_id);
            return (false, None);
        }

        let Some(view) = self.items.get_mut(&frame.download_id) else {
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
        if !frame.segment_progress.is_empty() {
            view.item.segment_progress = frame.segment_progress.clone();
        } else if !view.item.segments.is_empty() {
            view.item.segment_progress = view
                .item
                .segments
                .iter()
                .map(|seg| SegmentProgress::from_snapshot(seg, view.item.status))
                .collect();
        }
        if view.item.status == PersistedStatus::Completed {
            view.item.temp_path = None;
            view.item.file_missing = frame.file_missing;
        } else {
            view.item.file_missing = false;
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

    pub fn get(&self, id: &str) -> Option<&DownloadView> {
        self.items.get(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &DownloadView> {
        self.order.iter().filter_map(|id| self.items.get(id))
    }

    pub fn active_count(&self) -> usize {
        self.items
            .values()
            .filter(|v| v.item.status == PersistedStatus::Downloading)
            .count()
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

pub fn format_bytes_precise(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.2} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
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

pub fn format_timestamp_utc(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "-".to_string();
    }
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

    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02} UTC")
}

pub fn format_speed(bps: u64) -> String {
    if bps == 0 {
        "—".to_string()
    } else {
        format!("{}/s", format_bytes(bps))
    }
}

pub fn format_eta(eta_seconds: Option<u64>) -> String {
    let Some(secs) = eta_seconds else {
        return "—".to_string();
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
        PersistedStatus::Completed => {
            if view.item.file_missing {
                "File missing".to_string()
            } else {
                "Completed".to_string()
            }
        }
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
    let bin_name = daemon_binary_name();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from(bin_name)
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

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to auto-spawn lindm-daemon from `{}`", bin.display()))?;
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
        if let Ok(raw) = tokio::fs::read_to_string(token_path).await {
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
