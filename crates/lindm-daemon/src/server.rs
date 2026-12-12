use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use axum::body::Bytes;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, HOST,
    ORIGIN, VARY,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Extension, Json, Router};
use lindm_core::api::CancelDownloadRequest;
use lindm_core::engine::ExpectedChecksum;
use lindm_core::{
    is_newer_version, parse_semver, validate_download_url, CancelResponse, CheckpointStore,
    CoreError, CreateDownloadRequest, DownloadEngine, DownloadHandle, DownloadItem,
    DownloadOutcome, DownloadProgress, DownloadTaskSpec, ErrorBody, HealthResponse,
    PairDecisionResponse, PairRequestBody, PairRequestResponse, PairStatusResponse,
    PairingRequestedEvent, PersistedDownload, PersistedStatus, ProgressFrame, SegmentProgress,
    SegmentSnapshot, Settings, UpdateCheckResponse, UpdateDownloadUrlRequest,
};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch, Notify};

use crate::auth::{
    constant_time_eq, default_config_dir, enforce_private_permissions, ensure_private_dir,
    extract_bearer_token, load_or_create_token, write_private_file, AUTH_TOKEN_FILENAME,
    EXTENSION_TOKEN_FILENAME,
};
use crate::autostart::{
    default_autostart_path, set_autostart_at, set_autostart_for_session, DEFAULT_DAEMON_EXEC,
};

pub const DEFAULT_PORT: u16 = 47291;

pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

pub const PAIRING_TTL: Duration = Duration::from_secs(120);

const SETTINGS_FILENAME: &str = "settings.json";
const DATABASE_FILENAME: &str = "state.sqlite";
const PAUSE_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const EVENTS_CHANNEL_CAPACITY: usize = 256;
const MAX_PENDING_PAIRINGS: usize = 32;
const MAX_PENDING_PAIRINGS_PER_ORIGIN: usize = 2;
const PAIR_RATE_LIMIT_MAX: usize = 10;
const PAIR_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const MAX_CLIENT_NAME_CHARS: usize = 64;
const PAIR_BODY_LIMIT_BYTES: usize = 4 * 1024;
const JSON_BODY_LIMIT_BYTES: usize = 64 * 1024;
const MAX_DOWNLOAD_HEADERS: usize = 32;
const MAX_DOWNLOAD_HEADER_NAME_BYTES: usize = 256;
const MAX_DOWNLOAD_HEADER_VALUE_BYTES: usize = 4096;
const WS_MAX_MESSAGE_BYTES: usize = 4096;
const WS_MAX_FRAME_BYTES: usize = 4096;
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);
const EWMA_TAU_SECS: f64 = 2.0;
const EWMA_MIN_DT_SECS: f64 = 0.05;
const UPDATE_CHECK_COOLDOWN_SECS: i64 = 86_400;
const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const GITHUB_RELEASES_API_URL: &str = "https://api.github.com/repos/jrproq/LinDM/releases/latest";
const GITHUB_RELEASES_LATEST_URL: &str = "https://github.com/jrproq/LinDM/releases/latest";

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub port: u16,
    pub config_dir: PathBuf,
    pub autostart_path: Option<PathBuf>,
    pub exec_path: Option<String>,
    pub initial_settings: Option<Settings>,
}

impl ServerConfig {
    pub fn with_default_paths(port: u16) -> anyhow::Result<Self> {
        #[cfg(windows)]
        let exec_path = {
            let current = std::env::current_exe().ok();
            let tray_exists = current
                .as_deref()
                .is_some_and(|p| p.with_file_name("lindm-tray.exe").is_file());
            crate::autostart::resolve_windows_autostart_exec(current.as_deref(), tray_exists)
        };
        #[cfg(not(windows))]
        let exec_path = std::env::current_exe()
            .ok()
            .and_then(|p| p.to_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| DEFAULT_DAEMON_EXEC.to_string());
        Ok(Self {
            port,
            config_dir: default_config_dir()?,
            autostart_path: Some(default_autostart_path()?),
            exec_path: Some(exec_path),
            initial_settings: None,
        })
    }
}

pub struct RunningDaemon {
    pub addr: SocketAddr,
    pub token: String,
    pub token_path: PathBuf,
    pub extension_token: String,
    pub extension_token_path: PathBuf,
    shutdown_tx: watch::Sender<bool>,
    join_handle: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl RunningDaemon {
    pub async fn shutdown(self) -> anyhow::Result<()> {
        let _ = self.shutdown_tx.send(true);
        self.join_handle
            .await
            .map_err(|err| anyhow::anyhow!("server task join error: {err}"))?
    }

    pub async fn wait(self) -> anyhow::Result<()> {
        self.join_handle
            .await
            .map_err(|err| anyhow::anyhow!("server task join error: {err}"))?
    }

    pub async fn wait_until<F>(self, signal: F) -> anyhow::Result<()>
    where
        F: std::future::Future<Output = anyhow::Result<()>>,
    {
        let shutdown_tx = self.shutdown_tx;
        let mut join_handle = self.join_handle;
        tokio::select! {
            sig = signal => {
                sig?;
                let _ = shutdown_tx.send(true);
                join_handle
                    .await
                    .map_err(|err| anyhow::anyhow!("server task join error: {err}"))?
            }
            res = &mut join_handle => {
                res.map_err(|err| anyhow::anyhow!("server task join error: {err}"))?
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ShutdownWsEvent {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum WsEvent {
    Progress(ProgressFrame),
    PairingRequested(PairingRequestedEvent),
    Shutdown(ShutdownWsEvent),
}

struct ActiveDownload {
    handle: DownloadHandle,
    done_rx: watch::Receiver<bool>,
    started_at: Instant,
    initial_bytes: u64,
    last_bytes: u64,
    last_sample: Instant,
    ewma_speed_bps: Option<f64>,
    last_speed_bps: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthScope {
    Master,
    Extension,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairingState {
    Pending,
    Approved,
    Denied,
}

struct PairingRequest {
    origin: String,
    code: String,
    client_name: String,
    status: PairingState,
    expires_at: Instant,
}

struct DaemonInner {
    engine: DownloadEngine,
    settings: Settings,
    active: HashMap<String, ActiveDownload>,
    starting: HashSet<String>,
    cancelled_starting: HashSet<String>,
    paused_starting: HashSet<String>,
    queue: VecDeque<String>,

    extra_headers: HashMap<String, BTreeMap<String, String>>,
    pairings: HashMap<String, PairingRequest>,
    pair_request_times: VecDeque<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegisterOutcome {
    Active,
    Cancelled,
    Paused,
}

struct StartGuard {
    inner: Arc<Mutex<DaemonInner>>,
    id: String,
}

impl Drop for StartGuard {
    fn drop(&mut self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.starting.remove(&self.id);
        guard.cancelled_starting.remove(&self.id);
        guard.paused_starting.remove(&self.id);
    }
}

#[derive(Clone)]
struct AppState {
    token: Arc<String>,
    extension_token: Arc<String>,
    settings_path: PathBuf,
    autostart_path: Option<PathBuf>,
    exec_path: String,
    pairing_ttl: Duration,
    update_api_url: Arc<String>,
    update_fallback_url: Arc<String>,
    store: CheckpointStore,
    inner: Arc<Mutex<DaemonInner>>,
    active_notify: Arc<Notify>,
    events_tx: broadcast::Sender<Arc<str>>,
    shutdown_tx: watch::Sender<bool>,
}

impl AppState {
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, DaemonInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl DaemonInner {
    fn override_spec_for(&self, id: &str) -> Option<DownloadTaskSpec> {
        self.extra_headers.get(id).map(|headers| DownloadTaskSpec {
            headers: headers.clone(),
            ..Default::default()
        })
    }
}

async fn load_item_response(
    state: &AppState,
    id: &str,
    status: StatusCode,
    live: Option<DownloadProgress>,
) -> Response {
    let store = state.store.clone();
    let id_owned = id.to_string();
    match tokio::task::spawn_blocking(move || store.load_download(&id_owned)).await {
        Ok(Ok(rec)) => (status, Json(build_download_item(state, rec, live))).into_response(),
        Ok(Err(err)) => core_error_response(err),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

pub async fn start_server(config: ServerConfig) -> anyhow::Result<RunningDaemon> {
    start_server_with_pairing_ttl(config, PAIRING_TTL).await
}

pub async fn start_server_with_pairing_ttl(
    config: ServerConfig,
    pairing_ttl: Duration,
) -> anyhow::Result<RunningDaemon> {
    start_server_with_options(
        config,
        pairing_ttl,
        GITHUB_RELEASES_API_URL.to_string(),
        GITHUB_RELEASES_LATEST_URL.to_string(),
    )
    .await
}

pub async fn start_server_with_update_urls(
    config: ServerConfig,
    update_api_url: String,
    update_fallback_url: String,
) -> anyhow::Result<RunningDaemon> {
    start_server_with_options(config, PAIRING_TTL, update_api_url, update_fallback_url).await
}

async fn start_server_with_options(
    config: ServerConfig,
    pairing_ttl: Duration,
    update_api_url: String,
    update_fallback_url: String,
) -> anyhow::Result<RunningDaemon> {
    ensure_private_dir(&config.config_dir).with_context(|| {
        format!(
            "failed to create daemon config directory {}",
            config.config_dir.display()
        )
    })?;

    let token_path = config.config_dir.join(AUTH_TOKEN_FILENAME);
    let token = load_or_create_token(&token_path)?;
    let extension_token_path = config.config_dir.join(EXTENSION_TOKEN_FILENAME);
    let extension_token = load_or_create_token(&extension_token_path)?;

    let settings_path = config.config_dir.join(SETTINGS_FILENAME);
    let settings = load_settings(&settings_path, config.initial_settings)?;
    settings
        .validate()
        .context("invalid lindm-daemon settings")?;

    let db_path = config.config_dir.join(DATABASE_FILENAME);
    create_private_file_if_missing(&db_path)?;
    let store = CheckpointStore::open(&db_path)
        .with_context(|| format!("failed to open SQLite state at {}", db_path.display()))?;
    enforce_private_permissions(&db_path)?;
    store
        .reset_stale_downloading()
        .context("failed to reset stale downloading rows on startup")?;
    let queued_ids = store
        .list_queued_ids()
        .context("failed to recover queued downloads on startup")?;
    let engine = DownloadEngine::with_store(settings.clone(), store.clone())
        .context("failed to initialize download engine")?;

    let (events_tx, _) = broadcast::channel(EVENTS_CHANNEL_CAPACITY);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let state = AppState {
        token: Arc::new(token.clone()),
        extension_token: Arc::new(extension_token.clone()),
        settings_path,
        autostart_path: config.autostart_path,
        exec_path: config
            .exec_path
            .unwrap_or_else(|| DEFAULT_DAEMON_EXEC.to_string()),
        pairing_ttl,
        update_api_url: Arc::new(update_api_url),
        update_fallback_url: Arc::new(update_fallback_url),
        store,
        inner: Arc::new(Mutex::new(DaemonInner {
            engine,
            settings,
            active: HashMap::new(),
            starting: HashSet::new(),
            cancelled_starting: HashSet::new(),
            paused_starting: HashSet::new(),
            queue: VecDeque::from(queued_ids),
            extra_headers: HashMap::new(),
            pairings: HashMap::new(),
            pair_request_times: VecDeque::new(),
        })),
        active_notify: Arc::new(Notify::new()),
        events_tx,
        shutdown_tx: shutdown_tx.clone(),
    };

    let bind_addr = SocketAddr::from(([127, 0, 0, 1], config.port));
    let listener = TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("failed to bind lindm-daemon to {bind_addr}"))?;
    let local_addr = listener
        .local_addr()
        .context("failed to determine bound socket address")?;

    promote_queued(&state);

    let router = build_router(state.clone());
    let (ticker_stop_tx, mut ticker_stop_rx) = watch::channel(false);

    let ticker_state = state.clone();
    let ticker_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(PROGRESS_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if *ticker_stop_rx.borrow() {
                break;
            }
            if ticker_state.lock_inner().active.is_empty() {
                let notified = ticker_state.active_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if ticker_state.lock_inner().active.is_empty() {
                    tokio::select! {
                        _ = notified => {}
                        _ = ticker_stop_rx.changed() => break,
                    }
                    interval.reset();
                    continue;
                }
            }
            tokio::select! {
                _ = interval.tick() => {
                    emit_progress_tick(&ticker_state);
                }
                _ = ticker_stop_rx.changed() => {
                    break;
                }
            }
        }
    });

    let join_handle = tokio::spawn(async move {
        let serve_res = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.wait_for(|stop| *stop).await;
            })
            .await;

        let _ = ticker_stop_tx.send(true);
        let _ = ticker_task.await;
        pause_all_active(&state).await;

        serve_res.context("axum server exited with error")
    });

    Ok(RunningDaemon {
        addr: local_addr,
        token,
        token_path,
        extension_token,
        extension_token_path,
        shutdown_tx,
        join_handle,
    })
}

fn build_router(state: AppState) -> Router {
    let master_only = Router::new()
        .route(
            "/api/v1/settings",
            get(get_settings)
                .put(update_settings)
                .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT_BYTES)),
        )
        .route(
            "/api/v1/downloads/:id/url",
            patch(update_download_url).layer(DefaultBodyLimit::max(JSON_BODY_LIMIT_BYTES)),
        )
        .route("/api/v1/downloads/:id/file", delete(delete_download_file))
        .route("/api/v1/pair/approve/:request_id", post(approve_pairing))
        .route("/api/v1/pair/deny/:request_id", post(deny_pairing))
        .route("/api/v1/updates/check", get(check_updates))
        .route("/api/v1/shutdown", post(shutdown_server))
        .route("/api/v1/events", get(events_ws))
        .route_layer(middleware::from_fn(require_master_scope));
    let protected = Router::new()
        .route(
            "/api/v1/downloads",
            post(create_download)
                .get(list_downloads)
                .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT_BYTES)),
        )
        .route("/api/v1/downloads/:id/pause", post(pause_download))
        .route("/api/v1/downloads/:id/resume", post(resume_download))
        .route(
            "/api/v1/downloads/:id/cancel",
            post(cancel_download).layer(DefaultBodyLimit::max(JSON_BODY_LIMIT_BYTES)),
        )
        .merge(master_only)
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer_auth,
        ));

    Router::new()
        .route("/health", get(health))
        .route("/api/v1/health", get(health))
        .route(
            "/api/v1/pair/request",
            post(request_pairing)
                .options(pair_preflight)
                .layer(DefaultBodyLimit::max(PAIR_BODY_LIMIT_BYTES)),
        )
        .route(
            "/api/v1/pair/status/:request_id",
            get(pairing_status).options(pair_preflight),
        )
        .merge(protected)
        .layer(middleware::from_fn(require_loopback_host))
        .with_state(state)
}

fn is_valid_loopback_host(raw: &str) -> bool {
    let (host, port) = if let Some(rest) = raw.strip_prefix("[::1]") {
        if !rest.is_empty() && !rest.starts_with(':') {
            return false;
        }
        ("[::1]", rest.strip_prefix(':'))
    } else if let Some((h, p)) = raw.split_once(':') {
        (h, Some(p))
    } else {
        (raw, None)
    };
    if port.is_some_and(|p| {
        p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u16>().is_err()
    }) {
        return false;
    }
    host == "127.0.0.1" || host == "[::1]" || host.eq_ignore_ascii_case("localhost")
}

async fn require_loopback_host(req: Request, next: Next) -> Response {
    let mut hosts = req.headers().get_all(HOST).iter();
    match (hosts.next().and_then(|v| v.to_str().ok()), hosts.next()) {
        (Some(host), None) if is_valid_loopback_host(host) => next.run(req).await,
        _ => api_error(StatusCode::FORBIDDEN, "invalid Host header"),
    }
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

async fn shutdown_server(State(state): State<AppState>) -> Response {
    publish_ws_event(
        &state,
        &WsEvent::Shutdown(ShutdownWsEvent {
            kind: "shutdown".to_string(),
        }),
    );
    let shutdown_tx = state.shutdown_tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = shutdown_tx.send(true);
    });
    (
        StatusCode::OK,
        Json(serde_json::json!({ "status": "shutting_down" })),
    )
        .into_response()
}

async fn require_bearer_auth(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(token) = extract_bearer_token(req.headers()) else {
        return api_error(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let is_master = constant_time_eq(token.as_bytes(), state.token.as_bytes());
    let is_ext = constant_time_eq(token.as_bytes(), state.extension_token.as_bytes());
    let scope = match (is_master, is_ext) {
        (true, _) => AuthScope::Master,
        (false, true) => AuthScope::Extension,
        (false, false) => return api_error(StatusCode::UNAUTHORIZED, "unauthorized"),
    };
    req.extensions_mut().insert(scope);
    next.run(req).await
}

async fn require_master_scope(req: Request, next: Next) -> Response {
    if req.extensions().get::<AuthScope>() == Some(&AuthScope::Master) {
        next.run(req).await
    } else {
        api_error(StatusCode::FORBIDDEN, "master token required")
    }
}

async fn create_download(
    State(state): State<AppState>,
    Json(req): Json<CreateDownloadRequest>,
) -> Response {
    if let Err(err) = validate_download_url(&req.url) {
        return api_error(StatusCode::BAD_REQUEST, err.to_string());
    }
    if req.headers.len() > MAX_DOWNLOAD_HEADERS {
        return api_error(
            StatusCode::BAD_REQUEST,
            format!("too many custom headers (max {MAX_DOWNLOAD_HEADERS})"),
        );
    }
    for (name, value) in &req.headers {
        if name.len() > MAX_DOWNLOAD_HEADER_NAME_BYTES
            || value.len() > MAX_DOWNLOAD_HEADER_VALUE_BYTES
        {
            return api_error(
                StatusCode::BAD_REQUEST,
                "custom header name or value exceeds size limit",
            );
        }
    }
    let checksum = match req
        .checksum
        .as_deref()
        .map(ExpectedChecksum::parse)
        .transpose()
    {
        Ok(parsed) => parsed.map(|c| c.to_canonical()),
        Err(err) => return core_error_response(err),
    };

    let download_id = match random_hex_16() {
        Ok(hex) => format!("dl-{hex}"),
        Err(err) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };

    let (engine, start_guard) = {
        let mut guard = state.lock_inner();
        let cap = usize::from(guard.settings.general.max_concurrent_downloads);
        let start_guard = (guard.active.len() + guard.starting.len() < cap).then(|| {
            guard.starting.insert(download_id.clone());
            StartGuard {
                inner: state.inner.clone(),
                id: download_id.clone(),
            }
        });
        (guard.engine.clone(), start_guard)
    };

    let extra_headers: BTreeMap<String, String> = req
        .headers
        .into_iter()
        .filter(|(name, _)| !lindm_core::is_ignored_custom_header(name))
        .collect();
    let spec = DownloadTaskSpec {
        id: Some(download_id.clone()),
        url: req.url,
        filename: req.filename,
        user_agent: req.user_agent,
        referer: req.referer,
        cookies: req.cookies,
        headers: extra_headers.clone(),
        category: req.category,
        bandwidth_limit_kbps: None,
        checksum,
    };

    let Some(start_guard) = start_guard else {
        let record = match engine.enqueue_record(spec).await {
            Ok(rec) => rec,
            Err(err) => return core_error_response(err),
        };
        {
            let mut guard = state.lock_inner();
            if !extra_headers.is_empty() {
                guard.extra_headers.insert(record.id.clone(), extra_headers);
            }
            if !guard.queue.iter().any(|q| q == &record.id) {
                guard.queue.push_back(record.id.clone());
            }
        }
        emit_status_frame(&state, &record, PersistedStatus::Queued);
        promote_queued(&state);
        return (
            StatusCode::CREATED,
            Json(build_download_item(&state, record, None)),
        )
            .into_response();
    };

    let (state_chk, id_chk) = (state.clone(), download_id.clone());
    let (handle, join_handle) = match engine
        .start_download_with_cancel(spec, move || {
            state_chk.lock_inner().cancelled_starting.contains(&id_chk)
        })
        .await
    {
        Ok(Some(pair)) => pair,
        Ok(None) => {
            drop(start_guard);
            promote_queued(&state);
            return api_error(StatusCode::NOT_FOUND, "download was cancelled");
        }
        Err(err) => {
            drop(start_guard);
            promote_queued(&state);
            return core_error_response(err);
        }
    };

    if !extra_headers.is_empty() {
        state
            .lock_inner()
            .extra_headers
            .insert(download_id.clone(), extra_headers);
    }

    let outcome = register_active_or_abort(&state, handle.clone(), join_handle).await;
    drop(start_guard);
    match outcome {
        RegisterOutcome::Active => {
            load_item_response(
                &state,
                &download_id,
                StatusCode::CREATED,
                Some(handle.progress()),
            )
            .await
        }
        RegisterOutcome::Paused => {
            promote_queued(&state);
            load_item_response(&state, &download_id, StatusCode::CREATED, None).await
        }
        RegisterOutcome::Cancelled => {
            promote_queued(&state);
            api_error(StatusCode::NOT_FOUND, "download was cancelled")
        }
    }
}

async fn list_downloads(State(state): State<AppState>) -> Response {
    let store = state.store.clone();
    let records = match tokio::task::spawn_blocking(move || store.list_downloads()).await {
        Ok(Ok(list)) => list,
        Ok(Err(err)) => return core_error_response(err),
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to list downloads: {err}"),
            );
        }
    };

    let items: Vec<DownloadItem> = {
        let guard = state.lock_inner();
        records
            .into_iter()
            .map(|rec| {
                let (live, speed_bps) = match guard.active.get(&rec.id) {
                    Some(a) => (Some(a.handle.progress()), a.last_speed_bps),
                    None => (None, 0),
                };
                merge_download_item(rec, live, speed_bps)
            })
            .collect()
    };

    Json(items).into_response()
}

async fn pause_download(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Response {
    let (active_pair, was_queued, was_starting) = {
        let mut guard = state.lock_inner();
        let active = guard
            .active
            .get(&id)
            .map(|a| (a.handle.clone(), a.done_rx.clone()));
        let before = guard.queue.len();
        guard.queue.retain(|q| q != &id);
        let starting = guard.starting.contains(&id);
        if starting {
            guard.paused_starting.insert(id.clone());
        }
        (active, guard.queue.len() < before, starting)
    };

    let was_active = active_pair.is_some();
    if let Some((handle, mut done_rx)) = active_pair {
        handle.pause();
        let _ = tokio::time::timeout(PAUSE_WAIT_TIMEOUT, done_rx.wait_for(|done| *done)).await;
    }

    let store = state.store.clone();
    let id_for_load = id.clone();
    match tokio::task::spawn_blocking(move || -> Result<(PersistedDownload, bool), CoreError> {
        let mut record = store.load_download(&id_for_load)?;
        let to_paused = !was_active
            && record.status != PersistedStatus::Completed
            && (was_queued || was_starting || record.status == PersistedStatus::Queued);
        if to_paused {
            store.save_segments_and_status(&id_for_load, PersistedStatus::Paused, &[])?;
            record.status = PersistedStatus::Paused;
        }
        Ok((record, to_paused))
    })
    .await
    {
        Ok(Ok((record, to_paused))) => {
            if to_paused {
                emit_status_frame(&state, &record, PersistedStatus::Paused);
            }
            let item = build_download_item(&state, record, None);
            (StatusCode::OK, Json(item)).into_response()
        }
        Ok(Err(err)) => core_error_response(err),
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to load paused download: {err}"),
        ),
    }
}

async fn resume_download(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let (already_live, already_queued, start_bundle) = {
        let mut guard = state.lock_inner();
        if let Some(live) = guard.active.get(&id).map(|a| a.handle.progress()) {
            (Some(live), false, None)
        } else if guard.starting.contains(&id) {
            return api_error(StatusCode::CONFLICT, "download is already resuming");
        } else if guard.queue.iter().any(|q| q == &id) {
            (None, true, None)
        } else if guard.active.len() + guard.starting.len()
            < usize::from(guard.settings.general.max_concurrent_downloads)
        {
            guard.starting.insert(id.clone());
            let spec = guard.override_spec_for(&id);
            (
                None,
                false,
                Some((
                    guard.engine.clone(),
                    spec,
                    StartGuard {
                        inner: state.inner.clone(),
                        id: id.clone(),
                    },
                )),
            )
        } else {
            (None, false, None)
        }
    };

    if already_live.is_some() || already_queued {
        return load_item_response(&state, &id, StatusCode::OK, already_live).await;
    }

    let Some((engine, override_spec, start_guard)) = start_bundle else {
        let store = state.store.clone();
        let id_q = id.clone();
        let record = match tokio::task::spawn_blocking(move || {
            let mut rec = store.load_download(&id_q)?;
            if rec.status != PersistedStatus::Completed {
                store.save_segments_and_status(&id_q, PersistedStatus::Queued, &[])?;
                rec.status = PersistedStatus::Queued;
            }
            Ok::<PersistedDownload, CoreError>(rec)
        })
        .await
        {
            Ok(Ok(rec)) => rec,
            Ok(Err(err)) => return core_error_response(err),
            Err(err) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        };
        if record.status != PersistedStatus::Completed {
            {
                let mut guard = state.lock_inner();
                if !guard.active.contains_key(&id)
                    && !guard.starting.contains(&id)
                    && !guard.queue.iter().any(|q| q == &id)
                {
                    guard.queue.push_back(id.clone());
                }
            }
            emit_status_frame(&state, &record, PersistedStatus::Queued);
            promote_queued(&state);
        }
        return (
            StatusCode::OK,
            Json(build_download_item(&state, record, None)),
        )
            .into_response();
    };

    let (state_chk, id_chk) = (state.clone(), id.clone());
    let (handle, join_handle) = match engine
        .start_persisted_with_cancel(&id, override_spec, move || {
            state_chk.lock_inner().cancelled_starting.contains(&id_chk)
        })
        .await
    {
        Ok(Some(pair)) => pair,
        Ok(None) => {
            drop(start_guard);
            promote_queued(&state);
            return api_error(StatusCode::NOT_FOUND, "download was cancelled");
        }
        Err(err) => {
            let cancelled = {
                let mut guard = state.lock_inner();
                guard.extra_headers.remove(&id);
                guard.cancelled_starting.remove(&id)
            };
            if !cancelled {
                let (store, id_fail, err_msg) = (state.store.clone(), id.clone(), err.to_string());
                let failed = tokio::task::spawn_blocking(move || {
                    let mut rec = store.load_download(&id_fail)?;
                    store.save_failed_download(&id_fail, &[], &err_msg)?;
                    rec.last_error = Some(err_msg);
                    Ok::<PersistedDownload, CoreError>(rec)
                })
                .await;
                if let Ok(Ok(rec)) = failed {
                    emit_status_frame(&state, &rec, PersistedStatus::Failed);
                }
            }
            drop(start_guard);
            promote_queued(&state);
            return core_error_response(err);
        }
    };
    let outcome = register_active_or_abort(&state, handle.clone(), join_handle).await;
    drop(start_guard);
    match outcome {
        RegisterOutcome::Active => {
            load_item_response(&state, &id, StatusCode::OK, Some(handle.progress())).await
        }
        RegisterOutcome::Paused => {
            promote_queued(&state);
            load_item_response(&state, &id, StatusCode::OK, None).await
        }
        RegisterOutcome::Cancelled => {
            promote_queued(&state);
            api_error(StatusCode::NOT_FOUND, "download was cancelled")
        }
    }
}

async fn cancel_download(
    State(state): State<AppState>,
    Extension(scope): Extension<AuthScope>,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let delete_file = (!body.is_empty())
        .then(|| serde_json::from_slice::<CancelDownloadRequest>(&body).ok())
        .flatten()
        .is_some_and(|req| req.delete_file);
    if delete_file && scope != AuthScope::Master {
        return api_error(
            StatusCode::FORBIDDEN,
            "master token required to delete files from disk",
        );
    }
    let (active_pair, was_starting) = {
        let mut guard = state.lock_inner();
        guard.queue.retain(|q| q != &id);
        let starting = guard.starting.contains(&id);
        if starting {
            guard.cancelled_starting.insert(id.clone());
        }
        let active = guard
            .active
            .get(&id)
            .map(|a| (a.handle.clone(), a.done_rx.clone()));
        (active, starting)
    };

    if let Some((handle, mut done_rx)) = active_pair {
        handle.pause();
        let _ = tokio::time::timeout(PAUSE_WAIT_TIMEOUT, done_rx.wait_for(|done| *done)).await;
    }

    let store = state.store.clone();
    let id_for_cancel = id.clone();
    let (record, deleted_from_disk) = match tokio::task::spawn_blocking(
        move || -> Result<(PersistedDownload, bool), CoreError> {
            let rec = store.load_download(&id_for_cancel)?;
            let _ = remove_file_if_exists(&rec.part_path);
            let deleted = if delete_file && rec.status == PersistedStatus::Completed {
                remove_completed_regular_file(&rec.dest_path)?
            } else {
                false
            };
            let _ = store.delete_download(&id_for_cancel)?;
            Ok((rec, deleted))
        },
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(CoreError::DownloadNotFound(_))) if was_starting => {
            {
                let mut guard = state.lock_inner();
                guard.active.remove(&id);
                guard.queue.retain(|q| q != &id);
                guard.extra_headers.remove(&id);
            }
            promote_queued(&state);
            return (
                StatusCode::OK,
                Json(CancelResponse {
                    id,
                    status: "cancelled".to_string(),
                    deleted_from_disk: false,
                }),
            )
                .into_response();
        }
        Ok(Err(err)) => return core_error_response(err),
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to cancel download: {err}"),
            );
        }
    };

    {
        let mut guard = state.lock_inner();
        guard.active.remove(&id);
        guard.queue.retain(|q| q != &id);
        guard.extra_headers.remove(&id);
    }

    promote_queued(&state);
    emit_record_frame(&state, &record, "cancelled");

    (
        StatusCode::OK,
        Json(CancelResponse {
            id,
            status: "cancelled".to_string(),
            deleted_from_disk,
        }),
    )
        .into_response()
}

async fn delete_download_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let store = state.store.clone();
    let id_for_delete = id.clone();
    let record =
        match tokio::task::spawn_blocking(move || -> Result<PersistedDownload, CoreError> {
            let rec = store.load_download(&id_for_delete)?;
            if rec.status != PersistedStatus::Completed {
                return Err(CoreError::InvalidState(
                    "only completed download files can be deleted while keeping history"
                        .to_string(),
                ));
            }
            let _ = remove_completed_regular_file(&rec.dest_path)?;
            Ok(rec)
        })
        .await
        {
            Ok(Ok(rec)) => rec,
            Ok(Err(err)) => return core_error_response(err),
            Err(err) => {
                return api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("failed to delete download file: {err}"),
                );
            }
        };

    emit_record_frame(&state, &record, "completed");
    let item = build_download_item(&state, record, None);
    (StatusCode::OK, Json(item)).into_response()
}

async fn update_download_url(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateDownloadUrlRequest>,
) -> Response {
    let trimmed = req.url.trim().to_string();
    if let Err(err) = validate_download_url(&trimmed) {
        return api_error(StatusCode::BAD_REQUEST, err.to_string());
    }
    let busy = {
        let guard = state.lock_inner();
        guard.active.contains_key(&id)
            || guard.starting.contains(&id)
            || guard.queue.iter().any(|q| q == &id)
    };
    if busy {
        return api_error(
            StatusCode::CONFLICT,
            "URL cannot be edited while download is active or queued",
        );
    }
    let store = state.store.clone();
    let id_owned = id.clone();
    match tokio::task::spawn_blocking(move || store.update_download_url(&id_owned, &trimmed)).await
    {
        Ok(Ok(record)) => {
            let item = build_download_item(&state, record, None);
            (StatusCode::OK, Json(item)).into_response()
        }
        Ok(Err(err)) => core_error_response(err),
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to update download URL: {err}"),
        ),
    }
}

async fn get_settings(State(state): State<AppState>) -> Json<Settings> {
    Json(state.lock_inner().settings.clone())
}

#[derive(Debug, Deserialize, Default)]
struct UpdateCheckQuery {
    #[serde(default)]
    force: bool,
}

#[derive(Debug, Deserialize)]
struct GitHubReleasePayload {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
}

fn current_unix_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn extract_release_tag_from_location(location: &str) -> Option<&str> {
    let (_, after) = location.split_once("/releases/tag/")?;
    let tag = after.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag)
    }
}

async fn persist_update_metadata(
    state: &AppState,
    checked_at: i64,
    etag: Option<String>,
    latest_version: Option<String>,
    release_url: Option<String>,
) {
    let serialized = {
        let mut guard = state.lock_inner();
        guard.settings.general.last_update_check_ts = Some(checked_at);
        if etag.is_some() {
            guard.settings.general.last_update_etag = etag;
        }
        if latest_version.is_some() {
            guard.settings.general.last_known_latest_version = latest_version;
        }
        if release_url.is_some() {
            guard.settings.general.last_known_release_url = release_url;
        }
        serde_json::to_vec_pretty(&guard.settings).ok()
    };

    if let Some(bytes) = serialized {
        let settings_path = state.settings_path.clone();
        let _ =
            tokio::task::spawn_blocking(move || write_private_file(&settings_path, &bytes)).await;
    }
}

async fn fallback_check_release_redirect(
    fallback_url: &str,
    user_agent: &str,
) -> Result<(Option<String>, String), String> {
    let client = reqwest::Client::builder()
        .timeout(UPDATE_CHECK_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| format!("failed to build HTTP client: {err}"))?;

    let resp = client
        .head(fallback_url)
        .header(reqwest::header::USER_AGENT, user_agent)
        .send()
        .await
        .map_err(|err| format!("update check fallback failed: {err}"))?;

    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            format!(
                "update check fallback missing Location header (HTTP {})",
                resp.status()
            )
        })?;

    let tag = extract_release_tag_from_location(location).ok_or_else(|| {
        "update check fallback Location did not contain a release tag".to_string()
    })?;

    let latest_version = parse_semver(tag).map(|(maj, min, pat)| format!("{maj}.{min}.{pat}"));
    let release_url = if validate_download_url(location).is_ok() {
        location.to_string()
    } else {
        GITHUB_RELEASES_LATEST_URL.to_string()
    };
    Ok((latest_version, release_url))
}

async fn check_updates(
    State(state): State<AppState>,
    Query(query): Query<UpdateCheckQuery>,
) -> Response {
    let current_version = env!("CARGO_PKG_VERSION").to_string();
    let now_ts = current_unix_ts();

    let (last_ts, last_etag, last_version, last_url) = {
        let guard = state.lock_inner();
        let g = &guard.settings.general;
        (
            g.last_update_check_ts,
            g.last_update_etag.clone(),
            g.last_known_latest_version.clone(),
            g.last_known_release_url.clone(),
        )
    };

    if !query.force {
        if let Some(ts) = last_ts {
            if now_ts >= ts && now_ts.saturating_sub(ts) < UPDATE_CHECK_COOLDOWN_SECS {
                let update_available = last_version
                    .as_deref()
                    .is_some_and(|v| is_newer_version(&current_version, v));
                return Json(UpdateCheckResponse {
                    current_version,
                    latest_version: last_version,
                    update_available,
                    release_url: last_url.unwrap_or_else(|| GITHUB_RELEASES_LATEST_URL.to_string()),
                    checked_at: ts,
                    from_cache: true,
                })
                .into_response();
            }
        }
    }

    let user_agent = format!("LinDM/{current_version}");
    let client = match reqwest::Client::builder()
        .timeout(UPDATE_CHECK_TIMEOUT)
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to build HTTP client: {err}"),
            );
        }
    };

    let mut req = client
        .get(state.update_api_url.as_str())
        .header(reqwest::header::USER_AGENT, &user_agent)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json");
    if let Some(etag) = last_etag.as_deref().filter(|s| !s.trim().is_empty()) {
        req = req.header(reqwest::header::IF_NONE_MATCH, etag);
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            return api_error(
                StatusCode::BAD_GATEWAY,
                format!("failed to check for updates: {err}"),
            );
        }
    };

    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        persist_update_metadata(&state, now_ts, None, None, None).await;
        let update_available = last_version
            .as_deref()
            .is_some_and(|v| is_newer_version(&current_version, v));
        return Json(UpdateCheckResponse {
            current_version,
            latest_version: last_version,
            update_available,
            release_url: last_url.unwrap_or_else(|| GITHUB_RELEASES_LATEST_URL.to_string()),
            checked_at: now_ts,
            from_cache: true,
        })
        .into_response();
    }

    if resp.status() == reqwest::StatusCode::FORBIDDEN
        || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        match fallback_check_release_redirect(state.update_fallback_url.as_str(), &user_agent).await
        {
            Ok((latest_version, release_url)) => {
                let update_available = latest_version
                    .as_deref()
                    .is_some_and(|v| is_newer_version(&current_version, v));
                persist_update_metadata(
                    &state,
                    now_ts,
                    None,
                    latest_version.clone(),
                    Some(release_url.clone()),
                )
                .await;
                return Json(UpdateCheckResponse {
                    current_version,
                    latest_version,
                    update_available,
                    release_url,
                    checked_at: now_ts,
                    from_cache: false,
                })
                .into_response();
            }
            Err(err) => return api_error(StatusCode::BAD_GATEWAY, err),
        }
    }

    if !resp.status().is_success() {
        return api_error(
            StatusCode::BAD_GATEWAY,
            format!("GitHub Releases returned HTTP {}", resp.status().as_u16()),
        );
    }

    let next_etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);

    let payload: GitHubReleasePayload = match resp.json().await {
        Ok(p) => p,
        Err(err) => {
            return api_error(
                StatusCode::BAD_GATEWAY,
                format!("failed to parse GitHub Releases response: {err}"),
            );
        }
    };

    let latest_version = if payload.draft || payload.prerelease {
        None
    } else {
        parse_semver(&payload.tag_name).map(|(maj, min, pat)| format!("{maj}.{min}.{pat}"))
    };
    let release_url = payload
        .html_url
        .filter(|u| validate_download_url(u).is_ok())
        .unwrap_or_else(|| GITHUB_RELEASES_LATEST_URL.to_string());
    let update_available = latest_version
        .as_deref()
        .is_some_and(|v| is_newer_version(&current_version, v));

    persist_update_metadata(
        &state,
        now_ts,
        next_etag,
        latest_version.clone(),
        Some(release_url.clone()),
    )
    .await;

    Json(UpdateCheckResponse {
        current_version,
        latest_version,
        update_available,
        release_url,
        checked_at: now_ts,
        from_cache: false,
    })
    .into_response()
}

async fn update_settings(
    State(state): State<AppState>,
    Json(new_settings): Json<Settings>,
) -> Response {
    if let Err(err) = new_settings.validate() {
        return core_error_response(err);
    }

    let new_engine = match DownloadEngine::with_store(new_settings.clone(), state.store.clone()) {
        Ok(engine) => engine,
        Err(err) => return core_error_response(err),
    };

    let serialized = match serde_json::to_vec_pretty(&new_settings) {
        Ok(bytes) => bytes,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to serialize settings: {err}"),
            );
        }
    };

    let settings_path = state.settings_path.clone();
    let autostart_path = state.autostart_path.clone();
    let exec_path = state.exec_path.clone();
    let autostart_enabled = new_settings.general.autostart;
    let prev_autostart = state.lock_inner().settings.general.autostart;

    let persist_res = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        if autostart_enabled != prev_autostart {
            if let Some(desktop_path) = autostart_path {
                let is_default = default_autostart_path()
                    .ok()
                    .is_some_and(|p| p == desktop_path);
                if is_default {
                    set_autostart_for_session(&desktop_path, autostart_enabled, &exec_path)?;
                } else {
                    set_autostart_at(&desktop_path, autostart_enabled, &exec_path)?;
                }
            }
        }
        write_private_file(&settings_path, &serialized)?;
        Ok(())
    })
    .await;

    match persist_res {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to persist settings: {err}"),
            );
        }
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to persist settings: {err}"),
            );
        }
    }

    {
        let mut guard = state.lock_inner();
        let limit = new_settings.general.bandwidth_limit_kbps;
        for active in guard.active.values() {
            active.handle.set_bandwidth_limit_kbps(limit);
        }
        guard.engine = new_engine;
        guard.settings = new_settings.clone();
    }

    promote_queued(&state);

    (StatusCode::OK, Json(new_settings)).into_response()
}

async fn events_ws(
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    State(state): State<AppState>,
) -> Response {
    if headers.contains_key(ORIGIN) {
        return api_error(
            StatusCode::FORBIDDEN,
            "Origin header not allowed on WebSocket endpoint",
        );
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => return rejection.into_response(),
    };
    let rx = state.events_tx.subscribe();
    let pending_pairings = {
        let now = Instant::now();
        let mut guard = state.lock_inner();
        prune_expired_pairings(&mut guard.pairings, now);
        let mut pending: Vec<(Instant, String, &PairingRequest)> = guard
            .pairings
            .iter()
            .filter(|(_, entry)| entry.status == PairingState::Pending)
            .map(|(id, entry)| (entry.expires_at, id.clone(), entry))
            .collect();
        pending.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        pending
            .into_iter()
            .filter_map(|(_, request_id, entry)| {
                serde_json::to_string(&WsEvent::PairingRequested(PairingRequestedEvent {
                    kind: "pairing_requested".to_string(),
                    request_id,
                    code: entry.code.clone(),
                    client_name: entry.client_name.clone(),
                    origin: entry.origin.clone(),
                }))
                .ok()
            })
            .collect::<Vec<_>>()
    };
    ws.max_message_size(WS_MAX_MESSAGE_BYTES)
        .max_frame_size(WS_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| serve_ws(socket, rx, pending_pairings))
}

async fn send_ws_message(socket: &mut WebSocket, msg: Message) -> bool {
    matches!(
        tokio::time::timeout(WS_SEND_TIMEOUT, socket.send(msg)).await,
        Ok(Ok(()))
    )
}

async fn serve_ws(
    mut socket: WebSocket,
    mut rx: broadcast::Receiver<Arc<str>>,
    pending_pairings: Vec<String>,
) {
    for payload in pending_pairings {
        if !send_ws_message(&mut socket, Message::Text(payload)).await {
            return;
        }
    }
    loop {
        tokio::select! {
            recv = rx.recv() => {
                match recv {
                    Ok(payload) => {
                        if !send_ws_message(&mut socket, Message::Text(payload.to_string())).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !send_ws_message(&mut socket, Message::Text("{\"type\":\"resync\"}".to_string())).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(data))) => {
                        if !send_ws_message(&mut socket, Message::Pong(data)).await {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

fn extract_extension_origin(headers: &HeaderMap) -> Option<String> {
    let mut origins = headers.get_all(ORIGIN).iter();
    let (Some(first), None) = (origins.next(), origins.next()) else {
        return None;
    };
    let raw = first.to_str().ok()?.trim();
    let rest = raw
        .strip_prefix("chrome-extension://")
        .or_else(|| raw.strip_prefix("moz-extension://"))?;
    if rest.is_empty()
        || rest.len() > 64
        || !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(raw.to_string())
}

fn with_extension_cors(mut resp: Response, origin: &str) -> Response {
    if let Ok(val) = HeaderValue::from_str(origin) {
        resp.headers_mut().insert(ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    resp.headers_mut().insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    resp.headers_mut().insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type"),
    );
    resp.headers_mut()
        .insert(VARY, HeaderValue::from_static("Origin"));
    resp
}

fn random_hex_16() -> anyhow::Result<String> {
    let mut id_bytes = [0u8; 16];
    getrandom::getrandom(&mut id_bytes)
        .map_err(|err| anyhow::anyhow!("failed to generate random id: {err}"))?;
    let mut out = String::with_capacity(32);
    for b in id_bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn generate_pairing_id_and_code() -> anyhow::Result<(String, String)> {
    let request_id = random_hex_16()?;
    let mut code_bytes = [0u8; 4];
    getrandom::getrandom(&mut code_bytes)
        .map_err(|err| anyhow::anyhow!("failed to generate pairing code: {err}"))?;
    let code_num = u32::from_be_bytes(code_bytes) % 1_000_000;
    Ok((request_id, format!("{code_num:06}")))
}

fn prune_expired_pairings(pairings: &mut HashMap<String, PairingRequest>, now: Instant) {
    pairings.retain(|_, entry| entry.expires_at > now);
}

async fn pair_preflight(headers: HeaderMap) -> Response {
    let Some(origin) = extract_extension_origin(&headers) else {
        return api_error(StatusCode::FORBIDDEN, "extension Origin required");
    };
    with_extension_cors(StatusCode::NO_CONTENT.into_response(), &origin)
}

fn sanitize_client_name(raw: Option<String>, origin: &str) -> String {
    let cleaned: String = raw
        .unwrap_or_default()
        .trim()
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061C}'
                        | '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{FEFF}'
                )
        })
        .take(MAX_CLIENT_NAME_CHARS)
        .collect();
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        if origin.starts_with("moz-extension://") {
            "Firefox Extension".to_string()
        } else {
            "Chrome Extension".to_string()
        }
    } else {
        cleaned
    }
}

async fn request_pairing(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(origin) = extract_extension_origin(&headers) else {
        return api_error(StatusCode::FORBIDDEN, "extension Origin required");
    };

    let parsed_body = (!body.is_empty())
        .then(|| serde_json::from_slice::<PairRequestBody>(&body).ok())
        .flatten();
    let client_name = sanitize_client_name(parsed_body.and_then(|b| b.client_name), &origin);

    let now = Instant::now();
    let expires_at = now + state.pairing_ttl;
    let (request_id, code) = {
        let mut guard = state.lock_inner();
        while guard
            .pair_request_times
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= PAIR_RATE_LIMIT_WINDOW)
        {
            guard.pair_request_times.pop_front();
        }
        if guard.pair_request_times.len() >= PAIR_RATE_LIMIT_MAX {
            return with_extension_cors(
                api_error(StatusCode::TOO_MANY_REQUESTS, "pairing rate limit exceeded"),
                &origin,
            );
        }
        guard.pair_request_times.push_back(now);
        prune_expired_pairings(&mut guard.pairings, now);
        let origin_pending = guard
            .pairings
            .values()
            .filter(|entry| entry.origin == origin && entry.status == PairingState::Pending)
            .count();
        if origin_pending >= MAX_PENDING_PAIRINGS_PER_ORIGIN
            || guard.pairings.len() >= MAX_PENDING_PAIRINGS
        {
            return with_extension_cors(
                api_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many pending pairing requests",
                ),
                &origin,
            );
        }
        let (request_id, code) = match generate_pairing_id_and_code() {
            Ok(pair) => pair,
            Err(err) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        };
        guard.pairings.insert(
            request_id.clone(),
            PairingRequest {
                origin: origin.clone(),
                code: code.clone(),
                client_name: client_name.clone(),
                status: PairingState::Pending,
                expires_at,
            },
        );
        (request_id, code)
    };

    if state.events_tx.receiver_count() > 0 {
        publish_ws_event(
            &state,
            &WsEvent::PairingRequested(PairingRequestedEvent {
                kind: "pairing_requested".to_string(),
                request_id: request_id.clone(),
                code: code.clone(),
                client_name,
                origin: origin.clone(),
            }),
        );
    }

    with_extension_cors(
        (
            StatusCode::OK,
            Json(PairRequestResponse { request_id, code }),
        )
            .into_response(),
        &origin,
    )
}

async fn pairing_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(request_id): AxumPath<String>,
) -> Response {
    let has_origin_header = headers.contains_key(ORIGIN);
    let ext_origin = extract_extension_origin(&headers);
    if has_origin_header && ext_origin.is_none() {
        return api_error(StatusCode::FORBIDDEN, "extension Origin required");
    }

    let now = Instant::now();
    let outcome = {
        let mut guard = state.lock_inner();
        prune_expired_pairings(&mut guard.pairings, now);
        match guard.pairings.get(&request_id) {
            None => Ok((
                PairStatusResponse {
                    status: "expired".to_string(),
                    token: None,
                },
                ext_origin,
            )),
            Some(entry) if ext_origin.as_deref().is_some_and(|o| o != entry.origin) => {
                Err((StatusCode::FORBIDDEN, ext_origin))
            }
            Some(entry) => {
                let cors_origin = ext_origin.or_else(|| Some(entry.origin.clone()));
                match entry.status {
                    PairingState::Pending => Ok((
                        PairStatusResponse {
                            status: "pending".to_string(),
                            token: None,
                        },
                        cors_origin,
                    )),
                    PairingState::Denied => {
                        guard.pairings.remove(&request_id);
                        Ok((
                            PairStatusResponse {
                                status: "denied".to_string(),
                                token: None,
                            },
                            cors_origin,
                        ))
                    }
                    PairingState::Approved => Ok((
                        PairStatusResponse {
                            status: "approved".to_string(),
                            token: Some((*state.extension_token).clone()),
                        },
                        cors_origin,
                    )),
                }
            }
        }
    };

    match outcome {
        Ok((resp, Some(origin))) => {
            with_extension_cors((StatusCode::OK, Json(resp)).into_response(), &origin)
        }
        Ok((resp, None)) => (StatusCode::OK, Json(resp)).into_response(),
        Err((status, Some(origin))) => with_extension_cors(
            api_error(status, "origin mismatch for pairing request"),
            &origin,
        ),
        Err((status, None)) => api_error(status, "origin mismatch for pairing request"),
    }
}

async fn approve_pairing(
    State(state): State<AppState>,
    AxumPath(request_id): AxumPath<String>,
) -> Response {
    resolve_pairing(&state, request_id, PairingState::Approved, "approved")
}

async fn deny_pairing(
    State(state): State<AppState>,
    AxumPath(request_id): AxumPath<String>,
) -> Response {
    resolve_pairing(&state, request_id, PairingState::Denied, "denied")
}

fn resolve_pairing(
    state: &AppState,
    request_id: String,
    target_state: PairingState,
    status_label: &str,
) -> Response {
    let now = Instant::now();
    let mut guard = state.lock_inner();
    prune_expired_pairings(&mut guard.pairings, now);

    let Some(entry) = guard.pairings.get_mut(&request_id) else {
        return api_error(
            StatusCode::NOT_FOUND,
            "pairing request not found or expired",
        );
    };
    if entry.status != PairingState::Pending {
        return api_error(StatusCode::CONFLICT, "pairing request already resolved");
    }
    entry.status = target_state;

    (
        StatusCode::OK,
        Json(PairDecisionResponse {
            request_id,
            status: status_label.to_string(),
        }),
    )
        .into_response()
}

fn publish_ws_event(state: &AppState, event: &WsEvent) {
    if state.events_tx.receiver_count() == 0 {
        return;
    }
    if let Ok(payload) = serde_json::to_string(event) {
        let _ = state.events_tx.send(Arc::<str>::from(payload));
    }
}

fn emit_record_frame(state: &AppState, record: &PersistedDownload, status: &str) {
    if state.events_tx.receiver_count() == 0 {
        return;
    }
    let seg_status = match status {
        "queued" => PersistedStatus::Queued,
        "downloading" | "verifying" => PersistedStatus::Downloading,
        "paused" => PersistedStatus::Paused,
        "completed" => PersistedStatus::Completed,
        _ => PersistedStatus::Failed,
    };
    let segment_progress = build_segment_progress(&record.segments, seg_status);
    let file_missing = status == "completed" && !record.dest_path.is_file();
    publish_ws_event(
        state,
        &WsEvent::Progress(ProgressFrame {
            download_id: record.id.clone(),
            status: status.to_string(),
            downloaded_bytes: sum_segment_bytes(&record.segments),
            total_bytes: record.total_size,
            total_speed_bps: 0,
            eta_seconds: None,
            segments: record.segments.clone(),
            segment_progress,
            last_error: if status == "failed" {
                record.last_error.clone()
            } else {
                None
            },
            file_missing,
        }),
    );
}

fn emit_status_frame(state: &AppState, record: &PersistedDownload, status: PersistedStatus) {
    emit_record_frame(state, record, status.as_str());
}

fn promote_queued(state: &AppState) {
    let to_start: Vec<(String, DownloadEngine, Option<DownloadTaskSpec>, StartGuard)> = {
        let mut guard = state.lock_inner();
        let cap = usize::from(guard.settings.general.max_concurrent_downloads);
        let mut batch = Vec::new();
        while guard.active.len() + guard.starting.len() < cap {
            let Some(next_id) = guard.queue.pop_front() else {
                break;
            };
            if guard.active.contains_key(&next_id) || !guard.starting.insert(next_id.clone()) {
                continue;
            }
            let spec = guard.override_spec_for(&next_id);
            batch.push((
                next_id.clone(),
                guard.engine.clone(),
                spec,
                StartGuard {
                    inner: state.inner.clone(),
                    id: next_id,
                },
            ));
        }
        batch
    };

    for (id, engine, override_spec, start_guard) in to_start {
        let state_clone = state.clone();
        tokio::spawn(async move {
            let (state_chk, id_chk) = (state_clone.clone(), id.clone());
            match engine
                .start_persisted_with_cancel(&id, override_spec, move || {
                    state_chk.lock_inner().cancelled_starting.contains(&id_chk)
                })
                .await
            {
                Ok(Some((handle, join_handle))) => {
                    let outcome = register_active_or_abort(&state_clone, handle, join_handle).await;
                    drop(start_guard);
                    if outcome != RegisterOutcome::Active {
                        promote_queued(&state_clone);
                    }
                }
                Ok(None) => {
                    drop(start_guard);
                    promote_queued(&state_clone);
                }
                Err(err) => {
                    let cancelled = {
                        let mut guard = state_clone.lock_inner();
                        guard.extra_headers.remove(&id);
                        guard.cancelled_starting.remove(&id)
                    };
                    if !cancelled {
                        let (store, id_fail, err_msg) =
                            (state_clone.store.clone(), id.clone(), err.to_string());
                        let failed = tokio::task::spawn_blocking(move || {
                            let mut rec = store.load_download(&id_fail)?;
                            store.save_failed_download(&id_fail, &[], &err_msg)?;
                            rec.last_error = Some(err_msg);
                            Ok::<PersistedDownload, CoreError>(rec)
                        })
                        .await;
                        if let Ok(Ok(rec)) = failed {
                            emit_status_frame(&state_clone, &rec, PersistedStatus::Failed);
                        }
                    }
                    drop(start_guard);
                    promote_queued(&state_clone);
                }
            }
        });
    }
}

async fn register_active_or_abort(
    state: &AppState,
    handle: DownloadHandle,
    join_handle: tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
) -> RegisterOutcome {
    let id = handle.download_id().to_string();
    let initial = handle.progress();
    let now = Instant::now();
    let (done_tx, done_rx) = watch::channel(false);

    let outcome = {
        let mut guard = state.lock_inner();
        guard.starting.remove(&id);
        if guard.cancelled_starting.remove(&id) {
            guard.paused_starting.remove(&id);
            RegisterOutcome::Cancelled
        } else if guard.paused_starting.remove(&id) {
            RegisterOutcome::Paused
        } else {
            guard.active.insert(
                id.clone(),
                ActiveDownload {
                    handle: handle.clone(),
                    done_rx,
                    started_at: now,
                    initial_bytes: initial.downloaded_bytes,
                    last_bytes: initial.downloaded_bytes,
                    last_sample: now,
                    ewma_speed_bps: None,
                    last_speed_bps: 0,
                },
            );
            RegisterOutcome::Active
        }
    };

    if outcome == RegisterOutcome::Cancelled {
        handle.pause();
        let _ = join_handle.await;
        let store = state.store.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(rec) = store.load_download(&id) {
                let _ = remove_file_if_exists(&rec.part_path);
            }
            let _ = store.delete_download(&id);
        })
        .await;
        return RegisterOutcome::Cancelled;
    }

    if outcome == RegisterOutcome::Paused {
        handle.pause();
        let _ = join_handle.await;
        let store = state.store.clone();
        let id_for_pause = id.clone();
        let paused_record = tokio::task::spawn_blocking(move || {
            let mut rec = store.load_download(&id_for_pause)?;
            if rec.status != PersistedStatus::Completed {
                store.save_segments_and_status(&id_for_pause, PersistedStatus::Paused, &[])?;
                rec.status = PersistedStatus::Paused;
            }
            Ok::<PersistedDownload, CoreError>(rec)
        })
        .await;
        if let Ok(Ok(rec)) = paused_record {
            emit_status_frame(state, &rec, rec.status);
        }
        return RegisterOutcome::Paused;
    }

    state.active_notify.notify_one();

    let watcher_state = state.clone();
    tokio::spawn(async move {
        let outcome = join_handle.await;
        let has_subscribers = watcher_state.events_tx.receiver_count() > 0;
        let (status, last_error) = match outcome {
            Ok(Ok(DownloadOutcome::Completed(_))) => (PersistedStatus::Completed, None),
            Ok(Ok(DownloadOutcome::Paused(_))) => (PersistedStatus::Paused, None),
            Ok(Err(err)) => (PersistedStatus::Failed, Some(err.to_string())),
            Err(err) => (PersistedStatus::Failed, Some(err.to_string())),
        };

        let removed = {
            let mut guard = watcher_state.lock_inner();
            if matches!(status, PersistedStatus::Completed | PersistedStatus::Failed) {
                guard.extra_headers.remove(&id);
            }
            guard.active.remove(&id)
        };

        if has_subscribers {
            let progress = handle.progress();
            let total_speed_bps = match removed {
                Some(entry) => completion_speed_bps(
                    entry.last_speed_bps,
                    progress.downloaded_bytes,
                    entry.initial_bytes,
                    entry.started_at.elapsed().as_secs_f64(),
                ),
                None => 0,
            };

            let eta_seconds = if status == PersistedStatus::Completed {
                Some(0)
            } else {
                None
            };

            let segment_progress = build_segment_progress(&progress.segments, status);
            publish_ws_event(
                &watcher_state,
                &WsEvent::Progress(ProgressFrame {
                    download_id: id,
                    status: status.as_str().to_string(),
                    downloaded_bytes: progress.downloaded_bytes,
                    total_bytes: progress.total_bytes,
                    total_speed_bps,
                    eta_seconds,
                    segments: progress.segments,
                    segment_progress,
                    last_error,
                    file_missing: false,
                }),
            );
        }

        promote_queued(&watcher_state);
        let _ = done_tx.send(true);
    });
    RegisterOutcome::Active
}

fn update_ewma_speed(prev: Option<f64>, delta_bytes: u64, dt_secs: f64) -> (Option<f64>, u64) {
    let prev_bps = prev.map_or(0, |v| if v < 1.0 { 0 } else { v.round() as u64 });
    if !dt_secs.is_finite() || dt_secs < EWMA_MIN_DT_SECS {
        return (prev, prev_bps);
    }
    let inst_bps = delta_bytes as f64 / dt_secs;
    if !inst_bps.is_finite() {
        return (prev, prev_bps);
    }
    let next = match prev {
        None if delta_bytes == 0 => return (None, 0),
        None => inst_bps,
        Some(prev_ewma) => {
            let alpha = 1.0 - (-dt_secs / EWMA_TAU_SECS).exp();
            alpha * inst_bps + (1.0 - alpha) * prev_ewma
        }
    };
    if !next.is_finite() || next < 1.0 {
        (Some(0.0), 0)
    } else {
        (Some(next), next.round() as u64)
    }
}

fn completion_speed_bps(
    last_speed_bps: u64,
    downloaded_bytes: u64,
    initial_bytes: u64,
    elapsed_secs: f64,
) -> u64 {
    if last_speed_bps > 0 {
        return last_speed_bps;
    }
    let session_bytes = downloaded_bytes.saturating_sub(initial_bytes);
    if elapsed_secs.is_finite() && elapsed_secs > 0.0 && session_bytes > 0 {
        let speed = session_bytes as f64 / elapsed_secs;
        if speed.is_finite() && speed >= 1.0 {
            return speed.round() as u64;
        }
    }
    0
}

impl ActiveDownload {
    fn sample_throughput(&mut self, downloaded_bytes: u64, now: Instant, elapsed: f64) {
        if elapsed >= EWMA_MIN_DT_SECS {
            let delta = downloaded_bytes.saturating_sub(self.last_bytes);
            let (ewma, speed_bps) = update_ewma_speed(self.ewma_speed_bps, delta, elapsed);
            self.ewma_speed_bps = ewma;
            self.last_speed_bps = speed_bps;
            self.last_bytes = downloaded_bytes;
            self.last_sample = now;
        }
    }
}

fn emit_progress_tick(state: &AppState) {
    let has_subscribers = state.events_tx.receiver_count() > 0;

    let frames: Vec<ProgressFrame> = {
        let mut guard = state.lock_inner();
        if guard.active.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut out = if has_subscribers {
            Vec::with_capacity(guard.active.len())
        } else {
            Vec::new()
        };

        for (id, entry) in guard.active.iter_mut() {
            let elapsed = now.duration_since(entry.last_sample).as_secs_f64();
            if has_subscribers {
                let progress = entry.handle.progress();
                entry.sample_throughput(progress.downloaded_bytes, now, elapsed);
                let speed_bps = entry.last_speed_bps;
                let eta_seconds =
                    compute_eta(progress.downloaded_bytes, progress.total_bytes, speed_bps);

                let segment_progress = build_segment_progress(&progress.segments, progress.status);
                out.push(ProgressFrame {
                    download_id: id.clone(),
                    status: if progress.verifying {
                        "verifying".to_string()
                    } else {
                        progress.status.as_str().to_string()
                    },
                    downloaded_bytes: progress.downloaded_bytes,
                    total_bytes: progress.total_bytes,
                    total_speed_bps: speed_bps,
                    eta_seconds,
                    segments: progress.segments,
                    segment_progress,
                    last_error: None,
                    file_missing: false,
                });
            } else if elapsed >= EWMA_MIN_DT_SECS {
                entry.sample_throughput(entry.handle.downloaded_bytes(), now, elapsed);
            }
        }
        out
    };

    for frame in frames {
        publish_ws_event(state, &WsEvent::Progress(frame));
    }
}

fn compute_eta(downloaded: u64, total: Option<u64>, speed_bps: u64) -> Option<u64> {
    let total = total?;
    if downloaded >= total {
        return Some(0);
    }
    if speed_bps == 0 {
        return None;
    }
    Some((total - downloaded).div_ceil(speed_bps))
}

async fn pause_all_active(state: &AppState) {
    let receivers: Vec<watch::Receiver<bool>> = {
        let mut guard = state.lock_inner();

        guard.queue.clear();
        guard
            .active
            .values()
            .map(|entry| {
                entry.handle.pause();
                entry.done_rx.clone()
            })
            .collect()
    };

    let _ = tokio::time::timeout(PAUSE_WAIT_TIMEOUT, async move {
        for mut done_rx in receivers {
            let _ = done_rx.wait_for(|done| *done).await;
        }
    })
    .await;
}

fn create_private_file_if_missing(path: &Path) -> anyhow::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err)
            .with_context(|| format!("failed to pre-create private file {}", path.display())),
    }
}

fn build_download_item(
    state: &AppState,
    record: PersistedDownload,
    live: Option<DownloadProgress>,
) -> DownloadItem {
    let speed_bps = state
        .lock_inner()
        .active
        .get(&record.id)
        .map_or(0, |a| a.last_speed_bps);
    merge_download_item(record, live, speed_bps)
}

fn build_segment_progress(
    segments: &[SegmentSnapshot],
    status: PersistedStatus,
) -> Vec<SegmentProgress> {
    segments
        .iter()
        .map(|seg| SegmentProgress::from_snapshot(seg, status))
        .collect()
}

fn temp_path_for(record: &PersistedDownload, status: PersistedStatus) -> Option<PathBuf> {
    if status == PersistedStatus::Completed || record.part_path.as_os_str().is_empty() {
        None
    } else {
        Some(record.part_path.clone())
    }
}

fn merge_download_item(
    record: PersistedDownload,
    live: Option<DownloadProgress>,
    speed_bps: u64,
) -> DownloadItem {
    match live {
        Some(progress) => {
            let segments = if progress.segments.is_empty() {
                record.segments.clone()
            } else {
                progress.segments
            };
            let segment_progress = build_segment_progress(&segments, progress.status);
            let temp_path = temp_path_for(&record, progress.status);
            let file_missing =
                progress.status == PersistedStatus::Completed && !record.dest_path.is_file();
            DownloadItem {
                id: record.id,
                url: record.url,
                filename: record.filename,
                dest_path: record.dest_path,
                category: record.category,
                referer: record.referer,
                resumable: record.accept_ranges,
                temp_path,
                created_at: record.created_at,
                updated_at: record.updated_at,
                status: progress.status,
                downloaded_bytes: progress.downloaded_bytes,
                total_bytes: progress.total_bytes.or(record.total_size),
                speed_bps,
                active_workers: progress.active_workers,
                segments,
                segment_progress,
                last_error: if progress.status == PersistedStatus::Failed {
                    record.last_error
                } else {
                    None
                },
                file_missing,
            }
        }
        None => {
            let downloaded_bytes = if record.status == PersistedStatus::Completed {
                record
                    .total_size
                    .unwrap_or_else(|| sum_segment_bytes(&record.segments))
            } else {
                sum_segment_bytes(&record.segments)
            };
            let segment_progress = build_segment_progress(&record.segments, record.status);
            let temp_path = temp_path_for(&record, record.status);
            let file_missing =
                record.status == PersistedStatus::Completed && !record.dest_path.is_file();
            DownloadItem {
                id: record.id,
                url: record.url,
                filename: record.filename,
                dest_path: record.dest_path,
                category: record.category,
                referer: record.referer,
                resumable: record.accept_ranges,
                temp_path,
                created_at: record.created_at,
                updated_at: record.updated_at,
                status: record.status,
                downloaded_bytes,
                total_bytes: record.total_size,
                speed_bps: 0,
                active_workers: 0,
                segments: record.segments,
                segment_progress,
                last_error: record.last_error,
                file_missing,
            }
        }
    }
}

fn sum_segment_bytes(segments: &[SegmentSnapshot]) -> u64 {
    segments
        .iter()
        .map(|s| s.written_byte.saturating_sub(s.start_byte))
        .sum()
}

fn load_settings(path: &Path, fallback: Option<Settings>) -> anyhow::Result<Settings> {
    if path.exists() {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read settings from {}", path.display()))?;
        let parsed: Settings = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse settings JSON at {}", path.display()))?;
        return Ok(parsed);
    }
    Ok(fallback.unwrap_or_default())
}

fn remove_file_if_exists(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn remove_completed_regular_file(path: &Path) -> Result<bool, CoreError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(CoreError::Io(err)),
    };
    if !meta.file_type().is_file() {
        return Ok(false);
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(CoreError::Io(err)),
    }
}

fn api_error(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(ErrorBody {
            error: message.into(),
        }),
    )
        .into_response()
}

fn core_error_response(err: CoreError) -> Response {
    let status = match &err {
        CoreError::InvalidUrl(_) | CoreError::InvalidConfig { .. } => StatusCode::BAD_REQUEST,
        CoreError::DownloadNotFound(_) => StatusCode::NOT_FOUND,
        CoreError::ValidatorMismatch { .. } | CoreError::InvalidState(_) => StatusCode::CONFLICT,
        CoreError::ChecksumMismatch { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        CoreError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
        CoreError::Http(_) | CoreError::HttpStatus { .. } => StatusCode::BAD_GATEWAY,
        CoreError::Io(_) | CoreError::Database(_) | CoreError::WorkerJoin(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    api_error(status, err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ewma_speed_smooths_bursts_decays_to_zero_and_fixes_resume_fallback() {
        assert_eq!(update_ewma_speed(None, 0, 0.25), (None, 0));
        assert_eq!(update_ewma_speed(None, 500, 0.01), (None, 0));
        let (mut ewma, bps) = update_ewma_speed(None, 262_144, 0.25);
        assert_eq!(bps, 1_048_576);
        assert_eq!(update_ewma_speed(ewma, 999_999, 0.04).1, bps);

        for &(delta, dt) in &[(0u64, 0.25), (262_144, 0.25), (0, 0.25), (262_144, 0.25)] {
            let (next, speed) = update_ewma_speed(ewma, delta, dt);
            ewma = next;
            assert!(
                speed > 500_000,
                "burst/zero tick should stay smooth, got {speed}"
            );
        }

        let mut stalled = Some(100.0);
        for _ in 0..40 {
            stalled = update_ewma_speed(stalled, 0, 0.25).0;
        }
        let (clamped, speed) = update_ewma_speed(stalled, 0, 0.25);
        assert_eq!((clamped, speed), (Some(0.0), 0));
        assert_eq!(compute_eta(500, Some(1000), speed), None);

        assert_eq!(
            completion_speed_bps(0, 10_100_000, 10_000_000, 0.1),
            1_000_000
        );
        assert_eq!(completion_speed_bps(0, 10_000_000, 10_000_000, 0.1), 0);
        assert_eq!(
            completion_speed_bps(42_000, 10_100_000, 10_000_000, 0.1),
            42_000
        );
    }
}
