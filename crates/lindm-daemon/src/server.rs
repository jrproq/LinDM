use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ORIGIN, VARY,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use lindm_core::{
    validate_download_url, CancelResponse, CheckpointStore, CoreError, CreateDownloadRequest,
    DownloadEngine, DownloadHandle, DownloadItem, DownloadOutcome, DownloadProgress,
    DownloadTaskSpec, ErrorBody, HealthResponse, PairDecisionResponse, PairRequestBody,
    PairRequestResponse, PairStatusResponse, PairingRequestedEvent, PersistedDownload,
    PersistedStatus, ProgressFrame, SegmentSnapshot, Settings,
};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, oneshot, watch};

use crate::auth::{
    constant_time_eq, default_config_dir, enforce_private_permissions, ensure_private_dir,
    extract_bearer_token, load_or_create_token, write_private_file, AUTH_TOKEN_FILENAME,
};
use crate::autostart::{
    default_autostart_path, set_autostart_at, set_autostart_for_session, DEFAULT_DAEMON_EXEC,
};

/// Default loopback port for `lindm-daemon`.
pub const DEFAULT_PORT: u16 = 47291;

/// Throttle interval for live WebSocket progress frames.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Default expiration window for in-memory browser pairing requests.
pub const PAIRING_TTL: Duration = Duration::from_secs(120);

const SETTINGS_FILENAME: &str = "settings.json";
const DATABASE_FILENAME: &str = "state.sqlite";
const PAUSE_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const EVENTS_CHANNEL_CAPACITY: usize = 256;
const MAX_PENDING_PAIRINGS: usize = 32;
const MAX_PENDING_PAIRINGS_PER_ORIGIN: usize = 2;
const MAX_CLIENT_NAME_CHARS: usize = 64;
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// Configuration for starting the `lindm-daemon` HTTP + WebSocket server.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub port: u16,
    pub config_dir: PathBuf,
    pub autostart_path: Option<PathBuf>,
    pub exec_path: Option<String>,
    pub initial_settings: Option<Settings>,
}

impl ServerConfig {
    /// Builds a configuration using default `~/.config/lindm` and `~/.config/autostart` paths.
    pub fn with_default_paths(port: u16) -> anyhow::Result<Self> {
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

/// Handle to a running `lindm-daemon` server instance.
pub struct RunningDaemon {
    pub addr: SocketAddr,
    pub token: String,
    pub token_path: PathBuf,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl RunningDaemon {
    /// Gracefully stops the HTTP/WS server and background progress ticker.
    pub async fn shutdown(mut self) -> anyhow::Result<()> {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        self.join_handle
            .await
            .map_err(|err| anyhow::anyhow!("server task join error: {err}"))?
    }

    /// Waits for the server to stop on its own (or until an external shutdown signal).
    pub async fn wait(self) -> anyhow::Result<()> {
        self.join_handle
            .await
            .map_err(|err| anyhow::anyhow!("server task join error: {err}"))?
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum WsEvent {
    Progress(ProgressFrame),
    PairingRequested(PairingRequestedEvent),
}

struct ActiveDownload {
    handle: DownloadHandle,
    done_rx: watch::Receiver<bool>,
    started_at: Instant,
    last_bytes: u64,
    last_sample: Instant,
    last_speed_bps: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairingState {
    Pending,
    Approved,
    Denied,
}

struct PairingRequest {
    origin: String,
    status: PairingState,
    expires_at: Instant,
}

struct DaemonInner {
    engine: DownloadEngine,
    settings: Settings,
    active: HashMap<String, ActiveDownload>,
    resuming: HashSet<String>,
    // shortcut: arbitrary extra headers live in memory; category/referer/user_agent/cookies persist in SQLite
    extra_headers: HashMap<String, BTreeMap<String, String>>,
    pairings: HashMap<String, PairingRequest>,
}

struct ResumeGuard {
    inner: Arc<Mutex<DaemonInner>>,
    id: String,
}

impl Drop for ResumeGuard {
    fn drop(&mut self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.resuming.remove(&self.id);
    }
}

#[derive(Clone)]
struct AppState {
    token: Arc<String>,
    settings_path: PathBuf,
    autostart_path: Option<PathBuf>,
    exec_path: String,
    pairing_ttl: Duration,
    store: CheckpointStore,
    inner: Arc<Mutex<DaemonInner>>,
    events_tx: broadcast::Sender<WsEvent>,
}

/// Starts the `lindm-daemon` HTTP + WebSocket server bound exclusively to `127.0.0.1:<port>`.
pub async fn start_server(config: ServerConfig) -> anyhow::Result<RunningDaemon> {
    start_server_with_pairing_ttl(config, PAIRING_TTL).await
}

/// Starts `lindm-daemon` with a custom pairing request TTL (used by integration tests).
pub async fn start_server_with_pairing_ttl(
    config: ServerConfig,
    pairing_ttl: Duration,
) -> anyhow::Result<RunningDaemon> {
    ensure_private_dir(&config.config_dir).with_context(|| {
        format!(
            "failed to create daemon config directory {}",
            config.config_dir.display()
        )
    })?;

    let token_path = config.config_dir.join(AUTH_TOKEN_FILENAME);
    let token = load_or_create_token(&token_path)?;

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
    let engine = DownloadEngine::with_store(settings.clone(), store.clone())
        .context("failed to initialize download engine")?;

    let (events_tx, _) = broadcast::channel(EVENTS_CHANNEL_CAPACITY);
    let state = AppState {
        token: Arc::new(token.clone()),
        settings_path,
        autostart_path: config.autostart_path,
        exec_path: config
            .exec_path
            .unwrap_or_else(|| DEFAULT_DAEMON_EXEC.to_string()),
        pairing_ttl,
        store,
        inner: Arc::new(Mutex::new(DaemonInner {
            engine,
            settings,
            active: HashMap::new(),
            resuming: HashSet::new(),
            extra_headers: HashMap::new(),
            pairings: HashMap::new(),
        })),
        events_tx,
    };

    // Always bind exclusively to IPv4 loopback.
    let bind_addr = SocketAddr::from(([127, 0, 0, 1], config.port));
    let listener = TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("failed to bind lindm-daemon to {bind_addr}"))?;
    let local_addr = listener
        .local_addr()
        .context("failed to determine bound socket address")?;

    let router = build_router(state.clone());
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let (ticker_stop_tx, mut ticker_stop_rx) = watch::channel(false);

    let ticker_state = state.clone();
    let ticker_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(PROGRESS_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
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
                let _ = shutdown_rx.await;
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
        shutdown_tx: Some(shutdown_tx),
        join_handle,
    })
}

fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route(
            "/api/v1/downloads",
            post(create_download).get(list_downloads),
        )
        .route("/api/v1/downloads/:id/pause", post(pause_download))
        .route("/api/v1/downloads/:id/resume", post(resume_download))
        .route("/api/v1/downloads/:id/cancel", post(cancel_download))
        .route(
            "/api/v1/settings",
            get(get_settings).put(update_settings),
        )
        .route("/api/v1/pair/approve/:request_id", post(approve_pairing))
        .route("/api/v1/pair/deny/:request_id", post(deny_pairing))
        .route("/api/v1/events", get(events_ws))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer_auth,
        ));

    Router::new()
        .route("/health", get(health))
        .route(
            "/api/v1/pair/request",
            post(request_pairing).options(pair_preflight),
        )
        .route(
            "/api/v1/pair/status/:request_id",
            get(pairing_status).options(pair_preflight),
        )
        .merge(protected)
        .with_state(state)
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    })
}

async fn require_bearer_auth(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    match extract_bearer_token(req.headers()) {
        Some(token) if constant_time_eq(token.as_bytes(), state.token.as_bytes()) => {
            next.run(req).await
        }
        _ => api_error(StatusCode::UNAUTHORIZED, "unauthorized"),
    }
}

async fn create_download(
    State(state): State<AppState>,
    Json(req): Json<CreateDownloadRequest>,
) -> Response {
    if let Err(err) = validate_download_url(&req.url) {
        return api_error(StatusCode::BAD_REQUEST, err.to_string());
    }

    let engine = {
        let guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.engine.clone()
    };

    let extra_headers = req.headers.clone();

    let spec = DownloadTaskSpec {
        id: None,
        url: req.url,
        filename: req.filename,
        user_agent: req.user_agent,
        referer: req.referer,
        cookies: req.cookies,
        headers: req.headers,
        category: req.category,
        bandwidth_limit_kbps: None,
    };

    let (handle, join_handle) = match engine.start_download(spec).await {
        Ok(pair) => pair,
        Err(err) => return core_error_response(err),
    };

    let download_id = handle.download_id().to_string();
    if !extra_headers.is_empty() {
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.extra_headers.insert(download_id.clone(), extra_headers);
    }

    register_active_download(&state, handle.clone(), join_handle);

    let store = state.store.clone();
    let id_for_load = download_id.clone();
    let record_res = tokio::task::spawn_blocking(move || store.load_download(&id_for_load)).await;
    match record_res {
        Ok(Ok(record)) => {
            let item = build_download_item(&state, record, Some(handle.progress()));
            (StatusCode::CREATED, Json(item)).into_response()
        }
        Ok(Err(err)) => core_error_response(err),
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to load created download: {err}"),
        ),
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
        let guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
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

async fn pause_download(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let active_pair = {
        let guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .active
            .get(&id)
            .map(|a| (a.handle.clone(), a.done_rx.clone()))
    };

    if let Some((handle, mut done_rx)) = active_pair {
        handle.pause();
        let _ = tokio::time::timeout(PAUSE_WAIT_TIMEOUT, done_rx.wait_for(|done| *done)).await;
    }

    let store = state.store.clone();
    let id_for_load = id.clone();
    match tokio::task::spawn_blocking(move || store.load_download(&id_for_load)).await {
        Ok(Ok(record)) => {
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
    let (already_active, engine, override_spec, _resume_guard) = {
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(live) = guard.active.get(&id).map(|a| a.handle.progress()) {
            (Some(live), guard.engine.clone(), None, None)
        } else {
            if !guard.resuming.insert(id.clone()) {
                return api_error(StatusCode::CONFLICT, "download is already resuming");
            }
            let resume_guard = ResumeGuard {
                inner: state.inner.clone(),
                id: id.clone(),
            };
            let spec = guard.extra_headers.get(&id).map(|headers| DownloadTaskSpec {
                headers: headers.clone(),
                ..Default::default()
            });
            (None, guard.engine.clone(), spec, Some(resume_guard))
        }
    };

    if let Some(progress) = already_active {
        let store = state.store.clone();
        let id_for_load = id.clone();
        return match tokio::task::spawn_blocking(move || store.load_download(&id_for_load)).await {
            Ok(Ok(record)) => {
                let item = build_download_item(&state, record, Some(progress));
                (StatusCode::OK, Json(item)).into_response()
            }
            Ok(Err(err)) => core_error_response(err),
            Err(err) => api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to load active download: {err}"),
            ),
        };
    }

    let (handle, join_handle) = match engine.resume_download(&id, override_spec).await {
        Ok(pair) => pair,
        Err(err) => return core_error_response(err),
    };

    register_active_download(&state, handle.clone(), join_handle);

    let store = state.store.clone();
    let id_for_load = id.clone();
    match tokio::task::spawn_blocking(move || store.load_download(&id_for_load)).await {
        Ok(Ok(record)) => {
            let item = build_download_item(&state, record, Some(handle.progress()));
            (StatusCode::OK, Json(item)).into_response()
        }
        Ok(Err(err)) => core_error_response(err),
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to load resumed download: {err}"),
        ),
    }
}

async fn cancel_download(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let active_pair = {
        let guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .active
            .get(&id)
            .map(|a| (a.handle.clone(), a.done_rx.clone()))
    };

    if let Some((handle, mut done_rx)) = active_pair {
        handle.pause();
        let _ = tokio::time::timeout(PAUSE_WAIT_TIMEOUT, done_rx.wait_for(|done| *done)).await;
    }

    let store = state.store.clone();
    let id_for_cancel = id.clone();
    let record = match tokio::task::spawn_blocking(move || -> Result<PersistedDownload, CoreError> {
        let rec = store.load_download(&id_for_cancel)?;
        let _ = remove_file_if_exists(&rec.part_path);
        let _ = store.delete_download(&id_for_cancel)?;
        Ok(rec)
    })
    .await
    {
        Ok(Ok(rec)) => rec,
        Ok(Err(err)) => return core_error_response(err),
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to cancel download: {err}"),
            );
        }
    };

    {
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.active.remove(&id);
        guard.extra_headers.remove(&id);
    }

    let downloaded = sum_segment_bytes(&record.segments);
    let _ = state.events_tx.send(WsEvent::Progress(ProgressFrame {
        download_id: id.clone(),
        status: "cancelled".to_string(),
        downloaded_bytes: downloaded,
        total_bytes: record.total_size,
        total_speed_bps: 0,
        eta_seconds: None,
        segments: record.segments,
    }));

    (
        StatusCode::OK,
        Json(CancelResponse {
            id,
            status: "cancelled".to_string(),
        }),
    )
        .into_response()
}

async fn get_settings(State(state): State<AppState>) -> Json<Settings> {
    let settings = {
        let guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.settings.clone()
    };
    Json(settings)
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
    let prev_autostart = {
        let guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.settings.general.autostart
    };

    let persist_res = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        write_private_file(&settings_path, &serialized)?;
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
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let limit = new_settings.general.bandwidth_limit_kbps;
        for active in guard.active.values() {
            active.handle.set_bandwidth_limit_kbps(limit);
        }
        guard.engine = new_engine;
        guard.settings = new_settings.clone();
    }

    (StatusCode::OK, Json(new_settings)).into_response()
}

async fn events_ws(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    let rx = state.events_tx.subscribe();
    ws.on_upgrade(move |socket| serve_ws(socket, rx))
}

async fn send_ws_message(socket: &mut WebSocket, msg: Message) -> bool {
    matches!(
        tokio::time::timeout(WS_SEND_TIMEOUT, socket.send(msg)).await,
        Ok(Ok(()))
    )
}

async fn serve_ws(mut socket: WebSocket, mut rx: broadcast::Receiver<WsEvent>) {
    loop {
        tokio::select! {
            recv = rx.recv() => {
                match recv {
                    Ok(frame) => {
                        let Ok(payload) = serde_json::to_string(&frame) else {
                            continue;
                        };
                        if !send_ws_message(&mut socket, Message::Text(payload)).await {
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
    let raw = headers.get(ORIGIN)?.to_str().ok()?.trim();
    let rest = raw
        .strip_prefix("chrome-extension://")
        .or_else(|| raw.strip_prefix("moz-extension://"))?;
    if rest.is_empty() || rest.contains('/') || rest.contains(char::is_whitespace) {
        return None;
    }
    Some(raw.to_string())
}

fn with_extension_cors(mut resp: Response, origin: &str) -> Response {
    if let Ok(val) = HeaderValue::from_str(origin) {
        resp.headers_mut()
            .insert(ACCESS_CONTROL_ALLOW_ORIGIN, val);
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

fn generate_pairing_id_and_code() -> anyhow::Result<(String, String)> {
    let mut id_bytes = [0u8; 16];
    getrandom::getrandom(&mut id_bytes)
        .map_err(|err| anyhow::anyhow!("failed to generate pairing request id: {err}"))?;
    let mut request_id = String::with_capacity(32);
    for b in id_bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut request_id, "{b:02x}");
    }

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
        .collect::<String>()
        .trim()
        .chars()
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
    body: Option<Json<PairRequestBody>>,
) -> Response {
    let Some(origin) = extract_extension_origin(&headers) else {
        return api_error(StatusCode::FORBIDDEN, "extension Origin required");
    };

    let client_name = sanitize_client_name(body.and_then(|Json(b)| b.client_name), &origin);

    let (request_id, code) = match generate_pairing_id_and_code() {
        Ok(pair) => pair,
        Err(err) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };

    let now = Instant::now();
    let expires_at = now + state.pairing_ttl;
    {
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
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
        guard.pairings.insert(
            request_id.clone(),
            PairingRequest {
                origin: origin.clone(),
                status: PairingState::Pending,
                expires_at,
            },
        );
    }

    let _ = state.events_tx.send(WsEvent::PairingRequested(
        PairingRequestedEvent {
            kind: "pairing_requested".to_string(),
            request_id: request_id.clone(),
            code: code.clone(),
            client_name,
        },
    ));

    with_extension_cors(
        (StatusCode::OK, Json(PairRequestResponse { request_id, code })).into_response(),
        &origin,
    )
}

async fn pairing_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(request_id): AxumPath<String>,
) -> Response {
    let Some(origin) = extract_extension_origin(&headers) else {
        return api_error(StatusCode::FORBIDDEN, "extension Origin required");
    };

    let now = Instant::now();
    let outcome = {
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        prune_expired_pairings(&mut guard.pairings, now);
        match guard.pairings.get(&request_id) {
            None => Ok(PairStatusResponse {
                status: "expired".to_string(),
                token: None,
            }),
            Some(entry) if entry.origin != origin => Err(StatusCode::FORBIDDEN),
            Some(entry) => match entry.status {
                PairingState::Pending => Ok(PairStatusResponse {
                    status: "pending".to_string(),
                    token: None,
                }),
                PairingState::Denied => {
                    guard.pairings.remove(&request_id);
                    Ok(PairStatusResponse {
                        status: "denied".to_string(),
                        token: None,
                    })
                }
                PairingState::Approved => {
                    // Once-only token delivery: consume immediately.
                    guard.pairings.remove(&request_id);
                    Ok(PairStatusResponse {
                        status: "approved".to_string(),
                        token: Some((*state.token).clone()),
                    })
                }
            },
        }
    };

    match outcome {
        Ok(resp) => with_extension_cors((StatusCode::OK, Json(resp)).into_response(), &origin),
        Err(status) => api_error(status, "origin mismatch for pairing request"),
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
    let mut guard = state
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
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

fn register_active_download(
    state: &AppState,
    handle: DownloadHandle,
    join_handle: tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
) {
    let id = handle.download_id().to_string();
    let initial = handle.progress();
    let now = Instant::now();
    let (done_tx, done_rx) = watch::channel(false);

    {
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.active.insert(
            id.clone(),
            ActiveDownload {
                handle: handle.clone(),
                done_rx,
                started_at: now,
                last_bytes: initial.downloaded_bytes,
                last_sample: now,
                last_speed_bps: 0,
            },
        );
    }

    let watcher_state = state.clone();
    tokio::spawn(async move {
        let outcome = join_handle.await;
        let progress = handle.progress();
        let status = match outcome {
            Ok(Ok(DownloadOutcome::Completed(_))) => PersistedStatus::Completed,
            Ok(Ok(DownloadOutcome::Paused(_))) => PersistedStatus::Paused,
            Ok(Err(_)) | Err(_) => PersistedStatus::Failed,
        };

        let removed = {
            let mut guard = watcher_state
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if status == PersistedStatus::Completed {
                guard.extra_headers.remove(&id);
            }
            guard.active.remove(&id)
        };

        let total_speed_bps = match removed {
            Some(entry) if entry.last_speed_bps > 0 => entry.last_speed_bps,
            Some(entry) => {
                let elapsed = entry.started_at.elapsed().as_secs_f64();
                if elapsed > 0.0 && progress.downloaded_bytes > 0 {
                    (progress.downloaded_bytes as f64 / elapsed).round() as u64
                } else {
                    0
                }
            }
            None => 0,
        };

        let eta_seconds = if status == PersistedStatus::Completed {
            Some(0)
        } else {
            None
        };

        let _ = watcher_state.events_tx.send(WsEvent::Progress(ProgressFrame {
            download_id: id,
            status: status_to_str(status).to_string(),
            downloaded_bytes: progress.downloaded_bytes,
            total_bytes: progress.total_bytes,
            total_speed_bps,
            eta_seconds,
            segments: progress.segments,
        }));

        let _ = done_tx.send(true);
    });
}

fn emit_progress_tick(state: &AppState) {
    let has_subscribers = state.events_tx.receiver_count() > 0;

    let frames: Vec<ProgressFrame> = {
        let mut guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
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
            let progress = entry.handle.progress();
            let elapsed = now.duration_since(entry.last_sample).as_secs_f64();
            let delta = progress.downloaded_bytes.saturating_sub(entry.last_bytes);
            let speed_bps = if elapsed > 0.0 {
                (delta as f64 / elapsed).round() as u64
            } else {
                entry.last_speed_bps
            };

            entry.last_bytes = progress.downloaded_bytes;
            entry.last_sample = now;
            entry.last_speed_bps = speed_bps;

            if has_subscribers {
                let eta_seconds =
                    compute_eta(progress.downloaded_bytes, progress.total_bytes, speed_bps);

                out.push(ProgressFrame {
                    download_id: id.clone(),
                    status: status_to_str(progress.status).to_string(),
                    downloaded_bytes: progress.downloaded_bytes,
                    total_bytes: progress.total_bytes,
                    total_speed_bps: speed_bps,
                    eta_seconds,
                    segments: progress.segments,
                });
            }
        }
        out
    };

    for frame in frames {
        let _ = state.events_tx.send(WsEvent::Progress(frame));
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
        let guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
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
    let speed_bps = {
        let guard = state
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .active
            .get(&record.id)
            .map(|a| a.last_speed_bps)
            .unwrap_or(0)
    };
    merge_download_item(record, live, speed_bps)
}

fn merge_download_item(
    record: PersistedDownload,
    live: Option<DownloadProgress>,
    speed_bps: u64,
) -> DownloadItem {
    match live {
        Some(progress) => DownloadItem {
            id: record.id,
            url: record.url,
            filename: record.filename,
            dest_path: record.dest_path,
            category: record.category,
            status: progress.status,
            downloaded_bytes: progress.downloaded_bytes,
            total_bytes: progress.total_bytes.or(record.total_size),
            speed_bps,
            active_workers: progress.active_workers,
            segments: if progress.segments.is_empty() {
                record.segments
            } else {
                progress.segments
            },
        },
        None => {
            let downloaded_bytes = if record.status == PersistedStatus::Completed {
                record
                    .total_size
                    .unwrap_or_else(|| sum_segment_bytes(&record.segments))
            } else {
                sum_segment_bytes(&record.segments)
            };
            DownloadItem {
                id: record.id,
                url: record.url,
                filename: record.filename,
                dest_path: record.dest_path,
                category: record.category,
                status: record.status,
                downloaded_bytes,
                total_bytes: record.total_size,
                speed_bps: 0,
                active_workers: 0,
                segments: record.segments,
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

fn status_to_str(status: PersistedStatus) -> &'static str {
    match status {
        PersistedStatus::Downloading => "downloading",
        PersistedStatus::Paused => "paused",
        PersistedStatus::Completed => "completed",
        PersistedStatus::Failed => "failed",
    }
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
        CoreError::Http(_) | CoreError::HttpStatus { .. } => StatusCode::BAD_GATEWAY,
        CoreError::Io(_) | CoreError::Database(_) | CoreError::WorkerJoin(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    api_error(status, err.to_string())
}
