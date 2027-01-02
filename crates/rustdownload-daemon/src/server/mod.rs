mod downloads;
mod pairing;
mod progress;
mod settings;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::header::HOST;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use rustdownload_core::{
    CheckpointStore, CoreError, DownloadEngine, DownloadHandle, DownloadProgress, DownloadTaskSpec,
    ErrorBody, HealthResponse, PairingRequestedEvent, ProgressFrame, Settings, StartAbort,
};
use serde::Serialize;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch, Notify};

use crate::auth::{
    constant_time_eq, default_config_dir, enforce_private_permissions, ensure_private_dir,
    extract_bearer_token, load_or_create_token, AUTH_TOKEN_FILENAME, EXTENSION_TOKEN_FILENAME,
};
use crate::autostart::{default_autostart_path, detect_session_autostart, DEFAULT_DAEMON_EXEC};

use downloads::{
    build_download_item, cancel_download, create_download, delete_download_file, list_downloads,
    pause_all_active, pause_download, promote_queued, resume_download, update_download_options,
    update_download_url,
};
use pairing::{
    approve_pairing, deny_pairing, list_pending_pairings, pair_preflight, pairing_status,
    request_pairing, reset_pairing,
};
use progress::{emit_progress_tick, events_ws, publish_ws_event};
use settings::{check_updates, get_settings, load_settings, update_settings};

pub use rustdownload_core::DEFAULT_PORT;

pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

pub const PAIRING_TTL: Duration = Duration::from_secs(120);

const SETTINGS_FILENAME: &str = "settings.json";
const DATABASE_FILENAME: &str = "state.sqlite";
const EVENTS_CHANNEL_CAPACITY: usize = 256;
const PAIR_BODY_LIMIT_BYTES: usize = 4 * 1024;
const JSON_BODY_LIMIT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub port: u16,
    pub config_dir: PathBuf,
    pub autostart_path: Option<PathBuf>,
    pub exec_path: Option<String>,
    pub initial_settings: Option<Settings>,
    pub pairing_ttl: Duration,
    pub update_api_url: Option<String>,
    pub update_fallback_url: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            config_dir: PathBuf::new(),
            autostart_path: None,
            exec_path: None,
            initial_settings: None,
            pairing_ttl: PAIRING_TTL,
            update_api_url: None,
            update_fallback_url: None,
        }
    }
}

impl ServerConfig {
    pub fn with_paths(port: u16, config_dir: Option<PathBuf>) -> anyhow::Result<Self> {
        #[cfg(windows)]
        let exec_path = {
            let current = std::env::current_exe().ok();
            let tray_exists = current
                .as_deref()
                .is_some_and(|p| p.with_file_name("rustdownload.exe").is_file());
            crate::autostart::resolve_windows_autostart_exec(current.as_deref(), tray_exists)
        };
        #[cfg(not(windows))]
        let exec_path = {
            let current = std::env::current_exe().ok();
            crate::autostart::resolve_unix_autostart_exec(current.as_deref(), |p| p.is_file())
        };
        let (resolved_config_dir, autostart_path) = match config_dir {
            Some(dir) => (dir, default_autostart_path().ok()),
            None => (default_config_dir()?, Some(default_autostart_path()?)),
        };
        Ok(Self {
            port,
            config_dir: resolved_config_dir,
            autostart_path,
            exec_path: Some(exec_path),
            ..Self::default()
        })
    }
}

pub struct RunningDaemon {
    pub addr: SocketAddr,
    pub token: String,
    pub token_path: PathBuf,
    pub extension_token: String,
    pub extension_token_path: PathBuf,
    events_tx: broadcast::Sender<Arc<str>>,
    shutdown_tx: watch::Sender<bool>,
    join_handle: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl RunningDaemon {
    pub async fn shutdown(self) -> anyhow::Result<()> {
        let _ = self.shutdown_tx.send(true);
        self.join_handle.await.context("server task join error")?
    }

    pub async fn wait(self) -> anyhow::Result<()> {
        self.join_handle.await.context("server task join error")?
    }

    pub async fn wait_until<F>(self, signal: F) -> anyhow::Result<()>
    where
        F: std::future::Future<Output = anyhow::Result<()>>,
    {
        let events_tx = self.events_tx;
        let shutdown_tx = self.shutdown_tx;
        let mut join_handle = self.join_handle;
        tokio::select! {
            sig = signal => {
                sig?;
                if events_tx.receiver_count() > 0 {
                    let _ = events_tx.send(Arc::<str>::from("{\"type\":\"shutdown\"}"));
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                let _ = shutdown_tx.send(true);
                join_handle.await.context("server task join error")?
            }
            res = &mut join_handle => {
                res.context("server task join error")?
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ControlWsEvent {
    #[serde(rename = "type")]
    pub(super) kind: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
enum WsEvent {
    Progress(ProgressFrame),
    PairingRequested(PairingRequestedEvent),
    Control(ControlWsEvent),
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
    Consumed,
}

struct PairingRequest {
    origin: String,
    code: String,
    client_name: String,
    status: PairingState,
    expires_at: Instant,
}

struct StartingControl {
    abort_tx: watch::Sender<StartAbort>,
    done_tx: watch::Sender<bool>,
    done_rx: watch::Receiver<bool>,
}

struct DaemonInner {
    engine: DownloadEngine,
    settings: Settings,
    active: HashMap<String, ActiveDownload>,
    starting: HashSet<String>,
    starting_controls: HashMap<String, StartingControl>,
    cancelled_starting: HashSet<String>,
    cancelling: HashSet<String>,
    // Value tracks whether a `paused` WS frame was already emitted for this `starting` download.
    paused_starting: HashMap<String, bool>,
    queue: VecDeque<String>,

    extra_headers: HashMap<String, BTreeMap<String, String>>,
    extension_token: String,
    extension_connected: bool,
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
    armed: bool,
}

impl StartGuard {
    fn new(inner: Arc<Mutex<DaemonInner>>, id: String) -> Self {
        Self {
            inner,
            id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StartGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.finish_starting(&self.id);
    }
}

struct CancelGuard {
    inner: Arc<Mutex<DaemonInner>>,
    id: String,
}

impl CancelGuard {
    fn new(inner: Arc<Mutex<DaemonInner>>, id: String) -> Self {
        Self { inner, id }
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.cancelling.remove(&self.id);
    }
}

#[derive(Clone)]
struct AppState {
    token: Arc<String>,
    extension_token_path: PathBuf,
    settings_path: PathBuf,
    settings_write_lock: Arc<tokio::sync::Mutex<()>>,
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
    fn begin_starting(&mut self, id: &str) -> watch::Receiver<StartAbort> {
        self.starting.insert(id.to_string());
        let (abort_tx, abort_rx) = watch::channel(StartAbort::None);
        let (done_tx, done_rx) = watch::channel(false);
        self.starting_controls.insert(
            id.to_string(),
            StartingControl {
                abort_tx,
                done_tx,
                done_rx,
            },
        );
        abort_rx
    }

    fn finish_starting(&mut self, id: &str) {
        self.starting.remove(id);
        self.cancelled_starting.remove(id);
        self.paused_starting.remove(id);
        if let Some(ctrl) = self.starting_controls.remove(id) {
            let _ = ctrl.done_tx.send(true);
        }
    }

    fn override_spec_for(&self, id: &str) -> Option<DownloadTaskSpec> {
        self.extra_headers.get(id).map(|headers| DownloadTaskSpec {
            headers: headers.clone(),
            ..Default::default()
        })
    }
}

struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    fn bad_gateway(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, message)
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl From<CoreError> for ApiError {
    fn from(err: CoreError) -> Self {
        let status = match &err {
            CoreError::InvalidUrl(_) | CoreError::InvalidConfig { .. } => StatusCode::BAD_REQUEST,
            CoreError::DownloadNotFound(_) => StatusCode::NOT_FOUND,
            CoreError::ValidatorMismatch { .. } | CoreError::InvalidState(_) => {
                StatusCode::CONFLICT
            }
            CoreError::ChecksumMismatch { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            CoreError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            CoreError::Http(_) | CoreError::HttpStatus { .. } => StatusCode::BAD_GATEWAY,
            CoreError::Io(_) | CoreError::Database(_) | CoreError::WorkerJoin(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        Self::new(status, err.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

async fn run_store<T, F>(store: &CheckpointStore, op: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(CheckpointStore) -> Result<T, CoreError> + Send + 'static,
{
    let store = store.clone();
    tokio::task::spawn_blocking(move || op(store))
        .await
        .map_err(|err| ApiError::internal(err.to_string()))?
        .map_err(ApiError::from)
}

async fn load_item_response(
    state: &AppState,
    id: &str,
    status: StatusCode,
    live: Option<DownloadProgress>,
) -> Result<Response, ApiError> {
    let id_owned = id.to_string();
    let (rec, file_missing) = run_store(&state.store, move |store| {
        let rec = store.load_download(&id_owned)?;
        let missing =
            rec.status == rustdownload_core::PersistedStatus::Completed && !rec.dest_path.is_file();
        Ok((rec, missing))
    })
    .await?;
    Ok((
        status,
        Json(build_download_item(state, rec, live, file_missing)),
    )
        .into_response())
}

pub async fn start_server(config: ServerConfig) -> anyhow::Result<RunningDaemon> {
    let pairing_ttl = config.pairing_ttl;
    let update_api_url = config
        .update_api_url
        .unwrap_or_else(|| settings::GITHUB_RELEASES_API_URL.to_string());
    let update_fallback_url = config
        .update_fallback_url
        .unwrap_or_else(|| settings::GITHUB_RELEASES_LATEST_URL.to_string());
    ensure_private_dir(&config.config_dir).with_context(|| {
        format!(
            "failed to create daemon config directory {}",
            config.config_dir.display()
        )
    })?;

    let settings_path = config.config_dir.join(SETTINGS_FILENAME);
    if settings_path.exists() {
        enforce_private_permissions(&settings_path)?;
    }
    let has_initial_override = config.initial_settings.is_some();
    let mut settings = load_settings(&settings_path, config.initial_settings)?;
    settings
        .validate()
        .context("invalid rustdownload-daemon settings")?;

    // Claim the loopback listener BEFORE creating tokens or mutating SQLite so a duplicate
    // daemon launch fails on bind without resetting a live daemon's active downloads to paused.
    let bind_addr = SocketAddr::from(([127, 0, 0, 1], config.port));
    let listener = TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("failed to bind rustdownload-daemon to {bind_addr}"))?;
    let local_addr = listener
        .local_addr()
        .context("failed to determine bound socket address")?;

    let resolved_exec_path = config
        .exec_path
        .unwrap_or_else(|| DEFAULT_DAEMON_EXEC.to_string());

    if !has_initial_override {
        if let Some(autostart_path) = config.autostart_path.as_deref() {
            if default_autostart_path()
                .ok()
                .is_some_and(|p| p == autostart_path)
            {
                let path_owned = autostart_path.to_path_buf();
                let exec_owned = resolved_exec_path.clone();
                if let Ok(Some(os_enabled)) = tokio::task::spawn_blocking(move || {
                    detect_session_autostart(&path_owned, &exec_owned)
                })
                .await
                {
                    settings.general.autostart = os_enabled;
                }
            }
        }
    }

    let token_path = config.config_dir.join(AUTH_TOKEN_FILENAME);
    let token = load_or_create_token(&token_path)?;
    let extension_token_path = config.config_dir.join(EXTENSION_TOKEN_FILENAME);
    let extension_token = load_or_create_token(&extension_token_path)?;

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
    let events_tx_daemon = events_tx.clone();
    let state = AppState {
        token: Arc::new(token.clone()),
        extension_token_path: extension_token_path.clone(),
        settings_path,
        settings_write_lock: Arc::new(tokio::sync::Mutex::new(())),
        autostart_path: config.autostart_path,
        exec_path: resolved_exec_path,
        pairing_ttl,
        update_api_url: Arc::new(update_api_url),
        update_fallback_url: Arc::new(update_fallback_url),
        store,
        inner: Arc::new(Mutex::new(DaemonInner {
            engine,
            settings,
            active: HashMap::new(),
            starting: HashSet::new(),
            starting_controls: HashMap::new(),
            cancelled_starting: HashSet::new(),
            cancelling: HashSet::new(),
            paused_starting: HashMap::new(),
            queue: VecDeque::from(queued_ids),
            extra_headers: HashMap::new(),
            extension_token: extension_token.clone(),
            extension_connected: false,
            pairings: HashMap::new(),
            pair_request_times: VecDeque::new(),
        })),
        active_notify: Arc::new(Notify::new()),
        events_tx,
        shutdown_tx: shutdown_tx.clone(),
    };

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
        events_tx: events_tx_daemon,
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
        .route(
            "/api/v1/downloads/:id/options",
            patch(update_download_options).layer(DefaultBodyLimit::max(JSON_BODY_LIMIT_BYTES)),
        )
        .route("/api/v1/downloads/:id/file", delete(delete_download_file))
        .route("/api/v1/pair/pending", get(list_pending_pairings))
        .route("/api/v1/pair/reset", post(reset_pairing))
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
            get(pairing_status)
                .post(pairing_status)
                .options(pair_preflight)
                .layer(DefaultBodyLimit::max(PAIR_BODY_LIMIT_BYTES)),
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
        &WsEvent::Control(ControlWsEvent {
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
    let (scope, notify_connected) = if is_master {
        (AuthScope::Master, false)
    } else {
        let mut guard = state.lock_inner();
        let is_ext = constant_time_eq(token.as_bytes(), guard.extension_token.as_bytes());
        if !is_ext {
            return api_error(StatusCode::UNAUTHORIZED, "unauthorized");
        }
        let became_connected = !guard.extension_connected;
        guard.extension_connected = true;
        (AuthScope::Extension, became_connected)
    };
    if notify_connected {
        publish_ws_event(
            &state,
            &WsEvent::Control(ControlWsEvent {
                kind: "pairing_changed".to_string(),
            }),
        );
    }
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

fn api_error(status: StatusCode, message: impl Into<String>) -> Response {
    ApiError::new(status, message).into_response()
}
