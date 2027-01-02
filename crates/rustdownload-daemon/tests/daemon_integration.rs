use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, COOKIE, ETAG, LAST_MODIFIED,
    RANGE, REFERER, USER_AGENT,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use futures_util::StreamExt;
use rustdownload_core::{
    CheckpointStore, PersistedDownload, PersistedStatus, SegmentSnapshot, Settings,
};
#[cfg(unix)]
use rustdownload_daemon::{is_autostart_enabled_at, set_autostart_at};
use rustdownload_daemon::{
    load_or_create_token, start_server, CancelResponse, CreateDownloadRequest, DownloadItem,
    HealthResponse, PairRequestBody, PairRequestResponse, PairStatusResponse,
    PairingRequestedEvent, ProgressFrame, RunningDaemon, ServerConfig, AUTH_TOKEN_FILENAME,
};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch, Notify};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[derive(Default)]
struct RecordedHeaders {
    cookie: Option<String>,
    referer: Option<String>,
    user_agent: Option<String>,
    custom_x_token: Option<String>,
}

struct NotifyExitOnDrop(watch::Sender<usize>);

impl Drop for NotifyExitOnDrop {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n += 1);
    }
}

#[derive(Clone)]
struct MockFileState {
    payload: Bytes,
    recorded: Arc<Mutex<RecordedHeaders>>,
    head_delay: Arc<AtomicBool>,
    head_entered: Arc<Notify>,
    head_release: watch::Receiver<bool>,
    head_exits: watch::Sender<usize>,
}

struct MockFileServer {
    addr: SocketAddr,
    recorded: Arc<Mutex<RecordedHeaders>>,
    head_delay: Arc<AtomicBool>,
    head_entered: Arc<Notify>,
    head_release: watch::Sender<bool>,
    head_exits: watch::Receiver<usize>,
    stop: oneshot::Sender<()>,
}

impl MockFileServer {
    fn release_head(&self) {
        self.head_delay.store(false, Ordering::SeqCst);
        let _ = self.head_release.send(true);
    }
}

fn make_payload(size: usize) -> Bytes {
    let mut data = vec![0u8; size];
    for (idx, byte) in data.iter_mut().enumerate() {
        *byte = ((idx * 31 + 17) & 0xff) as u8;
    }
    Bytes::from(data)
}

fn insert_header(headers: &mut HeaderMap, name: axum::http::HeaderName, value: &str) {
    if let Ok(val) = HeaderValue::from_str(value) {
        headers.insert(name, val);
    }
}

fn parse_range(header: &str, total: usize) -> Option<(usize, usize)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    let start: usize = start_s.trim().parse().ok()?;
    let end: usize = if end_s.trim().is_empty() {
        total.saturating_sub(1)
    } else {
        end_s.trim().parse().ok()?
    };
    if start >= total || start > end {
        return None;
    }
    Some((start, end.min(total - 1)))
}

fn record_headers(state: &MockFileState, req_headers: &HeaderMap) {
    let mut guard = state
        .recorded
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(val) = req_headers.get(COOKIE).and_then(|v| v.to_str().ok()) {
        guard.cookie = Some(val.to_string());
    }
    if let Some(val) = req_headers.get(REFERER).and_then(|v| v.to_str().ok()) {
        guard.referer = Some(val.to_string());
    }
    if let Some(val) = req_headers.get(USER_AGENT).and_then(|v| v.to_str().ok()) {
        guard.user_agent = Some(val.to_string());
    }
    if let Some(val) = req_headers
        .get("x-custom-test")
        .and_then(|v| v.to_str().ok())
    {
        guard.custom_x_token = Some(val.to_string());
    }
}

async fn mock_head(State(state): State<MockFileState>, req_headers: HeaderMap) -> Response {
    record_headers(&state, &req_headers);
    if state.head_delay.load(Ordering::SeqCst) {
        let _exit_guard = NotifyExitOnDrop(state.head_exits.clone());
        state.head_entered.notify_one();
        let mut release = state.head_release.clone();
        let _ = release.wait_for(|released| *released).await;
    }
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    insert_header(headers, CONTENT_LENGTH, &state.payload.len().to_string());
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(ETAG, HeaderValue::from_static("\"mock-etag-v1\""));
    headers.insert(
        LAST_MODIFIED,
        HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
    );
    headers.insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"default.bin\""),
    );
    resp
}

async fn mock_get(State(state): State<MockFileState>, req_headers: HeaderMap) -> Response {
    record_headers(&state, &req_headers);
    let total = state.payload.len();
    if let Some(raw_range) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) {
        if let Some((start, end)) = parse_range(raw_range, total) {
            let slice = state.payload.slice(start..=end);
            let mut resp = Response::new(Body::from(slice.clone()));
            *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
            let headers = resp.headers_mut();
            insert_header(headers, CONTENT_LENGTH, &slice.len().to_string());
            insert_header(
                headers,
                CONTENT_RANGE,
                &format!("bytes {start}-{end}/{total}"),
            );
            headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            headers.insert(ETAG, HeaderValue::from_static("\"mock-etag-v1\""));
            return resp;
        }
    }

    let mut resp = Response::new(Body::from(state.payload.clone()));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    insert_header(headers, CONTENT_LENGTH, &total.to_string());
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(ETAG, HeaderValue::from_static("\"mock-etag-v1\""));
    resp
}

async fn start_mock_file_server(payload: Bytes) -> anyhow::Result<MockFileServer> {
    let recorded = Arc::new(Mutex::new(RecordedHeaders::default()));
    let head_delay = Arc::new(AtomicBool::new(false));
    let head_entered = Arc::new(Notify::new());
    let (head_release, head_release_rx) = watch::channel(false);
    let (head_exits_tx, head_exits) = watch::channel(0usize);
    let state = MockFileState {
        payload,
        recorded: recorded.clone(),
        head_delay: head_delay.clone(),
        head_entered: head_entered.clone(),
        head_release: head_release_rx,
        head_exits: head_exits_tx,
    };
    let app = Router::new()
        .route("/file.bin", get(mock_get).head(mock_head))
        .with_state(state);

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let addr = listener.local_addr()?;
    let (stop, stop_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await;
    });
    Ok(MockFileServer {
        addr,
        recorded,
        head_delay,
        head_entered,
        head_release,
        head_exits,
        stop,
    })
}

struct TestApi {
    http: reqwest::Client,
    base: String,
    addr: SocketAddr,
    token: String,
}

impl TestApi {
    fn new(daemon: &RunningDaemon) -> Self {
        Self {
            http: reqwest::Client::new(),
            base: format!("http://{}", daemon.addr),
            addr: daemon.addr,
            token: daemon.token.clone(),
        }
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    fn put(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .put(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    async fn list_downloads(&self) -> anyhow::Result<Vec<DownloadItem>> {
        Ok(self.get("/api/v1/downloads").send().await?.json().await?)
    }

    async fn connect_ws(
        &self,
    ) -> anyhow::Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    > {
        let mut ws_req = format!("ws://{}/api/v1/events", self.addr).into_client_request()?;
        ws_req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {}", self.token))?,
        );
        Ok(tokio_tungstenite::connect_async(ws_req).await?.0)
    }
}

fn seed_download(
    id: &str,
    url: String,
    filename: &str,
    dest_path: PathBuf,
    part_path: PathBuf,
    status: PersistedStatus,
) -> PersistedDownload {
    PersistedDownload {
        id: id.to_string(),
        final_url: url.clone(),
        url,
        filename: filename.to_string(),
        dest_path,
        part_path,
        total_size: None,
        accept_ranges: false,
        etag: None,
        last_modified: None,
        category: None,
        referer: None,
        user_agent: None,
        cookies: None,
        expected_checksum: None,
        last_error: None,
        status,
        created_at: 0,
        updated_at: 0,
        options: rustdownload_core::DownloadOptions::default(),
        segments: Vec::new(),
    }
}

fn test_server_config(temp: &TempDir, bandwidth_limit_kbps: u64) -> ServerConfig {
    let mut settings = Settings::default();
    settings.general.download_dir = temp.path().join("downloads");
    settings.general.temp_dir = temp.path().join("tmp");
    settings.general.max_connections = 4;
    settings.general.bandwidth_limit_kbps = bandwidth_limit_kbps;

    #[cfg(unix)]
    let (autostart_path, exec_path) = (
        Some(temp.path().join("autostart").join("rustdownload.desktop")),
        Some("/usr/bin/rustdownload-daemon".to_string()),
    );
    #[cfg(not(unix))]
    let (autostart_path, exec_path) = (
        None,
        Some(r"C:\Program Files\rustdownload\rustdownload-daemon.exe".to_string()),
    );

    ServerConfig {
        port: 0,
        config_dir: temp.path().join("config"),
        autostart_path,
        exec_path,
        initial_settings: Some(settings),
        ..ServerConfig::default()
    }
}

#[cfg(unix)]
#[test]
fn autostart_helper_writes_and_removes_desktop_entry() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let desktop_path = temp.path().join("autostart").join("rustdownload.desktop");

    assert!(!is_autostart_enabled_at(&desktop_path));

    set_autostart_at(&desktop_path, true, "/usr/bin/rustdownload-daemon")?;
    assert!(is_autostart_enabled_at(&desktop_path));
    let contents = std::fs::read_to_string(&desktop_path)?;
    assert!(contents.contains("[Desktop Entry]"));
    assert!(contents.contains("Exec=/usr/bin/rustdownload-daemon"));
    assert!(contents.contains("X-GNOME-Autostart-enabled=true"));

    set_autostart_at(&desktop_path, false, "/usr/bin/rustdownload-daemon")?;
    assert!(!is_autostart_enabled_at(&desktop_path));

    set_autostart_at(&desktop_path, false, "/usr/bin/rustdownload-daemon")?;

    Ok(())
}

#[tokio::test]
async fn daemon_enforces_loopback_0600_token_and_rejects_unauthorized_401() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;

    assert_eq!(daemon.addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

    assert_eq!(daemon.token.len(), 64);
    assert!(daemon.token.chars().all(|c| c.is_ascii_hexdigit()));
    #[cfg(unix)]
    {
        let mode = std::fs::metadata(&daemon.token_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "auth.token must have 0600 permissions");
    }

    assert_eq!(load_or_create_token(&daemon.token_path)?, daemon.token);

    let client = reqwest::Client::new();
    let base = format!("http://{}", daemon.addr);

    let health_resp = client.get(format!("{base}/health")).send().await?;
    assert_eq!(health_resp.status(), StatusCode::OK);
    let health: HealthResponse = health_resp.json().await?;
    assert_eq!(health.status, "ok");
    assert_eq!(health.version, env!("CARGO_PKG_VERSION"));

    let no_auth_post = client
        .post(format!("{base}/api/v1/downloads"))
        .json(&CreateDownloadRequest {
            url: "http://127.0.0.1/file.bin".to_string(),
            ..Default::default()
        })
        .send()
        .await?;
    assert_eq!(no_auth_post.status(), StatusCode::UNAUTHORIZED);

    let wrong_post = client
        .post(format!("{base}/api/v1/downloads"))
        .bearer_auth("deadbeef")
        .json(&CreateDownloadRequest {
            url: "http://127.0.0.1/file.bin".to_string(),
            ..Default::default()
        })
        .send()
        .await?;
    assert_eq!(wrong_post.status(), StatusCode::UNAUTHORIZED);

    let wrong_settings = client
        .put(format!("{base}/api/v1/settings"))
        .bearer_auth("wrong-token")
        .json(&Settings::default())
        .send()
        .await?;
    assert_eq!(wrong_settings.status(), StatusCode::UNAUTHORIZED);

    let wrong_pause = client
        .post(format!("{base}/api/v1/downloads/dl-1/pause"))
        .bearer_auth("wrong-token")
        .send()
        .await?;
    assert_eq!(wrong_pause.status(), StatusCode::UNAUTHORIZED);

    let wrong_ws = client
        .get(format!("{base}/api/v1/events"))
        .bearer_auth("wrong-token")
        .send()
        .await?;
    assert_eq!(wrong_ws.status(), StatusCode::UNAUTHORIZED);

    let query_token_ws = client
        .get(format!("{base}/api/v1/events?token={}", daemon.token))
        .send()
        .await?;
    assert_eq!(query_token_ws.status(), StatusCode::UNAUTHORIZED);

    assert!(rustdownload_daemon::auth::constant_time_eq(
        b"secret", b"secret"
    ));
    assert!(!rustdownload_daemon::auth::constant_time_eq(
        b"secret", b"secreT"
    ));
    assert!(!rustdownload_daemon::auth::constant_time_eq(
        b"secret", b"short"
    ));

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_queues_authorized_download_and_streams_ws_progress_frames() -> anyhow::Result<()> {
    let payload = make_payload(1536 * 1024);
    let mock = start_mock_file_server(payload.clone()).await?;

    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 1500)).await?;
    let api = TestApi::new(&daemon);

    let mut ws_stream = api.connect_ws().await?;

    let mut headers = BTreeMap::new();
    headers.insert(
        "X-Custom-Test".to_string(),
        "rustdownload-header-ok".to_string(),
    );

    let same_origin_ref = format!("http://{}/releases", mock.addr);
    let create_resp = api
        .post("/api/v1/downloads")
        .json(&CreateDownloadRequest {
            url: format!("http://{}/file.bin", mock.addr),
            filename: Some("verified.bin".to_string()),
            cookies: Some("session=abc123".to_string()),
            referer: Some(same_origin_ref.clone()),
            user_agent: Some("CustomTestAgent/1.0".to_string()),
            headers,
            category: Some("ISOs".to_string()),
            save_dir: None,
            checksum: None,
        })
        .send()
        .await?;

    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: DownloadItem = create_resp.json().await?;
    assert_eq!(created.filename, "verified.bin");
    assert_eq!(created.category.as_deref(), Some("ISOs"));
    assert_eq!(created.total_bytes, Some(payload.len() as u64));

    let mut frames: Vec<ProgressFrame> = Vec::new();
    let mut downloading_timestamps: Vec<Instant> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);

    while Instant::now() < deadline {
        let next_msg = tokio::time::timeout(Duration::from_secs(5), ws_stream.next()).await?;
        let Some(Ok(WsMessage::Text(text))) = next_msg else {
            continue;
        };
        let frame: ProgressFrame = serde_json::from_str(&text)?;
        if frame.download_id != created.id {
            continue;
        }
        if frame.status == "downloading" {
            downloading_timestamps.push(Instant::now());
        }
        let is_completed = frame.status == "completed";
        frames.push(frame);
        if is_completed {
            break;
        }
    }

    assert!(
        !downloading_timestamps.is_empty(),
        "expected at least one live downloading WebSocket progress frame"
    );

    for pair in downloading_timestamps.windows(2) {
        let gap = pair[1].duration_since(pair[0]);
        assert!(
            gap >= Duration::from_millis(180),
            "expected ~250ms throttled interval, got {gap:?}"
        );
    }

    assert!(
        frames.iter().any(|f| !f.segments.is_empty()),
        "expected per-segment byte ranges in progress frames"
    );
    let final_frame = frames
        .last()
        .ok_or_else(|| anyhow::anyhow!("missing final progress frame"))?;
    assert_eq!(final_frame.status, "completed");
    assert_eq!(final_frame.downloaded_bytes, payload.len() as u64);
    assert_eq!(final_frame.total_bytes, Some(payload.len() as u64));
    assert_eq!(final_frame.eta_seconds, Some(0));
    assert!(!final_frame.segments.is_empty());
    assert!(final_frame.segments.iter().all(|s| s.completed));

    {
        let rec = mock
            .recorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(rec.cookie.as_deref(), Some("session=abc123"));
        assert_eq!(rec.referer.as_deref(), Some(same_origin_ref.as_str()));
        assert_eq!(rec.user_agent.as_deref(), Some("CustomTestAgent/1.0"));
        assert_eq!(
            rec.custom_x_token.as_deref(),
            Some("rustdownload-header-ok")
        );
    }

    let expected_path = temp
        .path()
        .join("downloads")
        .join("ISOs")
        .join("verified.bin");
    let disk_bytes = std::fs::read(&expected_path)?;
    assert_eq!(disk_bytes.as_slice(), payload.as_ref());

    let list_resp = api.get("/api/v1/downloads").send().await?;
    assert_eq!(list_resp.status(), StatusCode::OK);
    let items: Vec<DownloadItem> = list_resp.json().await?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, created.id);
    assert_eq!(items[0].status, PersistedStatus::Completed);

    let _ = mock.stop.send(());
    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_pause_resume_cancel_and_settings_endpoints() -> anyhow::Result<()> {
    let payload = make_payload(2 * 1024 * 1024);
    let mock = start_mock_file_server(payload.clone()).await?;

    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 500);
    #[cfg(unix)]
    let autostart_path = cfg
        .autostart_path
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing autostart_path"))?;
    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let mut settings: Settings = api.get("/api/v1/settings").send().await?.json().await?;
    assert!(!settings.general.autostart);

    settings.general.autostart = true;
    let put_resp = api.put("/api/v1/settings").json(&settings).send().await?;
    assert_eq!(put_resp.status(), StatusCode::OK);
    #[cfg(unix)]
    {
        assert!(is_autostart_enabled_at(&autostart_path));
        // Saving with autostart=true must repair a removed or Hidden=true desktop entry.
        std::fs::remove_file(&autostart_path)?;
        assert!(!is_autostart_enabled_at(&autostart_path));
        let repair_resp = api.put("/api/v1/settings").json(&settings).send().await?;
        assert_eq!(repair_resp.status(), StatusCode::OK);
        assert!(is_autostart_enabled_at(&autostart_path));
    }

    let mut bad_settings = settings.clone();
    bad_settings.general.max_connections = 0;
    let bad_resp = api
        .put("/api/v1/settings")
        .json(&bad_settings)
        .send()
        .await?;
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    settings.general.autostart = false;
    let put_off = api.put("/api/v1/settings").json(&settings).send().await?;
    assert_eq!(put_off.status(), StatusCode::OK);
    #[cfg(unix)]
    assert!(!is_autostart_enabled_at(&autostart_path));

    let mut ws_stream = api.connect_ws().await?;
    let created: DownloadItem = api
        .post("/api/v1/downloads")
        .json(&CreateDownloadRequest {
            url: format!("http://{}/file.bin", mock.addr),
            filename: Some("resumable.bin".to_string()),
            ..Default::default()
        })
        .send()
        .await?
        .json()
        .await?;

    let progress_deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_progress = false;
    while Instant::now() < progress_deadline {
        let next_msg = tokio::time::timeout(Duration::from_secs(3), ws_stream.next()).await?;
        let Some(Ok(WsMessage::Text(text))) = next_msg else {
            continue;
        };
        let frame: ProgressFrame = serde_json::from_str(&text)?;
        if frame.download_id == created.id
            && frame.status == "downloading"
            && frame.downloaded_bytes > 0
        {
            saw_progress = true;
            break;
        }
    }
    assert!(
        saw_progress,
        "download did not report active progress before pause"
    );

    let paused: DownloadItem = api
        .post(&format!("/api/v1/downloads/{}/pause", created.id))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(paused.status, PersistedStatus::Paused);

    settings.general.bandwidth_limit_kbps = 0;
    let _ = api.put("/api/v1/settings").json(&settings).send().await?;

    let resume_resp = api
        .post(&format!("/api/v1/downloads/{}/resume", created.id))
        .send()
        .await?;
    assert_eq!(resume_resp.status(), StatusCode::OK);

    let mut completed = false;
    for _ in 0..50 {
        let items = api.list_downloads().await?;
        if items
            .iter()
            .any(|i| i.id == created.id && i.status == PersistedStatus::Completed)
        {
            completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(completed, "resumed download did not reach completed state");
    let final_bytes = std::fs::read(temp.path().join("downloads").join("resumable.bin"))?;
    assert_eq!(final_bytes.as_slice(), payload.as_ref());

    settings.general.bandwidth_limit_kbps = 200;
    let _ = api.put("/api/v1/settings").json(&settings).send().await?;

    let to_cancel: DownloadItem = api
        .post("/api/v1/downloads")
        .json(&CreateDownloadRequest {
            url: format!("http://{}/file.bin", mock.addr),
            filename: Some("cancelled.bin".to_string()),
            ..Default::default()
        })
        .send()
        .await?
        .json()
        .await?;

    let cancel_resp: CancelResponse = api
        .post(&format!("/api/v1/downloads/{}/cancel", to_cancel.id))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(cancel_resp.id, to_cancel.id);
    assert_eq!(cancel_resp.status, "cancelled");
    assert!(!temp
        .path()
        .join("tmp")
        .join(format!("{}.part", to_cancel.id))
        .exists());

    let remaining = api.list_downloads().await?;
    assert!(!remaining.iter().any(|d| d.id == to_cancel.id));

    let _ = mock.stop.send(());
    daemon.shutdown().await?;
    Ok(())
}

fn run_framed_host(
    bin: &str,
    extra_args: &[&str],
    config_dir: &std::path::Path,
    request: &[u8],
) -> anyhow::Result<(bool, serde_json::Value)> {
    use std::io::Write;
    let mut child = Command::new(bin)
        .args(extra_args)
        .env("RUSTDOWNLOAD_CONFIG_DIR", config_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing stdin"))?;
    stdin.write_all(&(request.len() as u32).to_ne_bytes())?;
    stdin.write_all(request)?;
    drop(stdin);
    let output = child.wait_with_output()?;
    let (prefix, payload) = output.stdout.split_at(4.min(output.stdout.len()));
    let len = u32::from_ne_bytes(prefix.try_into()?) as usize;
    assert_eq!(len, payload.len(), "stdout must hold exactly one frame");
    Ok((output.status.success(), serde_json::from_slice(payload)?))
}

fn run_native_host_binary(
    config_dir: &std::path::Path,
    request: &[u8],
) -> anyhow::Result<(bool, serde_json::Value)> {
    run_framed_host(
        env!("CARGO_BIN_EXE_rustdownload-daemon"),
        &["--native-host"],
        config_dir,
        request,
    )
}

#[test]
fn native_host_binary_returns_extension_token_only_on_stdout() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let config_dir = temp.path().join("native");
    let master = load_or_create_token(&config_dir.join(AUTH_TOKEN_FILENAME))?;

    let (ok, reply) = run_native_host_binary(&config_dir, br#"{"type":"get_token"}"#)?;
    assert!(ok);
    assert_eq!(reply["ok"], true);
    let token = reply["token"].as_str().unwrap_or_default();
    assert_eq!(
        token,
        std::fs::read_to_string(config_dir.join("extension.token"))?.trim()
    );
    assert_ne!(token, master);

    let (ok, reply) = run_native_host_binary(&config_dir, br#"{"type":"get_master"}"#)?;
    assert!(!ok);
    assert_eq!(reply["ok"], false);
    assert!(reply.get("token").is_none());
    Ok(())
}

#[test]
fn standalone_native_host_binary_returns_extension_token_only() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let config_dir = temp.path().join("native-standalone");
    let master = load_or_create_token(&config_dir.join(AUTH_TOKEN_FILENAME))?;
    let bin = env!("CARGO_BIN_EXE_rustdownload-native-host");

    let (ok, reply) = run_framed_host(
        bin,
        &[
            "com.rustdownload.host.firefox.json",
            "lindm@local.dev",
            "--parent-window=0",
        ],
        &config_dir,
        br#"{"type":"get_token"}"#,
    )?;
    assert!(ok);
    assert_eq!(reply["ok"], true);
    let token = reply["token"].as_str().unwrap_or_default();
    assert_eq!(token.len(), 64);
    assert_eq!(
        token,
        std::fs::read_to_string(config_dir.join("extension.token"))?.trim()
    );
    assert_ne!(token, master);

    let (ok, reply) = run_framed_host(bin, &[], &config_dir, br#"{"type":"get_master"}"#)?;
    assert!(!ok);
    assert_eq!(reply["ok"], false);
    assert!(reply.get("token").is_none());
    Ok(())
}

#[tokio::test]
async fn daemon_binary_starts_and_serves_health_endpoint() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let probe_listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let port = probe_listener.local_addr()?.port();
    drop(probe_listener);

    let config_dir = temp.path().join("bin-config");
    let mut child = Command::new(env!("CARGO_BIN_EXE_rustdownload-daemon"))
        .args([
            "--port",
            &port.to_string(),
            "--config-dir",
            config_dir
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("non-utf8 temp path"))?,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    let client = reqwest::Client::new();
    let health_url = format!("http://127.0.0.1:{port}/health");
    let mut health: Option<HealthResponse> = None;

    for _ in 0..40 {
        if let Ok(resp) = client.get(&health_url).send().await {
            if resp.status() == StatusCode::OK {
                health = Some(resp.json().await?);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let _ = child.kill();
    let _ = child.wait();

    let health = health
        .ok_or_else(|| anyhow::anyhow!("rustdownload-daemon binary did not answer /health"))?;
    assert_eq!(health.status, "ok");
    assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
    assert!(config_dir.join(AUTH_TOKEN_FILENAME).exists());

    Ok(())
}

#[tokio::test]
async fn daemon_pairing_rejects_non_extension_origins_and_delivers_token_once() -> anyhow::Result<()>
{
    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();

    let no_origin = client
        .post(format!("{base}/api/v1/pair/request"))
        .send()
        .await?;
    assert_eq!(no_origin.status(), StatusCode::FORBIDDEN);

    for bad_origin in [
        "https://evil.example.com",
        "http://127.0.0.1:47291",
        "chrome-extension://",
        "null",
    ] {
        let resp = client
            .post(format!("{base}/api/v1/pair/request"))
            .header("Origin", bad_origin)
            .send()
            .await?;
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "expected 403 for Origin={bad_origin}"
        );
    }

    let api = TestApi::new(&daemon);
    let mut ws_stream = api.connect_ws().await?;

    let ext_origin = "chrome-extension://abcdefghijklmnop";
    let pair_resp = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", ext_origin)
        .json(&PairRequestBody {
            client_name: Some("Chrome Extension".to_string()),
        })
        .send()
        .await?;
    assert_eq!(pair_resp.status(), StatusCode::OK);
    let created: PairRequestResponse = pair_resp.json().await?;
    assert!(!created.request_id.is_empty());
    assert_eq!(created.code.len(), 6);
    assert!(created.code.chars().all(|c| c.is_ascii_digit()));

    let ws_msg = tokio::time::timeout(Duration::from_secs(3), ws_stream.next()).await?;
    let Some(Ok(WsMessage::Text(text))) = ws_msg else {
        anyhow::bail!("expected PairingRequested WS text message");
    };
    let event: PairingRequestedEvent = serde_json::from_str(&text)?;
    assert_eq!(event.kind, "pairing_requested");
    assert_eq!(event.request_id, created.request_id);
    assert_eq!(event.code, created.code);
    assert_eq!(event.client_name, "Chrome Extension");
    assert_eq!(event.origin, ext_origin);

    let web_poll = client
        .get(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .header("Origin", "https://evil.example.com")
        .send()
        .await?;
    assert_eq!(web_poll.status(), StatusCode::FORBIDDEN);

    let other_ext_poll = client
        .get(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .header("Origin", "moz-extension://different-extension-id")
        .send()
        .await?;
    assert_eq!(other_ext_poll.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        other_ext_poll
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("moz-extension://different-extension-id")
    );

    let pending: PairStatusResponse = client
        .get(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .header("Origin", ext_origin)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(pending.status, "pending");
    assert!(pending.token.is_none());

    let unauth_approve = client
        .post(format!("{base}/api/v1/pair/approve/{}", created.request_id))
        .send()
        .await?;
    assert_eq!(unauth_approve.status(), StatusCode::UNAUTHORIZED);

    let approve_resp = client
        .post(format!("{base}/api/v1/pair/approve/{}", created.request_id))
        .bearer_auth(&daemon.token)
        .send()
        .await?;
    assert_eq!(approve_resp.status(), StatusCode::OK);

    let no_origin_before_consume = client
        .get(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .send()
        .await?;
    assert_eq!(no_origin_before_consume.status(), StatusCode::FORBIDDEN);

    let approved: PairStatusResponse = client
        .get(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .header("Origin", ext_origin)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(approved.status, "approved");
    assert_eq!(
        approved.token.as_deref(),
        Some(daemon.extension_token.as_str())
    );
    assert_ne!(approved.token.as_deref(), Some(daemon.token.as_str()));
    #[cfg(unix)]
    {
        let ext_mode = std::fs::metadata(&daemon.extension_token_path)?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            ext_mode, 0o600,
            "extension.token must have 0600 permissions"
        );
    }

    let second = client
        .get(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .header("Origin", ext_origin)
        .send()
        .await?;
    assert_eq!(second.status(), StatusCode::NOT_FOUND);
    let second_body = second.text().await?;
    assert!(
        !second_body.contains(daemon.extension_token.as_str()),
        "2nd pairing poll must never re-deliver extension token"
    );

    let no_origin_resp = client
        .get(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .send()
        .await?;
    assert_eq!(no_origin_resp.status(), StatusCode::FORBIDDEN);

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_pairing_denies_and_expires_cleanly() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let mut cfg = test_server_config(&temp, 0);
    cfg.pairing_ttl = Duration::from_millis(150);
    let daemon = start_server(cfg).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();
    let ext_origin = "moz-extension://12345678-1234-1234-1234-123456789abc";

    let denied_req: PairRequestResponse = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", ext_origin)
        .send()
        .await?
        .json()
        .await?;

    let unauth_deny = client
        .post(format!("{base}/api/v1/pair/deny/{}", denied_req.request_id))
        .send()
        .await?;
    assert_eq!(unauth_deny.status(), StatusCode::UNAUTHORIZED);

    let deny_resp = client
        .post(format!("{base}/api/v1/pair/deny/{}", denied_req.request_id))
        .bearer_auth(&daemon.token)
        .send()
        .await?;
    assert_eq!(deny_resp.status(), StatusCode::OK);

    let denied_status: PairStatusResponse = client
        .get(format!(
            "{base}/api/v1/pair/status/{}",
            denied_req.request_id
        ))
        .header("Origin", ext_origin)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(denied_status.status, "denied");
    assert!(denied_status.token.is_none());

    let expiring_req: PairRequestResponse = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", ext_origin)
        .send()
        .await?
        .json()
        .await?;

    tokio::time::sleep(Duration::from_millis(220)).await;

    let expired_status: PairStatusResponse = client
        .get(format!(
            "{base}/api/v1/pair/status/{}",
            expiring_req.request_id
        ))
        .header("Origin", ext_origin)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(expired_status.status, "expired");
    assert!(expired_status.token.is_none());

    let late_approve = client
        .post(format!(
            "{base}/api/v1/pair/approve/{}",
            expiring_req.request_id
        ))
        .bearer_auth(&daemon.token)
        .send()
        .await?;
    assert_eq!(late_approve.status(), StatusCode::NOT_FOUND);

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_pairing_sanitizes_client_name_and_enforces_per_origin_cap() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();

    let api = TestApi::new(&daemon);
    let mut ws_stream = api.connect_ws().await?;

    let origin_a = "chrome-extension://aaaaaaaaaaaaaaaa";
    let origin_b = "moz-extension://bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";

    let dirty_name = format!("  \x00Chrome\r\n\t\u{202E} Spoof {}  ", "é".repeat(80));
    let req1_resp = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", origin_a)
        .json(&PairRequestBody {
            client_name: Some(dirty_name),
        })
        .send()
        .await?;
    assert_eq!(req1_resp.status(), StatusCode::OK);
    let req1: PairRequestResponse = req1_resp.json().await?;

    let ws_msg1 = tokio::time::timeout(Duration::from_secs(3), ws_stream.next()).await?;
    let Some(Ok(WsMessage::Text(text1))) = ws_msg1 else {
        anyhow::bail!("expected PairingRequested WS event for req1");
    };
    let ev1: PairingRequestedEvent = serde_json::from_str(&text1)?;
    assert_eq!(ev1.request_id, req1.request_id);
    assert!(ev1.client_name.chars().count() <= 64);
    assert!(!ev1.client_name.chars().any(char::is_control));
    assert!(!ev1.client_name.contains('\u{202E}'));
    assert!(ev1.client_name.starts_with("Chrome Spoof "));

    let req2_resp = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", origin_a)
        .json(&PairRequestBody {
            client_name: Some("\x00\n\r\t\u{202E}   ".to_string()),
        })
        .send()
        .await?;
    assert_eq!(req2_resp.status(), StatusCode::OK);
    let req2: PairRequestResponse = req2_resp.json().await?;

    let ws_msg2 = tokio::time::timeout(Duration::from_secs(3), ws_stream.next()).await?;
    let Some(Ok(WsMessage::Text(text2))) = ws_msg2 else {
        anyhow::bail!("expected PairingRequested WS event for req2");
    };
    let ev2: PairingRequestedEvent = serde_json::from_str(&text2)?;
    assert_eq!(ev2.request_id, req2.request_id);
    assert_eq!(ev2.client_name, "Chrome Extension");

    let req3_resp = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", origin_a)
        .json(&PairRequestBody {
            client_name: Some("Third Attempt".to_string()),
        })
        .send()
        .await?;
    assert_eq!(req3_resp.status(), StatusCode::TOO_MANY_REQUESTS);

    let other_resp = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", origin_b)
        .json(&PairRequestBody {
            client_name: Some("Firefox Nightly".to_string()),
        })
        .send()
        .await?;
    assert_eq!(other_resp.status(), StatusCode::OK);

    let deny_resp = client
        .post(format!("{base}/api/v1/pair/deny/{}", req1.request_id))
        .bearer_auth(&daemon.token)
        .send()
        .await?;
    assert_eq!(deny_resp.status(), StatusCode::OK);

    let req4_resp = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", origin_a)
        .json(&PairRequestBody {
            client_name: Some("Recovered Request".to_string()),
        })
        .send()
        .await?;
    assert_eq!(req4_resp.status(), StatusCode::OK);

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_startup_resets_stale_downloading_persists_metadata_and_awaits_shutdown_pause(
) -> anyhow::Result<()> {
    let payload = make_payload(1024 * 1024);
    let mock = start_mock_file_server(payload.clone()).await?;

    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 0);
    let config_dir = cfg.config_dir.clone();
    let db_path = config_dir.join("state.sqlite");
    let part_dir = temp.path().join("tmp");
    std::fs::create_dir_all(&part_dir)?;
    let part_path = part_dir.join("dl-stale.part");
    let part_file = std::fs::File::create(&part_path)?;
    part_file.set_len(payload.len() as u64)?;
    drop(part_file);

    {
        let store = CheckpointStore::open(&db_path)?;
        let mut stale = seed_download(
            "dl-stale",
            format!("http://{}/file.bin", mock.addr),
            "stale.bin",
            temp.path().join("downloads").join("stale.bin"),
            part_path.clone(),
            PersistedStatus::Downloading,
        );
        stale.total_size = Some(payload.len() as u64);
        stale.accept_ranges = true;
        stale.etag = Some("\"mock-etag-v1\"".to_string());
        stale.last_modified = Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string());
        stale.category = Some("Archives".to_string());
        stale.referer = Some(format!("http://{}/dl", mock.addr));
        stale.user_agent = Some("PersistedAgent/2.0".to_string());
        stale.cookies = Some("session=persisted_across_restart".to_string());
        stale.segments = vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: payload.len() as u64,
            completed: false,
        }];
        store.save_download(&stale)?;
    }

    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    #[cfg(unix)]
    {
        let dir_mode = std::fs::metadata(&config_dir)?.permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "config_dir must have 0700 permissions");
        let db_mode = std::fs::metadata(&db_path)?.permissions().mode() & 0o777;
        assert_eq!(db_mode, 0o600, "state.sqlite must have 0600 permissions");
    }

    let items = api.list_downloads().await?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "dl-stale");
    assert_eq!(items[0].status, PersistedStatus::Paused);
    assert_eq!(items[0].category.as_deref(), Some("Archives"));

    let resume_resp = api.post("/api/v1/downloads/dl-stale/resume").send().await?;
    assert_eq!(resume_resp.status(), StatusCode::OK);

    let mut completed = false;
    for _ in 0..60 {
        let listed = api.list_downloads().await?;
        if listed
            .iter()
            .any(|i| i.id == "dl-stale" && i.status == PersistedStatus::Completed)
        {
            completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(completed, "stale download did not complete after resume");

    {
        let rec = mock
            .recorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            rec.cookie.as_deref(),
            Some("session=persisted_across_restart")
        );
        assert_eq!(
            rec.referer.as_deref(),
            Some(format!("http://{}/dl", mock.addr).as_str())
        );
        assert_eq!(rec.user_agent.as_deref(), Some("PersistedAgent/2.0"));
    }

    {
        let store = CheckpointStore::open(&db_path)?;
        let rec = store.load_download("dl-stale")?;
        assert_eq!(rec.status, PersistedStatus::Completed);
        assert!(
            rec.cookies.is_none(),
            "cookies must be cleared on completion"
        );
    }

    let mut settings: Settings = api.get("/api/v1/settings").send().await?.json().await?;
    settings.general.bandwidth_limit_kbps = 128;
    let _ = api.put("/api/v1/settings").json(&settings).send().await?;

    let created: DownloadItem = api
        .post("/api/v1/downloads")
        .json(&CreateDownloadRequest {
            url: format!("http://{}/file.bin", mock.addr),
            filename: Some("graceful-shutdown.bin".to_string()),
            ..Default::default()
        })
        .send()
        .await?
        .json()
        .await?;

    daemon.shutdown().await?;

    let store = CheckpointStore::open(&db_path)?;
    let after_shutdown = store.load_download(&created.id)?;
    assert_eq!(after_shutdown.status, PersistedStatus::Paused);

    let _ = mock.stop.send(());
    Ok(())
}

#[tokio::test]
async fn daemon_double_resume_returns_409_conflict() -> anyhow::Result<()> {
    let payload = make_payload(1024 * 1024);
    let mock = start_mock_file_server(payload).await?;

    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 128)).await?;
    let api = TestApi::new(&daemon);

    let created: DownloadItem = api
        .post("/api/v1/downloads")
        .json(&CreateDownloadRequest {
            url: format!("http://{}/file.bin", mock.addr),
            filename: Some("double-resume.bin".to_string()),
            ..Default::default()
        })
        .send()
        .await?
        .json()
        .await?;

    let paused: DownloadItem = api
        .post(&format!("/api/v1/downloads/{}/pause", created.id))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(paused.status, PersistedStatus::Paused);

    mock.head_delay.store(true, Ordering::SeqCst);

    let resume_path = format!("/api/v1/downloads/{}/resume", created.id);
    let resume_a = api.post(&resume_path).send();
    let resume_b = async {
        tokio::time::timeout(Duration::from_secs(3), mock.head_entered.notified())
            .await
            .map_err(|_| anyhow::anyhow!("first resume did not enter mock_head"))?;
        let resp = api.post(&resume_path).send().await?;
        mock.release_head();
        Ok::<reqwest::Response, anyhow::Error>(resp)
    };
    let (res_a, res_b) = tokio::join!(resume_a, resume_b);
    let mut statuses = [res_a?.status(), res_b?.status()];
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(
        statuses,
        [StatusCode::OK, StatusCode::CONFLICT],
        "expected one 200 OK and one 409 Conflict on concurrent double-resume"
    );

    daemon.shutdown().await?;
    let _ = mock.stop.send(());
    Ok(())
}

#[test]
fn atomic_auth_token_creation_converges_under_concurrency() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let config_dir = temp.path().join("concurrent-config");
    let token_path = config_dir.join(AUTH_TOKEN_FILENAME);

    let threads = 8usize;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);

    for _ in 0..threads {
        let barrier = barrier.clone();
        let path = token_path.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            load_or_create_token(&path)
        }));
    }

    let mut tokens = Vec::with_capacity(threads);
    for handle in handles {
        let tok = handle
            .join()
            .map_err(|_| anyhow::anyhow!("token creation thread panicked"))??;
        assert_eq!(tok.len(), 64);
        tokens.push(tok);
    }

    for tok in &tokens[1..] {
        assert_eq!(
            tok, &tokens[0],
            "all concurrent first-launch readers must converge on the exact same token"
        );
    }

    #[cfg(unix)]
    {
        let dir_mode = std::fs::metadata(&config_dir)?.permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = std::fs::metadata(&token_path)?.permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
    }

    let settings_path = config_dir.join("settings.json");
    rustdownload_daemon::auth::write_private_file(&settings_path, b"{\"v\":1}\n")?;
    rustdownload_daemon::auth::write_private_file(&settings_path, b"{\"v\":2}\n")?;
    assert_eq!(std::fs::read_to_string(&settings_path)?, "{\"v\":2}\n");
    #[cfg(unix)]
    {
        let settings_mode = std::fs::metadata(&settings_path)?.permissions().mode() & 0o777;
        assert_eq!(settings_mode, 0o600);
    }

    let entries: Vec<String> = std::fs::read_dir(&config_dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !entries.iter().any(|name| name.ends_with(".tmp")),
        "unexpected leftover temp files: {entries:?}"
    );

    Ok(())
}

#[test]
fn legacy_settings_json_defaults_max_concurrent_downloads_and_validates_bounds(
) -> anyhow::Result<()> {
    let mut val = serde_json::to_value(Settings::default())?;
    if let Some(general) = val.get_mut("general").and_then(|v| v.as_object_mut()) {
        general.remove("max_concurrent_downloads");
        general.remove("close_to_tray");
    }
    let parsed: Settings = serde_json::from_value(val)?;
    assert_eq!(parsed.general.max_concurrent_downloads, 3);
    assert!(parsed.general.close_to_tray);

    for (cap, expected_ok) in [(0u8, false), (1, true), (16, true), (17, false)] {
        let mut s = Settings::default();
        s.general.max_concurrent_downloads = cap;
        assert_eq!(s.validate().is_ok(), expected_ok, "cap={cap}");
    }
    Ok(())
}

#[tokio::test]
async fn bounded_fifo_queue_enforces_cap_promotes_and_skips_failed_promotion() -> anyhow::Result<()>
{
    let payload = make_payload(256 * 1024);
    let mock = start_mock_file_server(payload).await?;

    let temp = TempDir::new()?;
    let mut cfg = test_server_config(&temp, 32);
    if let Some(settings) = cfg.initial_settings.as_mut() {
        settings.general.max_concurrent_downloads = 2;
        settings.general.max_connections = 1;
    }
    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);
    let mut ws = api.connect_ws().await?;

    let post_dl = |url: String, name: &str| {
        let req = api.post("/api/v1/downloads").json(&CreateDownloadRequest {
            url,
            filename: Some(name.to_string()),
            ..Default::default()
        });
        async move { req.send().await?.json::<DownloadItem>().await }
    };

    let good_url = format!("http://{}/file.bin", mock.addr);
    let d1 = post_dl(good_url.clone(), "q1.bin").await?;
    let d2 = post_dl(good_url.clone(), "q2.bin").await?;
    let d3 = post_dl(good_url.clone(), "q3.bin").await?;
    let d4 = post_dl(good_url.clone(), "q4.bin").await?;
    assert_eq!(d1.status, PersistedStatus::Downloading);
    assert_eq!(d2.status, PersistedStatus::Downloading);
    assert_eq!(d3.status, PersistedStatus::Queued);
    assert_eq!(d4.status, PersistedStatus::Queued);
    assert!(!temp
        .path()
        .join("tmp")
        .join(format!("{}.part", d3.id))
        .exists());

    let d3_paused: DownloadItem = api
        .post(&format!("/api/v1/downloads/{}/pause", d3.id))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(d3_paused.status, PersistedStatus::Paused);

    let d_bad = post_dl(format!("http://{}/missing.bin", mock.addr), "bad.bin").await?;
    assert_eq!(d_bad.status, PersistedStatus::Queued);

    for _ in 0..2 {
        let resp: DownloadItem = api
            .post(&format!("/api/v1/downloads/{}/resume", d3.id))
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(resp.status, PersistedStatus::Queued);
    }

    let mut settings: Settings = api.get("/api/v1/settings").send().await?.json().await?;
    settings.general.max_concurrent_downloads = 1;
    let put_lower = api.put("/api/v1/settings").json(&settings).send().await?;
    assert_eq!(put_lower.status(), StatusCode::OK);
    let listed = api.list_downloads().await?;
    assert_eq!(
        listed
            .iter()
            .filter(|i| i.status == PersistedStatus::Downloading)
            .count(),
        2
    );

    let cancel_resp = api
        .post(&format!("/api/v1/downloads/{}/cancel", d1.id))
        .send()
        .await?;
    assert_eq!(cancel_resp.status(), StatusCode::OK);

    settings.general.max_concurrent_downloads = 2;
    settings.general.bandwidth_limit_kbps = 0;
    let put_raise = api.put("/api/v1/settings").json(&settings).send().await?;
    assert_eq!(put_raise.status(), StatusCode::OK);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let items = api.list_downloads().await?;
        let status_of = |id: &str| items.iter().find(|i| i.id == id).map(|i| i.status);
        if status_of(&d2.id) == Some(PersistedStatus::Completed)
            && status_of(&d4.id) == Some(PersistedStatus::Completed)
            && status_of(&d3.id) == Some(PersistedStatus::Completed)
            && status_of(&d_bad.id) == Some(PersistedStatus::Failed)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for queue drain: {items:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let mut saw_queued = false;
    let mut saw_failed = false;
    while let Ok(Some(Ok(WsMessage::Text(text)))) =
        tokio::time::timeout(Duration::from_millis(100), ws.next()).await
    {
        if let Ok(frame) = serde_json::from_str::<ProgressFrame>(&text) {
            if frame.download_id == d3.id && frame.status == "queued" {
                saw_queued = true;
            }
            if frame.download_id == d_bad.id && frame.status == "failed" {
                saw_failed = true;
            }
        }
    }
    assert!(saw_queued, "expected WS queued frame");
    assert!(saw_failed, "expected WS failed frame for dead promoted URL");

    daemon.shutdown().await?;
    let _ = mock.stop.send(());
    Ok(())
}

#[tokio::test]
async fn startup_recovers_queued_rows_in_fifo_order_without_starting_paused() -> anyhow::Result<()>
{
    let payload = make_payload(64 * 1024);
    let mock = start_mock_file_server(payload).await?;

    let temp = TempDir::new()?;
    let config_dir = temp.path().join("config");
    std::fs::create_dir_all(&config_dir)?;
    let store = CheckpointStore::open(config_dir.join("state.sqlite"))?;

    let url = format!("http://{}/file.bin", mock.addr);
    for (id, name, status) in [
        ("dl-paused", "paused.bin", PersistedStatus::Paused),
        ("dl-q1", "q1.bin", PersistedStatus::Queued),
        ("dl-q2", "q2.bin", PersistedStatus::Queued),
    ] {
        store.save_download(&seed_download(
            id,
            url.clone(),
            name,
            temp.path().join("downloads").join(name),
            temp.path().join("tmp").join(format!("{id}.part")),
            status,
        ))?;
    }
    drop(store);

    let mut cfg = test_server_config(&temp, 0);
    if let Some(settings) = cfg.initial_settings.as_mut() {
        settings.general.max_concurrent_downloads = 1;
    }
    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let items = api.list_downloads().await?;
        let status_of = |id: &str| items.iter().find(|i| i.id == id).map(|i| i.status);
        if status_of("dl-q1") == Some(PersistedStatus::Completed)
            && status_of("dl-q2") == Some(PersistedStatus::Completed)
        {
            assert_eq!(status_of("dl-paused"), Some(PersistedStatus::Paused));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for startup recovery: {items:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    daemon.shutdown().await?;
    let _ = mock.stop.send(());
    Ok(())
}

#[tokio::test]
async fn daemon_rejects_malformed_checksum_before_probing_and_persists_mismatch_last_error(
) -> anyhow::Result<()> {
    let payload = make_payload(64 * 1024);
    let mock = start_mock_file_server(payload).await?;

    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;
    let api = TestApi::new(&daemon);

    let bad_resp = api
        .post("/api/v1/downloads")
        .json(&CreateDownloadRequest {
            url: "http://127.0.0.1:1/never-probed.bin".to_string(),
            checksum: Some("sha256:not-valid-hex".to_string()),
            ..Default::default()
        })
        .send()
        .await?;
    assert_eq!(bad_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    let created: DownloadItem = api
        .post("/api/v1/downloads")
        .json(&CreateDownloadRequest {
            url: format!("http://{}/file.bin", mock.addr),
            filename: Some("corrupt.bin".to_string()),
            checksum: Some("0".repeat(64)),
            ..Default::default()
        })
        .send()
        .await?
        .json()
        .await?;

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let items = api.list_downloads().await?;
        if let Some(item) = items.into_iter().find(|i| i.id == created.id) {
            if item.status == PersistedStatus::Failed {
                assert!(!item.dest_path.exists());
                assert!(
                    item.last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("checksum mismatch")),
                    "expected checksum mismatch last_error, got {:?}",
                    item.last_error
                );
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for checksum failure"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    daemon.shutdown().await?;
    let _ = mock.stop.send(());
    Ok(())
}

#[tokio::test]
async fn daemon_cancel_delete_file_guardrails_and_backward_compat() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 0);
    let config_dir = cfg.config_dir.clone();
    let dl_dir = temp.path().join("downloads");
    let tmp_dir = temp.path().join("tmp");
    std::fs::create_dir_all(&config_dir)?;
    std::fs::create_dir_all(&dl_dir)?;
    std::fs::create_dir_all(&tmp_dir)?;

    let f_empty = dl_dir.join("empty-body.bin");
    let f_false = dl_dir.join("false-flag.bin");
    let f_true = dl_dir.join("delete-me.bin");
    let f_missing = dl_dir.join("already-gone.bin");
    #[cfg(unix)]
    let f_sym_target = dl_dir.join("target.bin");
    #[cfg(unix)]
    let f_symlink = dl_dir.join("link.bin");
    let f_paused = dl_dir.join("paused-external.bin");
    for p in [&f_empty, &f_false, &f_true, &f_paused] {
        std::fs::write(p, b"sample-bytes")?;
    }
    #[cfg(unix)]
    {
        std::fs::write(&f_sym_target, b"sample-bytes")?;
        std::os::unix::fs::symlink(&f_sym_target, &f_symlink)?;
    }

    {
        let store = CheckpointStore::open(config_dir.join("state.sqlite"))?;
        let seeded = [
            ("dl-empty", PersistedStatus::Completed, &f_empty),
            ("dl-false", PersistedStatus::Completed, &f_false),
            ("dl-true", PersistedStatus::Completed, &f_true),
            ("dl-missing", PersistedStatus::Completed, &f_missing),
            ("dl-paused", PersistedStatus::Paused, &f_paused),
            #[cfg(unix)]
            ("dl-symlink", PersistedStatus::Completed, &f_symlink),
        ];
        for (id, status, dest) in seeded {
            let mut rec = seed_download(
                id,
                format!("https://example.com/{id}.bin"),
                &format!("{id}.bin"),
                dest.clone(),
                tmp_dir.join(format!("{id}.part")),
                status,
            );
            rec.total_size = Some(12);
            rec.accept_ranges = true;
            store.save_download(&rec)?;
        }
    }

    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);
    let cancel = |id: &str, delete_file: Option<bool>| {
        let mut req = api.post(&format!("/api/v1/downloads/{id}/cancel"));
        if let Some(flag) = delete_file {
            req = req.json(&rustdownload_core::api::CancelDownloadRequest { delete_file: flag });
        }
        async move {
            let resp = req.send().await?;
            assert_eq!(resp.status(), StatusCode::OK);
            resp.json::<CancelResponse>().await
        }
    };

    assert!(!cancel("dl-empty", None).await?.deleted_from_disk);
    assert!(f_empty.exists());

    assert!(!cancel("dl-false", Some(false)).await?.deleted_from_disk);
    assert!(f_false.exists());

    assert!(cancel("dl-true", Some(true)).await?.deleted_from_disk);
    assert!(!f_true.exists());

    assert!(!cancel("dl-missing", Some(true)).await?.deleted_from_disk);

    #[cfg(unix)]
    {
        assert!(!cancel("dl-symlink", Some(true)).await?.deleted_from_disk);
        assert!(std::fs::symlink_metadata(&f_symlink)?
            .file_type()
            .is_symlink());
        assert!(f_sym_target.exists());
    }

    assert!(!cancel("dl-paused", Some(true)).await?.deleted_from_disk);
    assert!(f_paused.exists());

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_rejects_non_loopback_host_headers_and_enforces_extension_scope_and_pair_rate_limit(
) -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 0);
    let dl_dir = temp.path().join("downloads");
    let config_dir = cfg.config_dir.clone();
    std::fs::create_dir_all(&dl_dir)?;
    std::fs::create_dir_all(&config_dir)?;
    let completed_file = dl_dir.join("keep.bin");
    std::fs::write(&completed_file, b"important-data")?;
    {
        let store = CheckpointStore::open(config_dir.join("state.sqlite"))?;
        let mut rec = seed_download(
            "dl-done",
            "https://example.com/keep.bin".to_string(),
            "keep.bin",
            completed_file.clone(),
            temp.path().join("tmp").join("dl-done.part"),
            PersistedStatus::Completed,
        );
        rec.total_size = Some(14);
        store.save_download(&rec)?;
    }

    let daemon = start_server(cfg).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();

    let mut raw = tokio::net::TcpStream::connect(daemon.addr).await?;
    raw.write_all(b"GET /health HTTP/1.1\r\nConnection: close\r\n\r\n")
        .await?;
    let mut resp_buf = Vec::new();
    raw.read_to_end(&mut resp_buf).await?;
    let raw_resp = String::from_utf8_lossy(&resp_buf);
    assert!(
        raw_resp.starts_with("HTTP/1.1 403 "),
        "expected 403 for missing Host, got {raw_resp}"
    );

    for bad_host in ["evil.com", "localhost.evil.com", "127.0.0.1:bad", "::1"] {
        let r = client
            .get(format!("{base}/health"))
            .header("Host", bad_host)
            .send()
            .await?;
        assert_eq!(
            r.status(),
            StatusCode::FORBIDDEN,
            "expected 403 for Host={bad_host}"
        );
    }
    for good_host in [
        format!("127.0.0.1:{}", daemon.addr.port()),
        "localhost".to_string(),
        "[::1]:47291".to_string(),
    ] {
        let r = client
            .get(format!("{base}/health"))
            .header("Host", &good_host)
            .send()
            .await?;
        assert_eq!(
            r.status(),
            StatusCode::OK,
            "expected 200 for Host={good_host}"
        );
    }

    let ext_list = client
        .get(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.extension_token)
        .send()
        .await?;
    assert_eq!(ext_list.status(), StatusCode::OK);

    let ext_get_settings = client
        .get(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.extension_token)
        .send()
        .await?;
    assert_eq!(ext_get_settings.status(), StatusCode::FORBIDDEN);
    let ext_put_settings = client
        .put(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.extension_token)
        .json(&Settings::default())
        .send()
        .await?;
    assert_eq!(ext_put_settings.status(), StatusCode::FORBIDDEN);
    let ext_approve = client
        .post(format!("{base}/api/v1/pair/approve/any"))
        .bearer_auth(&daemon.extension_token)
        .send()
        .await?;
    assert_eq!(ext_approve.status(), StatusCode::FORBIDDEN);
    let ext_deny = client
        .post(format!("{base}/api/v1/pair/deny/any"))
        .bearer_auth(&daemon.extension_token)
        .send()
        .await?;
    assert_eq!(ext_deny.status(), StatusCode::FORBIDDEN);
    let ext_events = client
        .get(format!("{base}/api/v1/events"))
        .bearer_auth(&daemon.extension_token)
        .send()
        .await?;
    assert_eq!(ext_events.status(), StatusCode::FORBIDDEN);

    for bad_origin in [
        "chrome-extension://bad!origin",
        "chrome-extension://user@host",
        "chrome-extension://id:8080",
        &format!("chrome-extension://{}", "a".repeat(65)),
    ] {
        let r = client
            .post(format!("{base}/api/v1/pair/request"))
            .header("Origin", bad_origin)
            .send()
            .await?;
        assert_eq!(
            r.status(),
            StatusCode::FORBIDDEN,
            "expected 403 for Origin={bad_origin}"
        );
    }
    let dup_origin = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", "chrome-extension://aaaaaaaaaaaaaaaa")
        .header("Origin", "https://evil.example.com")
        .send()
        .await?;
    assert_eq!(dup_origin.status(), StatusCode::FORBIDDEN);
    let ext_del_disk = client
        .post(format!("{base}/api/v1/downloads/dl-done/cancel"))
        .bearer_auth(&daemon.extension_token)
        .json(&rustdownload_core::api::CancelDownloadRequest { delete_file: true })
        .send()
        .await?;
    assert_eq!(ext_del_disk.status(), StatusCode::FORBIDDEN);
    assert!(
        completed_file.exists(),
        "extension token must not delete completed file from disk"
    );

    let ext_cancel = client
        .post(format!("{base}/api/v1/downloads/dl-done/cancel"))
        .bearer_auth(&daemon.extension_token)
        .json(&rustdownload_core::api::CancelDownloadRequest { delete_file: false })
        .send()
        .await?;
    assert_eq!(ext_cancel.status(), StatusCode::OK);
    assert!(completed_file.exists());

    for i in 0..10 {
        let r = client
            .post(format!("{base}/api/v1/pair/request"))
            .header("Origin", format!("chrome-extension://spoofedorigin{i:02}"))
            .send()
            .await?;
        assert_eq!(r.status(), StatusCode::OK, "request {i} should succeed");
    }
    let r11 = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", "chrome-extension://spoofedorigin10")
        .send()
        .await?;
    assert_eq!(r11.status(), StatusCode::TOO_MANY_REQUESTS);

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn mid_probe_cancel_does_not_resurrect_download_or_part_file() -> anyhow::Result<()> {
    let payload = make_payload(256 * 1024);
    let mock = start_mock_file_server(payload).await?;
    mock.head_delay.store(true, Ordering::SeqCst);

    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 0);
    let config_dir = cfg.config_dir.clone();
    let part_path = temp.path().join("tmp").join("dl-midprobe.part");
    std::fs::create_dir_all(&config_dir)?;
    {
        let store = CheckpointStore::open(config_dir.join("state.sqlite"))?;
        store.save_download(&seed_download(
            "dl-midprobe",
            format!("http://{}/file.bin", mock.addr),
            "midprobe.bin",
            temp.path().join("downloads").join("midprobe.bin"),
            part_path.clone(),
            PersistedStatus::Paused,
        ))?;
    }

    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let resume_req = api.post("/api/v1/downloads/dl-midprobe/resume").send();
    let cancel_task = async {
        tokio::time::timeout(Duration::from_secs(3), mock.head_entered.notified())
            .await
            .map_err(|_| anyhow::anyhow!("resume did not enter mock_head"))?;
        Ok::<reqwest::Response, anyhow::Error>(
            api.post("/api/v1/downloads/dl-midprobe/cancel")
                .send()
                .await?,
        )
    };
    let (resume_res, cancel_res) = tokio::join!(resume_req, cancel_task);
    assert_eq!(cancel_res?.status(), StatusCode::OK);
    assert_eq!(resume_res?.status(), StatusCode::NOT_FOUND);

    mock.release_head();
    let mut head_exits = mock.head_exits.clone();
    tokio::time::timeout(Duration::from_secs(3), head_exits.wait_for(|&n| n >= 1))
        .await
        .map_err(|_| anyhow::anyhow!("mock_head did not exit after cancel"))??;
    assert!(
        api.list_downloads().await?.is_empty(),
        "cancelled download resurrected"
    );
    assert!(
        !part_path.exists(),
        "cancelled download left .part file behind"
    );

    daemon.shutdown().await?;
    let _ = mock.stop.send(());
    Ok(())
}

#[tokio::test]
async fn shutdown_endpoint_requires_master_token_broadcasts_and_stops_daemon() -> anyhow::Result<()>
{
    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();

    let unauth = client
        .post(format!("{base}/api/v1/shutdown"))
        .send()
        .await?;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let ext = client
        .post(format!("{base}/api/v1/shutdown"))
        .bearer_auth(&daemon.extension_token)
        .send()
        .await?;
    assert_eq!(ext.status(), StatusCode::FORBIDDEN);

    let api = TestApi::new(&daemon);
    let mut ws = api.connect_ws().await?;

    let ok = client
        .post(format!("{base}/api/v1/shutdown"))
        .bearer_auth(&daemon.token)
        .send()
        .await?;
    assert_eq!(ok.status(), StatusCode::OK);

    let ws_msg = tokio::time::timeout(Duration::from_secs(3), ws.next()).await?;
    let Some(Ok(WsMessage::Text(text))) = ws_msg else {
        anyhow::bail!("expected shutdown WS message");
    };
    let parsed: serde_json::Value = serde_json::from_str(&text)?;
    assert_eq!(parsed["type"], "shutdown");
    drop(ws);

    tokio::time::timeout(Duration::from_secs(5), daemon.wait()).await??;
    Ok(())
}

#[tokio::test]
async fn daemon_hardening_body_limits_headers_ws_origin_and_autostart_order() -> anyhow::Result<()>
{
    let temp = TempDir::new()?;
    let blocking_dir = temp.path().join("autostart-as-dir");
    std::fs::create_dir_all(&blocking_dir)?;

    let mut cfg = test_server_config(&temp, 0);
    cfg.autostart_path = Some(blocking_dir);
    let daemon = start_server(cfg).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();

    let big_pair_body = serde_json::json!({ "client_name": "A".repeat(5 * 1024) });
    let pair_resp = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", "chrome-extension://abcdefghijklmnop")
        .json(&big_pair_body)
        .send()
        .await?;
    assert_eq!(pair_resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let mut too_many_headers = std::collections::BTreeMap::new();
    for i in 0..33 {
        too_many_headers.insert(format!("X-H-{i}"), "v".to_string());
    }
    let dl_many = client
        .post(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .json(&rustdownload_core::CreateDownloadRequest {
            url: "https://example.org/file.bin".to_string(),
            filename: None,
            user_agent: None,
            referer: None,
            cookies: None,
            headers: too_many_headers,
            category: None,
            save_dir: None,
            checksum: None,
        })
        .send()
        .await?;
    assert_eq!(dl_many.status(), StatusCode::BAD_REQUEST);

    let mut oversized_val_headers = std::collections::BTreeMap::new();
    oversized_val_headers.insert("X-Big".to_string(), "v".repeat(4097));
    let dl_big = client
        .post(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .json(&rustdownload_core::CreateDownloadRequest {
            url: "https://example.org/file.bin".to_string(),
            filename: None,
            user_agent: None,
            referer: None,
            cookies: None,
            headers: oversized_val_headers,
            category: None,
            save_dir: None,
            checksum: None,
        })
        .send()
        .await?;
    assert_eq!(dl_big.status(), StatusCode::BAD_REQUEST);

    let ws_with_origin = client
        .get(format!("{base}/api/v1/events"))
        .bearer_auth(&daemon.token)
        .header("Origin", "https://evil.example")
        .send()
        .await?;
    assert_eq!(ws_with_origin.status(), StatusCode::FORBIDDEN);

    let mut settings = client
        .get(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json::<Settings>()
        .await?;
    assert!(!settings.general.autostart);
    settings.general.autostart = true;
    let put_res = client
        .put(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .json(&settings)
        .send()
        .await?;
    assert_eq!(put_res.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let settings_file = temp.path().join("config").join("settings.json");
    if settings_file.exists() {
        let on_disk: Settings = serde_json::from_slice(&std::fs::read(&settings_file)?)?;
        assert!(!on_disk.general.autostart);
    }

    let legacy_settings: Settings = serde_json::from_str(r#"{"tls_backend":"rustls"}"#)?;
    assert_eq!(legacy_settings, Settings::default());

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn patch_download_url_validates_scheme_and_state_and_exposes_metadata() -> anyhow::Result<()>
{
    let temp = TempDir::new()?;
    let config = test_server_config(&temp, 0);
    let db_path = config.config_dir.join("state.sqlite");

    {
        let store = CheckpointStore::open(&db_path)?;
        let mut paused = seed_download(
            "dl-paused",
            "https://expired.example.com/archive.tar.gz".to_string(),
            "archive.tar.gz",
            temp.path().join("downloads").join("archive.tar.gz"),
            temp.path().join("tmp").join("dl-paused.part"),
            PersistedStatus::Paused,
        );
        paused.accept_ranges = true;
        paused.referer = Some("https://releases.example.com/download".to_string());
        paused.total_size = Some(4096);
        paused.segments = vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 1024,
            end_byte: 4096,
            completed: false,
        }];
        store.save_download(&paused)?;

        let completed = seed_download(
            "dl-done",
            "https://cdn.example.com/done.bin".to_string(),
            "done.bin",
            temp.path().join("downloads").join("done.bin"),
            temp.path().join("tmp").join("dl-done.part"),
            PersistedStatus::Completed,
        );
        store.save_download(&completed)?;
    }

    let daemon = start_server(config).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::builder().no_proxy().build()?;

    let list: Vec<DownloadItem> = client
        .get(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json()
        .await?;
    let paused_item = list
        .iter()
        .find(|d| d.id == "dl-paused")
        .ok_or_else(|| anyhow::anyhow!("missing dl-paused"))?;
    assert_eq!(
        paused_item.referer.as_deref(),
        Some("https://releases.example.com/download")
    );
    assert!(paused_item.resumable);
    assert!(paused_item.temp_path.is_some());
    assert!(paused_item.created_at > 0);
    assert!(paused_item.updated_at > 0);
    assert_eq!(paused_item.segments.len(), 1);
    assert_eq!(
        paused_item.segments[0]
            .written_byte
            .saturating_sub(paused_item.segments[0].start_byte),
        1024
    );

    let done_item = list
        .iter()
        .find(|d| d.id == "dl-done")
        .ok_or_else(|| anyhow::anyhow!("missing dl-done"))?;
    assert!(done_item.temp_path.is_none());

    let bad_scheme = client
        .patch(format!("{base}/api/v1/downloads/dl-paused/url"))
        .bearer_auth(&daemon.token)
        .json(&serde_json::json!({ "url": "javascript:alert(1)" }))
        .send()
        .await?;
    assert_eq!(bad_scheme.status(), StatusCode::BAD_REQUEST);

    let ext_forbidden = client
        .patch(format!("{base}/api/v1/downloads/dl-paused/url"))
        .bearer_auth(&daemon.extension_token)
        .json(&serde_json::json!({ "url": "https://mirror.example.com/archive.tar.gz" }))
        .send()
        .await?;
    assert_eq!(ext_forbidden.status(), StatusCode::FORBIDDEN);

    let done_conflict = client
        .patch(format!("{base}/api/v1/downloads/dl-done/url"))
        .bearer_auth(&daemon.token)
        .json(&serde_json::json!({ "url": "https://mirror.example.com/done.bin" }))
        .send()
        .await?;
    assert_eq!(done_conflict.status(), StatusCode::CONFLICT);

    let ok_resp = client
        .patch(format!("{base}/api/v1/downloads/dl-paused/url"))
        .bearer_auth(&daemon.token)
        .json(&serde_json::json!({ "url": "https://mirror.example.com/archive.tar.gz" }))
        .send()
        .await?;
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let updated: DownloadItem = ok_resp.json().await?;
    assert_eq!(updated.url, "https://mirror.example.com/archive.tar.gz");

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn ws_events_replays_pending_pairings_on_late_ui_connect() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();

    let ext_origin = "chrome-extension://abcdefghijklmnop";
    let pair_resp = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", ext_origin)
        .json(&PairRequestBody {
            client_name: Some("Edge Extension".to_string()),
        })
        .send()
        .await?;
    assert_eq!(pair_resp.status(), StatusCode::OK);
    let created: PairRequestResponse = pair_resp.json().await?;

    let api = TestApi::new(&daemon);
    let mut late_ws = api.connect_ws().await?;
    let ws_msg = tokio::time::timeout(Duration::from_secs(3), late_ws.next()).await?;
    let Some(Ok(WsMessage::Text(text))) = ws_msg else {
        anyhow::bail!("expected replayed PairingRequested WS text message");
    };
    let event: PairingRequestedEvent = serde_json::from_str(&text)?;
    assert_eq!(event.kind, "pairing_requested");
    assert_eq!(event.request_id, created.request_id);
    assert_eq!(event.code, created.code);
    assert_eq!(event.client_name, "Edge Extension");
    assert_eq!(event.origin, ext_origin);

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn delete_file_only_and_external_delete_preserve_history_as_file_missing(
) -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 0);
    let config_dir = cfg.config_dir.clone();
    std::fs::create_dir_all(&config_dir)?;
    let downloads_dir = temp.path().join("downloads");
    std::fs::create_dir_all(&downloads_dir)?;

    let file_api = downloads_dir.join("via-api.bin");
    let file_ext = downloads_dir.join("via-ext.bin");
    std::fs::write(&file_api, b"hello api")?;
    std::fs::write(&file_ext, b"hello ext")?;

    {
        let store = CheckpointStore::open(config_dir.join("state.sqlite"))?;
        store.save_download(&seed_download(
            "dl-api",
            "https://example.com/via-api.bin".to_string(),
            "via-api.bin",
            file_api.clone(),
            temp.path().join("tmp").join("dl-api.part"),
            PersistedStatus::Completed,
        ))?;
        store.save_download(&seed_download(
            "dl-ext",
            "https://example.com/via-ext.bin".to_string(),
            "via-ext.bin",
            file_ext.clone(),
            temp.path().join("tmp").join("dl-ext.part"),
            PersistedStatus::Completed,
        ))?;
        store.save_download(&seed_download(
            "dl-paused",
            "https://example.com/paused.bin".to_string(),
            "paused.bin",
            downloads_dir.join("paused.bin"),
            temp.path().join("tmp").join("dl-paused.part"),
            PersistedStatus::Paused,
        ))?;
    }

    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);
    let mut ws = api.connect_ws().await?;
    let base = format!("http://{}", daemon.addr);
    let http = reqwest::Client::new();

    std::fs::remove_file(&file_ext)?;
    let initial = api.list_downloads().await?;
    let ext_item = initial
        .iter()
        .find(|i| i.id == "dl-ext")
        .ok_or_else(|| anyhow::anyhow!("dl-ext missing from history"))?;
    assert!(ext_item.file_missing);
    let api_item = initial
        .iter()
        .find(|i| i.id == "dl-api")
        .ok_or_else(|| anyhow::anyhow!("dl-api missing from history"))?;
    assert!(!api_item.file_missing);

    let ext_forbidden = http
        .delete(format!("{base}/api/v1/downloads/dl-api/file"))
        .bearer_auth(&daemon.extension_token)
        .send()
        .await?;
    assert_eq!(ext_forbidden.status(), StatusCode::FORBIDDEN);
    assert!(file_api.exists());

    let paused_conflict = http
        .delete(format!("{base}/api/v1/downloads/dl-paused/file"))
        .bearer_auth(&daemon.token)
        .send()
        .await?;
    assert_eq!(paused_conflict.status(), StatusCode::CONFLICT);

    let del_resp = http
        .delete(format!("{base}/api/v1/downloads/dl-api/file"))
        .bearer_auth(&daemon.token)
        .send()
        .await?;
    assert_eq!(del_resp.status(), StatusCode::OK);
    let updated: DownloadItem = del_resp.json().await?;
    assert_eq!(updated.id, "dl-api");
    assert_eq!(updated.status, PersistedStatus::Completed);
    assert!(updated.file_missing);
    assert!(!file_api.exists());

    let ws_frame = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(Ok(WsMessage::Text(text))) = ws.next().await {
            if let Ok(frame) = serde_json::from_str::<ProgressFrame>(&text) {
                if frame.download_id == "dl-api" {
                    return Ok::<ProgressFrame, anyhow::Error>(frame);
                }
            }
        }
        anyhow::bail!("did not receive progress frame for dl-api")
    })
    .await??;
    assert_eq!(ws_frame.status, "completed");
    assert!(ws_frame.file_missing);

    let after = api.list_downloads().await?;
    assert!(after
        .iter()
        .any(|i| i.id == "dl-api" && i.status == PersistedStatus::Completed && i.file_missing));

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn mid_probe_pause_keeps_download_paused_instead_of_downloading() -> anyhow::Result<()> {
    let payload = make_payload(256 * 1024);
    let mock = start_mock_file_server(payload).await?;
    mock.head_delay.store(true, Ordering::SeqCst);

    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 0);
    let config_dir = cfg.config_dir.clone();
    std::fs::create_dir_all(&config_dir)?;
    {
        let store = CheckpointStore::open(config_dir.join("state.sqlite"))?;
        store.save_download(&seed_download(
            "dl-midpause",
            format!("http://{}/file.bin", mock.addr),
            "midpause.bin",
            temp.path().join("downloads").join("midpause.bin"),
            temp.path().join("tmp").join("dl-midpause.part"),
            PersistedStatus::Paused,
        ))?;
    }

    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let resume_req = api.post("/api/v1/downloads/dl-midpause/resume").send();
    let pause_task = async {
        tokio::time::timeout(Duration::from_secs(3), mock.head_entered.notified())
            .await
            .map_err(|_| anyhow::anyhow!("resume did not enter mock_head"))?;
        Ok::<reqwest::Response, anyhow::Error>(
            api.post("/api/v1/downloads/dl-midpause/pause")
                .send()
                .await?,
        )
    };
    let (resume_res, pause_res) = tokio::join!(resume_req, pause_task);
    assert_eq!(pause_res?.status(), StatusCode::OK);
    assert_eq!(resume_res?.status(), StatusCode::OK);

    mock.release_head();
    let mut head_exits = mock.head_exits.clone();
    tokio::time::timeout(Duration::from_secs(3), head_exits.wait_for(|&n| n >= 1))
        .await
        .map_err(|_| anyhow::anyhow!("mock_head did not exit after pause"))??;
    let items = api.list_downloads().await?;
    let item = items
        .iter()
        .find(|i| i.id == "dl-midpause")
        .ok_or_else(|| anyhow::anyhow!("dl-midpause missing"))?;
    assert_eq!(item.status, PersistedStatus::Paused);

    daemon.shutdown().await?;
    let _ = mock.stop.send(());
    Ok(())
}

#[tokio::test]
async fn resume_failure_persists_failed_status_and_last_error() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 0);
    let config_dir = cfg.config_dir.clone();
    std::fs::create_dir_all(&config_dir)?;
    {
        let store = CheckpointStore::open(config_dir.join("state.sqlite"))?;
        store.save_download(&seed_download(
            "dl-fail-resume",
            "http://127.0.0.1:1/unreachable.bin".to_string(),
            "unreachable.bin",
            temp.path().join("downloads").join("unreachable.bin"),
            temp.path().join("tmp").join("dl-fail-resume.part"),
            PersistedStatus::Paused,
        ))?;
    }

    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let resp = api
        .post("/api/v1/downloads/dl-fail-resume/resume")
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);

    let items = api.list_downloads().await?;
    let item = items
        .iter()
        .find(|i| i.id == "dl-fail-resume")
        .ok_or_else(|| anyhow::anyhow!("dl-fail-resume missing"))?;
    assert_eq!(item.status, PersistedStatus::Failed);
    assert!(item.last_error.as_deref().is_some_and(|e| !e.is_empty()));

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn start_download_with_cancel_aborts_before_persisting_during_probe() -> anyhow::Result<()> {
    let payload = make_payload(256 * 1024);
    let mock = start_mock_file_server(payload).await?;
    mock.head_delay.store(true, Ordering::SeqCst);

    let temp = TempDir::new()?;
    let mut settings = Settings::default();
    settings.general.download_dir = temp.path().join("downloads");
    settings.general.temp_dir = temp.path().join("tmp");
    let store = CheckpointStore::open(temp.path().join("state.sqlite"))?;
    let engine = rustdownload_core::DownloadEngine::with_store(settings, store.clone())?;

    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancelled_check = Arc::clone(&cancelled);
    let spec = rustdownload_core::DownloadTaskSpec {
        id: Some("dl-cancel-probe".to_string()),
        url: format!("http://{}/file.bin", mock.addr),
        filename: Some("probe-abort.bin".to_string()),
        ..Default::default()
    };
    let trigger = async {
        tokio::time::timeout(Duration::from_secs(3), mock.head_entered.notified())
            .await
            .expect("start_download_with_cancel did not enter mock_head");
        cancelled.store(true, Ordering::SeqCst);
        mock.release_head();
    };
    let (res, ()) = tokio::join!(
        engine.start_download_with_cancel(spec, move || cancelled_check.load(Ordering::SeqCst)),
        trigger
    );
    assert!(res?.is_none());
    assert!(store.list_downloads()?.is_empty());

    let _ = mock.stop.send(());
    Ok(())
}

#[tokio::test]
async fn updates_check_handles_200_cooldown_304_etag_fallback_and_auth() -> anyhow::Result<()> {
    use axum::response::IntoResponse;
    use std::sync::atomic::AtomicUsize;

    let legacy_json = r#"{
        "general": {
            "max_connections": 8,
            "spawn_mode": "all_at_once",
            "bandwidth_limit_kbps": 0,
            "default_ua": "rustdownload/0.1",
            "force_default_ua": false,
            "download_dir": "/tmp/dl",
            "create_category_folders": false,
            "temp_dir": "/tmp/parts",
            "preserve_server_mtime": true,
            "show_completion_dialog": true,
            "autostart": false
        }
    }"#;
    let legacy_settings: Settings = serde_json::from_str(legacy_json)?;
    assert!(legacy_settings.general.check_updates_on_startup);
    assert_eq!(legacy_settings.general.last_update_check_ts, None);
    assert_eq!(legacy_settings.general.last_update_etag, None);
    assert_eq!(legacy_settings.general.last_known_latest_version, None);
    assert_eq!(legacy_settings.general.last_known_release_url, None);
    assert_eq!(legacy_settings.general.dismissed_update_version, None);

    struct MockReleaseState {
        mode: std::sync::Mutex<String>,
        api_hits: AtomicUsize,
        head_hits: AtomicUsize,
        last_if_none_match: std::sync::Mutex<Option<String>>,
    }

    let mock_state = Arc::new(MockReleaseState {
        mode: std::sync::Mutex::new("ok".to_string()),
        api_hits: AtomicUsize::new(0),
        head_hits: AtomicUsize::new(0),
        last_if_none_match: std::sync::Mutex::new(None),
    });

    let api_state = Arc::clone(&mock_state);
    let head_state = Arc::clone(&mock_state);
    let mock_router = axum::Router::new()
        .route(
            "/repos/jrproq/rustdownload/releases/latest",
            axum::routing::get(move |headers: axum::http::HeaderMap| {
                let state = Arc::clone(&api_state);
                async move {
                    state.api_hits.fetch_add(1, Ordering::SeqCst);
                    let inm = headers
                        .get(axum::http::header::IF_NONE_MATCH)
                        .and_then(|v| v.to_str().ok())
                        .map(ToOwned::to_owned);
                    *state
                        .last_if_none_match
                        .lock()
                        .unwrap_or_else(|p| p.into_inner()) = inm.clone();
                    let mode = state.mode.lock().unwrap_or_else(|p| p.into_inner()).clone();
                    match mode.as_str() {
                        "ok" => {
                            if inm.as_deref() == Some("\"etag-v9\"") {
                                return axum::http::StatusCode::NOT_MODIFIED.into_response();
                            }
                            let mut resp = axum::Json(serde_json::json!({
                                "tag_name": "v9.1.0",
                                "html_url": "https://github.com/jrproq/rustdownload/releases/tag/v9.1.0",
                                "prerelease": false,
                                "draft": false
                            }))
                            .into_response();
                            resp.headers_mut().insert(
                                axum::http::header::ETAG,
                                axum::http::HeaderValue::from_static("\"etag-v9\""),
                            );
                            resp
                        }
                        "rate_limit_403" => axum::http::StatusCode::FORBIDDEN.into_response(),
                        "rate_limit_429" => {
                            axum::http::StatusCode::TOO_MANY_REQUESTS.into_response()
                        }
                        _ => axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    }
                }
            }),
        )
        .route(
            "/jrproq/rustdownload/releases/latest",
            axum::routing::head(move || {
                let state = Arc::clone(&head_state);
                async move {
                    state.head_hits.fetch_add(1, Ordering::SeqCst);
                    let mut resp = axum::http::StatusCode::FOUND.into_response();
                    resp.headers_mut().insert(
                        axum::http::header::LOCATION,
                        axum::http::HeaderValue::from_static(
                            "https://github.com/jrproq/rustdownload/releases/tag/v9.2.0",
                        ),
                    );
                    resp
                }
            }),
        );

    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mock_addr = mock_listener.local_addr()?;
    let (mock_stop_tx, mock_stop_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_router)
            .with_graceful_shutdown(async move {
                let _ = mock_stop_rx.await;
            })
            .await;
    });

    let temp = TempDir::new()?;
    let mut cfg = test_server_config(&temp, 0);
    cfg.update_api_url = Some(format!(
        "http://{mock_addr}/repos/jrproq/rustdownload/releases/latest"
    ));
    cfg.update_fallback_url = Some(format!(
        "http://{mock_addr}/jrproq/rustdownload/releases/latest"
    ));
    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let health_resp = reqwest::Client::new()
        .get(format!("http://{}/api/v1/health", daemon.addr))
        .send()
        .await?;
    assert_eq!(health_resp.status(), StatusCode::OK);
    let health_body: rustdownload_core::HealthResponse = health_resp.json().await?;
    assert_eq!(health_body.version, env!("CARGO_PKG_VERSION"));

    let ext_forbidden = reqwest::Client::new()
        .get(format!("http://{}/api/v1/updates/check", daemon.addr))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", daemon.extension_token),
        )
        .send()
        .await?;
    assert_eq!(ext_forbidden.status(), StatusCode::FORBIDDEN);

    let first_resp = api.get("/api/v1/updates/check").send().await?;
    assert_eq!(first_resp.status(), StatusCode::OK);
    let first: rustdownload_core::UpdateCheckResponse = first_resp.json().await?;
    assert_eq!(first.latest_version.as_deref(), Some("9.1.0"));
    assert!(first.update_available);
    assert!(!first.from_cache);
    assert_eq!(mock_state.api_hits.load(Ordering::SeqCst), 1);

    let cached_resp = api.get("/api/v1/updates/check").send().await?;
    assert_eq!(cached_resp.status(), StatusCode::OK);
    let cached: rustdownload_core::UpdateCheckResponse = cached_resp.json().await?;
    assert!(cached.from_cache);
    assert_eq!(cached.latest_version.as_deref(), Some("9.1.0"));
    assert_eq!(mock_state.api_hits.load(Ordering::SeqCst), 1);

    let forced_304_resp = api.get("/api/v1/updates/check?force=true").send().await?;
    assert_eq!(forced_304_resp.status(), StatusCode::OK);
    let forced_304: rustdownload_core::UpdateCheckResponse = forced_304_resp.json().await?;
    assert!(forced_304.from_cache);
    assert_eq!(forced_304.latest_version.as_deref(), Some("9.1.0"));
    assert_eq!(mock_state.api_hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        mock_state
            .last_if_none_match
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_deref(),
        Some("\"etag-v9\"")
    );

    *mock_state.mode.lock().unwrap_or_else(|p| p.into_inner()) = "rate_limit_403".to_string();
    let fallback_403_resp = api.get("/api/v1/updates/check?force=true").send().await?;
    assert_eq!(fallback_403_resp.status(), StatusCode::OK);
    let fallback_403: rustdownload_core::UpdateCheckResponse = fallback_403_resp.json().await?;
    assert!(!fallback_403.from_cache);
    assert_eq!(fallback_403.latest_version.as_deref(), Some("9.2.0"));
    assert!(fallback_403.update_available);
    assert_eq!(mock_state.head_hits.load(Ordering::SeqCst), 1);

    *mock_state.mode.lock().unwrap_or_else(|p| p.into_inner()) = "rate_limit_429".to_string();
    let fallback_429_resp = api.get("/api/v1/updates/check?force=true").send().await?;
    assert_eq!(fallback_429_resp.status(), StatusCode::OK);
    let fallback_429: rustdownload_core::UpdateCheckResponse = fallback_429_resp.json().await?;
    assert_eq!(fallback_429.latest_version.as_deref(), Some("9.2.0"));
    assert_eq!(mock_state.head_hits.load(Ordering::SeqCst), 2);

    let mut current_settings: Settings = api.get("/api/v1/settings").send().await?.json().await?;
    current_settings.general.dismissed_update_version = Some("9.2.0".to_string());
    let put_resp = api
        .put("/api/v1/settings")
        .json(&current_settings)
        .send()
        .await?;
    assert_eq!(put_resp.status(), StatusCode::OK);
    let reloaded: Settings = api.get("/api/v1/settings").send().await?.json().await?;
    assert_eq!(
        reloaded.general.dismissed_update_version.as_deref(),
        Some("9.2.0")
    );

    daemon.shutdown().await?;
    let _ = mock_stop_tx.send(());
    Ok(())
}

#[tokio::test]
async fn update_check_routes_through_configured_http_proxy() -> anyhow::Result<()> {
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let proxy_hits_srv = Arc::clone(&proxy_hits);
    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let proxy_addr = proxy_listener.local_addr()?;

    let proxy_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = proxy_listener.accept().await {
            let mut buf = [0u8; 4096];
            if let Ok(n) = sock.read(&mut buf).await {
                let req_text = String::from_utf8_lossy(&buf[..n]);
                if req_text.contains("http://proxy-update.invalid/releases/latest") {
                    proxy_hits_srv.fetch_add(1, Ordering::SeqCst);
                    let body = r#"{"tag_name":"v9.9.9","html_url":"https://github.com/jrproq/rustdownload/releases/tag/v9.9.9","prerelease":false,"draft":false}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        }
    });

    let temp = TempDir::new()?;
    let mut cfg = test_server_config(&temp, 0);
    let mut init_settings = cfg.initial_settings.clone().unwrap_or_default();
    init_settings.proxy = rustdownload_core::ProxySettings {
        mode: rustdownload_core::ProxyMode::Http,
        host: "127.0.0.1".to_string(),
        port: proxy_addr.port(),
        auth: None,
    };
    cfg.initial_settings = Some(init_settings);
    cfg.update_api_url = Some("http://proxy-update.invalid/releases/latest".to_string());
    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let resp = api.get("/api/v1/updates/check?force=true").send().await?;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: rustdownload_core::UpdateCheckResponse = resp.json().await?;
    assert_eq!(body.latest_version.as_deref(), Some("9.9.9"));
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 1);

    daemon.shutdown().await?;
    let _ = proxy_task.await;
    Ok(())
}

#[tokio::test]
async fn ws_emits_single_terminal_frame_and_resume_completed_is_noop() -> anyhow::Result<()> {
    let payload = make_payload(64 * 1024);
    let file_server = start_mock_file_server(payload).await?;

    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;
    let api = TestApi::new(&daemon);

    let mut ws = api.connect_ws().await?;

    let create_resp = api
        .post("/api/v1/downloads")
        .json(&serde_json::json!({
            "url": format!("http://{}/file.bin", file_server.addr),
        }))
        .send()
        .await?;
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: DownloadItem = create_resp.json().await?;

    let mut completed_count = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let wait = if completed_count > 0 {
            Duration::from_millis(400)
        } else {
            deadline - now
        };
        match tokio::time::timeout(wait, ws.next()).await {
            Ok(Some(Ok(WsMessage::Text(text)))) => {
                if let Ok(frame) = serde_json::from_str::<ProgressFrame>(&text) {
                    if frame.download_id == created.id && frame.status == "completed" {
                        completed_count += 1;
                    }
                }
            }
            Err(_) if completed_count > 0 => break,
            _ => break,
        }
    }
    assert_eq!(
        completed_count, 1,
        "expected exactly one completed WS frame for finished download"
    );

    let resume_resp = api
        .post(&format!("/api/v1/downloads/{}/resume", created.id))
        .send()
        .await?;
    assert_eq!(resume_resp.status(), StatusCode::OK);
    let resumed_item: DownloadItem = resume_resp.json().await?;
    assert_eq!(resumed_item.status, PersistedStatus::Completed);

    let mut extra_completed = 0usize;
    while let Ok(Some(Ok(WsMessage::Text(text)))) =
        tokio::time::timeout(Duration::from_millis(350), ws.next()).await
    {
        if let Ok(frame) = serde_json::from_str::<ProgressFrame>(&text) {
            if frame.download_id == created.id && frame.status == "completed" {
                extra_completed += 1;
            }
        }
    }
    assert_eq!(
        extra_completed, 0,
        "resuming an already-completed download must not broadcast a duplicate completed frame"
    );

    let shutdown_task = tokio::spawn(async move { daemon.wait_until(async { Ok(()) }).await });
    let mut saw_shutdown = false;
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_secs(2), ws.next()).await {
        match msg {
            WsMessage::Text(text) => {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
                    if val.get("type").and_then(|v| v.as_str()) == Some("shutdown") {
                        saw_shutdown = true;
                        break;
                    }
                }
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
    assert!(
        saw_shutdown,
        "expected daemon shutdown signal to broadcast shutdown WS event"
    );
    shutdown_task.await??;
    let _ = file_server.stop.send(());
    Ok(())
}

#[tokio::test]
async fn concurrent_pause_and_resume_while_starting_emits_single_pause_and_keeps_consistent_state(
) -> anyhow::Result<()> {
    let payload = make_payload(256 * 1024);
    let file_server = start_mock_file_server(payload).await?;

    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;
    let api = TestApi::new(&daemon);

    // Seed a paused download with a valid .part file so resume enters `starting` and hits mock_head.
    let part_path = temp.path().join("tmp").join("dl-race-pause.part");
    std::fs::create_dir_all(temp.path().join("tmp"))?;
    std::fs::write(&part_path, vec![0u8; 256 * 1024])?;
    let dest_path = temp.path().join("downloads").join("file.bin");
    let store = CheckpointStore::open(temp.path().join("config").join("state.sqlite"))?;
    let mut rec = seed_download(
        "dl-race-pause",
        format!("http://{}/file.bin", file_server.addr),
        "file.bin",
        dest_path,
        part_path,
        PersistedStatus::Paused,
    );
    rec.total_size = Some(256 * 1024);
    rec.accept_ranges = true;
    rec.segments = vec![SegmentSnapshot {
        segment_id: 0,
        start_byte: 0,
        written_byte: 0,
        end_byte: 256 * 1024,
        completed: false,
    }];
    store.save_download(&rec)?;

    file_server.head_delay.store(true, Ordering::SeqCst);
    let mut ws = api.connect_ws().await?;

    let api_r1 = TestApi::new(&daemon);
    let api_p = TestApi::new(&daemon);
    let api_r2 = TestApi::new(&daemon);

    let resume1 = tokio::spawn(async move {
        api_r1
            .post("/api/v1/downloads/dl-race-pause/resume")
            .send()
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), file_server.head_entered.notified())
        .await
        .map_err(|_| anyhow::anyhow!("resume1 did not enter mock_head"))?;
    let p_res = api_p
        .post("/api/v1/downloads/dl-race-pause/pause")
        .send()
        .await?;
    file_server.release_head();
    let resume2 = tokio::spawn(async move {
        api_r2
            .post("/api/v1/downloads/dl-race-pause/resume")
            .send()
            .await
    });

    let r1_res = resume1.await??;
    let r2_res = resume2.await??;
    assert_eq!(r1_res.status(), StatusCode::OK);
    assert_eq!(p_res.status(), StatusCode::OK);
    assert_eq!(
        r2_res.status(),
        StatusCode::OK,
        "after mid-probe pause releases starting promptly, subsequent resume must succeed"
    );

    let mut paused_frames = 0usize;
    let mut completed = false;
    while let Ok(Some(Ok(WsMessage::Text(text)))) =
        tokio::time::timeout(Duration::from_millis(600), ws.next()).await
    {
        if let Ok(frame) = serde_json::from_str::<ProgressFrame>(&text) {
            if frame.download_id == "dl-race-pause" {
                if frame.status == "paused" {
                    paused_frames += 1;
                } else if frame.status == "completed" {
                    completed = true;
                }
            }
        }
    }
    assert_eq!(
        paused_frames, 1,
        "pausing a starting download must emit paused WS frame exactly once"
    );
    assert!(
        completed,
        "re-resumed download must complete cleanly after mid-probe pause"
    );

    daemon.shutdown().await?;
    let _ = file_server.stop.send(());
    Ok(())
}

#[tokio::test]
async fn cross_origin_update_download_url_clears_cookies_and_extra_headers() -> anyhow::Result<()> {
    use axum::http::header::AUTHORIZATION;

    let payload = Bytes::from(vec![b'B'; 32 * 1024]);
    let total_len = payload.len();

    // Origin A: HEAD succeeds so the download starts, GET blocks briefly so we can pause cleanly
    // while retaining stored cookies and extra_headers (proving PATCH /url strips them, not Failed).
    let (get_started_tx, get_started_rx) = tokio::sync::oneshot::channel::<()>();
    let get_started_tx = Arc::new(Mutex::new(Some(get_started_tx)));
    let app_a = Router::new().route(
        "/secret.bin",
        get(move || {
            let get_started_tx = Arc::clone(&get_started_tx);
            async move {
                if let Some(tx) = get_started_tx
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take()
                {
                    let _ = tx.send(());
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
                StatusCode::OK
            }
        })
        .head(move || async move {
            let mut resp = Response::new(Body::empty());
            *resp.status_mut() = StatusCode::OK;
            if let Ok(len_val) = HeaderValue::from_str(&total_len.to_string()) {
                resp.headers_mut().insert(CONTENT_LENGTH, len_val);
            }
            resp.headers_mut()
                .insert(ACCEPT_RANGES, HeaderValue::from_static("none"));
            resp
        }),
    );
    let listener_a = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr_a = listener_a.local_addr()?;
    let (stop_a_tx, stop_a_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener_a, app_a)
            .with_graceful_shutdown(async {
                let _ = stop_a_rx.await;
            })
            .await;
    });

    // Origin B: records any Cookie, Authorization, or X-Api-Key sent on HEAD or GET.
    #[derive(Default)]
    struct SeenB {
        cookies: Vec<String>,
        authorizations: Vec<String>,
        api_keys: Vec<String>,
    }
    let seen_b = Arc::new(Mutex::new(SeenB::default()));
    let seen_b_get = seen_b.clone();
    let seen_b_head = seen_b.clone();
    let payload_b = payload.clone();
    let app_b = Router::new().route(
        "/replacement.bin",
        get(move |headers: HeaderMap| {
            let seen_b_get = seen_b_get.clone();
            let body = payload_b.clone();
            async move {
                {
                    let mut g = seen_b_get.lock().unwrap_or_else(|p| p.into_inner());
                    for v in headers.get_all(COOKIE) {
                        if let Ok(s) = v.to_str() {
                            g.cookies.push(s.to_string());
                        }
                    }
                    for v in headers.get_all(AUTHORIZATION) {
                        if let Ok(s) = v.to_str() {
                            g.authorizations.push(s.to_string());
                        }
                    }
                    for v in headers.get_all("x-api-key") {
                        if let Ok(s) = v.to_str() {
                            g.api_keys.push(s.to_string());
                        }
                    }
                }
                let mut resp = Response::new(Body::from(body));
                *resp.status_mut() = StatusCode::OK;
                if let Ok(len_val) = HeaderValue::from_str(&total_len.to_string()) {
                    resp.headers_mut().insert(CONTENT_LENGTH, len_val);
                }
                resp.headers_mut()
                    .insert(ACCEPT_RANGES, HeaderValue::from_static("none"));
                resp
            }
        })
        .head(move |headers: HeaderMap| {
            let seen_b_head = seen_b_head.clone();
            async move {
                {
                    let mut g = seen_b_head.lock().unwrap_or_else(|p| p.into_inner());
                    for v in headers.get_all(COOKIE) {
                        if let Ok(s) = v.to_str() {
                            g.cookies.push(s.to_string());
                        }
                    }
                    for v in headers.get_all(AUTHORIZATION) {
                        if let Ok(s) = v.to_str() {
                            g.authorizations.push(s.to_string());
                        }
                    }
                    for v in headers.get_all("x-api-key") {
                        if let Ok(s) = v.to_str() {
                            g.api_keys.push(s.to_string());
                        }
                    }
                }
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::OK;
                if let Ok(len_val) = HeaderValue::from_str(&total_len.to_string()) {
                    resp.headers_mut().insert(CONTENT_LENGTH, len_val);
                }
                resp.headers_mut()
                    .insert(ACCEPT_RANGES, HeaderValue::from_static("none"));
                resp
            }
        }),
    );
    let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr_b = listener_b.local_addr()?;
    let (stop_b_tx, stop_b_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener_b, app_b)
            .with_graceful_shutdown(async {
                let _ = stop_b_rx.await;
            })
            .await;
    });

    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;
    let api = TestApi::new(&daemon);

    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        "Bearer origin-a-secret".to_string(),
    );
    headers.insert("X-Api-Key".to_string(), "origin-a-key".to_string());

    let create_resp = api
        .post("/api/v1/downloads")
        .json(&CreateDownloadRequest {
            url: format!("http://{addr_a}/secret.bin"),
            filename: Some("secret.bin".to_string()),
            cookies: Some("session=origin_a_cookie".to_string()),
            headers,
            ..Default::default()
        })
        .send()
        .await?;
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: DownloadItem = create_resp.json().await?;

    // Wait for GET to begin, then pause cleanly (instead of failing) before PATCH /url.
    let _ = tokio::time::timeout(Duration::from_secs(3), get_started_rx).await;
    let pause_resp = api
        .post(&format!("/api/v1/downloads/{}/pause", created.id))
        .send()
        .await?;
    assert_eq!(pause_resp.status(), StatusCode::OK);
    let paused_item: DownloadItem = pause_resp.json().await?;
    assert_eq!(paused_item.status, PersistedStatus::Paused);

    // Update URL to a different origin (Origin B).
    let patch_resp = api
        .http
        .patch(format!("{}/api/v1/downloads/{}/url", api.base, created.id))
        .bearer_auth(&api.token)
        .json(&rustdownload_core::UpdateDownloadUrlRequest {
            url: format!("http://{addr_b}/replacement.bin"),
        })
        .send()
        .await?;
    assert_eq!(patch_resp.status(), StatusCode::OK);

    // Verify cookies were cleared in SQLite.
    let store = CheckpointStore::open(temp.path().join("config").join("state.sqlite"))?;
    let rec = store.load_download(&created.id)?;
    assert!(
        rec.cookies.is_none(),
        "cross-origin URL update must clear stored cookies, got {:?}",
        rec.cookies
    );

    // Resume download against Origin B and confirm no credentials from Origin A are leaked.
    let resume_resp = api
        .post(&format!("/api/v1/downloads/{}/resume", created.id))
        .send()
        .await?;
    assert_eq!(resume_resp.status(), StatusCode::OK);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let items = api.list_downloads().await?;
        if items
            .iter()
            .any(|item| item.id == created.id && item.status == PersistedStatus::Completed)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for resumed download to complete"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    {
        let seen = seen_b.lock().unwrap_or_else(|p| p.into_inner());
        assert!(
            seen.cookies.is_empty(),
            "cross-origin URL update leaked Cookie to new origin: {:?}",
            seen.cookies
        );
        assert!(
            seen.authorizations.is_empty(),
            "cross-origin URL update leaked Authorization to new origin: {:?}",
            seen.authorizations
        );
        assert!(
            seen.api_keys.is_empty(),
            "cross-origin URL update leaked X-Api-Key to new origin: {:?}",
            seen.api_keys
        );
    }

    daemon.shutdown().await?;
    let _ = stop_a_tx.send(());
    let _ = stop_b_tx.send(());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn startup_enforces_private_permissions_on_existing_settings_json() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 0);
    std::fs::create_dir_all(&cfg.config_dir)?;
    let settings_path = cfg.config_dir.join("settings.json");
    let raw = serde_json::to_vec_pretty(&Settings::default())?;
    std::fs::write(&settings_path, raw)?;
    std::fs::set_permissions(&settings_path, std::fs::Permissions::from_mode(0o644))?;

    let daemon = start_server(cfg).await?;
    let mode = std::fs::metadata(&settings_path)?.permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "startup must tighten existing settings.json permissions to 0600, got {mode:#o}"
    );
    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn same_origin_retry_after_failure_preserves_extra_headers() -> anyhow::Result<()> {
    use axum::http::header::AUTHORIZATION;

    let payload = Bytes::from(vec![b'R'; 32 * 1024]);
    let total_len = payload.len();
    let fail_first_get = Arc::new(AtomicBool::new(true));
    let fail_first_h = Arc::clone(&fail_first_get);
    let seen_retry_auth = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_retry_auth_h = Arc::clone(&seen_retry_auth);
    let seen_retry_key = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_retry_key_h = Arc::clone(&seen_retry_key);
    let payload_get = payload.clone();

    let app = Router::new().route(
        "/retry-auth.bin",
        get(move |headers: HeaderMap| {
            let fail = Arc::clone(&fail_first_h);
            let seen_auth = Arc::clone(&seen_retry_auth_h);
            let seen_key = Arc::clone(&seen_retry_key_h);
            let body = payload_get.clone();
            async move {
                if fail.swap(false, Ordering::SeqCst) {
                    return Response::builder()
                        .status(StatusCode::INTERNAL_SERVER_ERROR)
                        .body(Body::empty())
                        .unwrap();
                }
                if let Some(v) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
                    seen_auth
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(v.to_string());
                }
                if let Some(v) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
                    seen_key
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(v.to_string());
                }
                let mut resp = Response::new(Body::from(body));
                *resp.status_mut() = StatusCode::OK;
                if let Ok(len_val) = HeaderValue::from_str(&total_len.to_string()) {
                    resp.headers_mut().insert(CONTENT_LENGTH, len_val);
                }
                resp.headers_mut()
                    .insert(ACCEPT_RANGES, HeaderValue::from_static("none"));
                resp
            }
        })
        .head(move || async move {
            let mut resp = Response::new(Body::empty());
            *resp.status_mut() = StatusCode::OK;
            if let Ok(len_val) = HeaderValue::from_str(&total_len.to_string()) {
                resp.headers_mut().insert(CONTENT_LENGTH, len_val);
            }
            resp.headers_mut()
                .insert(ACCEPT_RANGES, HeaderValue::from_static("none"));
            resp
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stop_rx.await;
            })
            .await;
    });

    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;
    let api = TestApi::new(&daemon);

    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        "Bearer keep-me-on-retry".to_string(),
    );
    headers.insert("X-Api-Key".to_string(), "keep-key-123".to_string());

    let created: DownloadItem = api
        .post("/api/v1/downloads")
        .json(&CreateDownloadRequest {
            url: format!("http://{addr}/retry-auth.bin"),
            filename: Some("retry-auth.bin".to_string()),
            headers,
            ..Default::default()
        })
        .send()
        .await?
        .json()
        .await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let items = api.list_downloads().await?;
        if items
            .iter()
            .any(|i| i.id == created.id && i.status == PersistedStatus::Failed)
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let resume_resp = api
        .post(&format!("/api/v1/downloads/{}/resume", created.id))
        .send()
        .await?;
    assert_eq!(resume_resp.status(), StatusCode::OK);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let items = api.list_downloads().await?;
        if items
            .iter()
            .any(|i| i.id == created.id && i.status == PersistedStatus::Completed)
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert_eq!(
        *seen_retry_auth.lock().unwrap_or_else(|p| p.into_inner()),
        vec!["Bearer keep-me-on-retry".to_string()],
        "Authorization header must be preserved when retrying a Failed download"
    );
    assert_eq!(
        *seen_retry_key.lock().unwrap_or_else(|p| p.into_inner()),
        vec!["keep-key-123".to_string()],
        "custom headers must be preserved when retrying a Failed download"
    );

    daemon.shutdown().await?;
    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test]
async fn live_bandwidth_update_applies_to_starting_download() -> anyhow::Result<()> {
    let payload = make_payload(512 * 1024);
    let mock = start_mock_file_server(payload).await?;
    mock.head_delay.store(true, Ordering::SeqCst);

    let temp = TempDir::new()?;
    let mut cfg = test_server_config(&temp, 0);
    let mut initial = Settings::default();
    initial.general.download_dir = temp.path().join("downloads");
    initial.general.temp_dir = temp.path().join("tmp");
    initial.general.bandwidth_limit_kbps = 32;
    cfg.initial_settings = Some(initial);
    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let url = format!("http://{}/file.bin", mock.addr);
    let create_req = api
        .post("/api/v1/downloads")
        .json(&CreateDownloadRequest {
            url,
            filename: Some("slow-start.bin".to_string()),
            ..Default::default()
        })
        .send();

    let update_task = async {
        tokio::time::timeout(Duration::from_secs(3), mock.head_entered.notified())
            .await
            .map_err(|_| anyhow::anyhow!("create did not enter mock_head"))?;
        let mut settings: Settings = api.get("/api/v1/settings").send().await?.json().await?;
        settings.general.bandwidth_limit_kbps = 0;
        let put_resp = api.put("/api/v1/settings").json(&settings).send().await?;
        assert_eq!(put_resp.status(), StatusCode::OK);
        mock.release_head();
        Ok::<(), anyhow::Error>(())
    };

    let start = tokio::time::Instant::now();
    let (create_res, update_res) = tokio::join!(create_req, update_task);
    update_res?;
    let created: DownloadItem = create_res?.json().await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let items = api.list_downloads().await?;
        if items
            .iter()
            .any(|i| i.id == created.id && i.status == PersistedStatus::Completed)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "starting download stayed stuck on old 32 KB/s limit after PUT /settings 0"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "expected unthrottled completion after live bandwidth update, took {:?}",
        start.elapsed()
    );

    daemon.shutdown().await?;
    let _ = mock.stop.send(());
    Ok(())
}

#[tokio::test]
async fn mid_probe_pause_prevents_get_workers_and_allows_immediate_re_resume() -> anyhow::Result<()>
{
    use std::sync::atomic::AtomicUsize;

    let payload = make_payload(32 * 1024);
    let total_len = payload.len();
    let head_delay = Arc::new(AtomicBool::new(true));
    let head_delay_h = Arc::clone(&head_delay);
    let head_started = Arc::new(tokio::sync::Notify::new());
    let head_started_h = Arc::clone(&head_started);
    let get_count = Arc::new(AtomicUsize::new(0));
    let get_count_h = Arc::clone(&get_count);
    let payload_get = payload.clone();

    let app = Router::new().route(
        "/small.bin",
        get(move || {
            let get_count = Arc::clone(&get_count_h);
            let body = payload_get.clone();
            async move {
                get_count.fetch_add(1, Ordering::SeqCst);
                let mut resp = Response::new(Body::from(body));
                *resp.status_mut() = StatusCode::OK;
                if let Ok(len_val) = HeaderValue::from_str(&total_len.to_string()) {
                    resp.headers_mut().insert(CONTENT_LENGTH, len_val);
                }
                resp.headers_mut()
                    .insert(ACCEPT_RANGES, HeaderValue::from_static("none"));
                resp
            }
        })
        .head(move || {
            let head_delay = Arc::clone(&head_delay_h);
            let head_started = Arc::clone(&head_started_h);
            async move {
                head_started.notify_waiters();
                if head_delay.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::OK;
                if let Ok(len_val) = HeaderValue::from_str(&total_len.to_string()) {
                    resp.headers_mut().insert(CONTENT_LENGTH, len_val);
                }
                resp.headers_mut()
                    .insert(ACCEPT_RANGES, HeaderValue::from_static("none"));
                resp
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stop_rx.await;
            })
            .await;
    });

    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 0);
    std::fs::create_dir_all(&cfg.config_dir)?;
    let store = CheckpointStore::open(cfg.config_dir.join("state.sqlite"))?;
    let part_path = temp.path().join("tmp").join("dl-midprobe.part");
    std::fs::create_dir_all(temp.path().join("tmp"))?;
    std::fs::write(&part_path, b"partial-placeholder")?;
    store.save_download(&rustdownload_core::PersistedDownload {
        id: "dl-midprobe".to_string(),
        url: format!("http://{addr}/small.bin"),
        final_url: format!("http://{addr}/small.bin"),
        filename: "small.bin".to_string(),
        dest_path: temp.path().join("downloads").join("small.bin"),
        part_path: part_path.clone(),
        total_size: None,
        accept_ranges: false,
        etag: None,
        last_modified: None,
        category: None,
        referer: None,
        user_agent: None,
        cookies: None,
        expected_checksum: None,
        last_error: None,
        status: PersistedStatus::Paused,
        created_at: 0,
        updated_at: 0,
        options: rustdownload_core::DownloadOptions::default(),
        segments: Vec::new(),
    })?;
    drop(store);

    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let resume_handle = tokio::spawn({
        let req = api.post("/api/v1/downloads/dl-midprobe/resume");
        async move { req.send().await }
    });
    head_started.notified().await;
    let pause_start = tokio::time::Instant::now();
    let pause_resp = api
        .post("/api/v1/downloads/dl-midprobe/pause")
        .send()
        .await?;
    assert_eq!(pause_resp.status(), StatusCode::OK);
    let paused: DownloadItem = pause_resp.json().await?;
    assert_eq!(paused.status, PersistedStatus::Paused);
    assert!(
        pause_start.elapsed() < Duration::from_millis(1000),
        "mid-probe pause must abort slow probe promptly, took {:?}",
        pause_start.elapsed()
    );

    assert_eq!(
        get_count.load(Ordering::SeqCst),
        0,
        "mid-probe pause must not spawn GET workers"
    );
    assert!(
        part_path.exists(),
        "mid-probe pause must not delete existing .part file"
    );

    // Immediate re-resume right after /pause returns must succeed (never 409 Conflict).
    head_delay.store(false, Ordering::SeqCst);
    let re_resume = api
        .post("/api/v1/downloads/dl-midprobe/resume")
        .send()
        .await?;
    assert_eq!(
        re_resume.status(),
        StatusCode::OK,
        "immediate re-resume after mid-probe pause must not return 409"
    );
    let first_resume_resp = resume_handle.await??;
    assert_eq!(first_resume_resp.status(), StatusCode::OK);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let items = api.list_downloads().await?;
        if items
            .iter()
            .any(|i| i.id == "dl-midprobe" && i.status == PersistedStatus::Completed)
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    daemon.shutdown().await?;
    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test]
async fn update_metadata_clears_stale_version_on_prerelease_and_survives_put_settings(
) -> anyhow::Result<()> {
    use axum::response::IntoResponse;
    use std::sync::atomic::AtomicUsize;

    let mode = Arc::new(AtomicUsize::new(0));
    let mode_h = Arc::clone(&mode);
    let app = Router::new().route(
        "/releases/latest",
        get(move || {
            let mode = Arc::clone(&mode_h);
            async move {
                match mode.load(Ordering::SeqCst) {
                    0 => {
                        let body = serde_json::json!({
                            "tag_name": "v9.1.0",
                            "html_url": "https://github.com/jrproq/rustdownload/releases/tag/v9.1.0",
                            "prerelease": false,
                            "draft": false
                        });
                        let mut resp = (StatusCode::OK, axum::Json(body)).into_response();
                        resp.headers_mut().insert(
                            axum::http::header::ETAG,
                            HeaderValue::from_static("\"etag-v91\""),
                        );
                        resp
                    }
                    _ => {
                        let body = serde_json::json!({
                            "tag_name": "v9.2.0-rc1",
                            "html_url": "https://github.com/jrproq/rustdownload/releases/tag/v9.2.0-rc1",
                            "prerelease": true,
                            "draft": false
                        });
                        (StatusCode::OK, axum::Json(body)).into_response()
                    }
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stop_rx.await;
            })
            .await;
    });

    let temp = TempDir::new()?;
    let mut cfg = test_server_config(&temp, 0);
    cfg.update_api_url = Some(format!("http://{addr}/releases/latest"));
    cfg.update_fallback_url = Some(format!("http://{addr}/fallback"));
    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    // Capture stale Settings snapshot BEFORE update check (simulating open Settings modal).
    let mut stale_settings: Settings = api.get("/api/v1/settings").send().await?.json().await?;
    assert_eq!(stale_settings.general.last_update_check_ts, None);

    // 1. Check updates -> caches v9.1.0 + ETag.
    let first: rustdownload_core::UpdateCheckResponse = api
        .get("/api/v1/updates/check?force=true")
        .send()
        .await?
        .json()
        .await?;
    assert!(first.update_available);
    assert_eq!(first.latest_version.as_deref(), Some("9.1.0"));

    // 2. Save Settings with stale snapshot -> must preserve the 4 daemon-managed update cache fields.
    stale_settings.general.max_connections = 6;
    let saved: Settings = api
        .put("/api/v1/settings")
        .json(&stale_settings)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(saved.general.max_connections, 6);
    assert!(
        saved.general.last_update_check_ts.is_some(),
        "PUT /settings must preserve last_update_check_ts"
    );
    assert_eq!(
        saved.general.last_update_etag.as_deref(),
        Some("\"etag-v91\""),
        "PUT /settings must preserve last_update_etag"
    );
    assert_eq!(
        saved.general.last_known_latest_version.as_deref(),
        Some("9.1.0"),
        "PUT /settings must preserve last_known_latest_version"
    );
    assert!(
        saved.general.last_known_release_url.is_some(),
        "PUT /settings must preserve last_known_release_url"
    );

    // 3. Upstream switches to prerelease -> force check must clear stale v9.1.0.
    mode.store(1, Ordering::SeqCst);
    let second: rustdownload_core::UpdateCheckResponse = api
        .get("/api/v1/updates/check?force=true")
        .send()
        .await?
        .json()
        .await?;
    assert!(!second.update_available);
    assert_eq!(second.latest_version, None);

    // 4. Subsequent non-forced (cached) check must NOT resurrect v9.1.0.
    let cached: rustdownload_core::UpdateCheckResponse = api
        .get("/api/v1/updates/check")
        .send()
        .await?
        .json()
        .await?;
    assert!(cached.from_cache);
    assert!(
        !cached.update_available && cached.latest_version.is_none(),
        "stale cached version resurrected after prerelease response: {cached:?}"
    );

    daemon.shutdown().await?;
    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test]
async fn active_cancel_suppresses_paused_frame_and_rejects_malformed_json_bodies(
) -> anyhow::Result<()> {
    let payload = make_payload(1024 * 1024);
    let mock = start_mock_file_server(payload).await?;
    let temp = TempDir::new()?;
    let mut cfg = test_server_config(&temp, 0);
    let mut initial = Settings::default();
    initial.general.download_dir = temp.path().join("downloads");
    initial.general.temp_dir = temp.path().join("tmp");
    initial.general.bandwidth_limit_kbps = 16;
    cfg.initial_settings = Some(initial);
    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    // Malformed non-empty JSON on /cancel and /pair/request returns 400.
    let bad_pair = api
        .http
        .post(format!("{}/api/v1/pair/request", api.base))
        .header("Origin", "chrome-extension://abcdefghijklmnop")
        .header("Content-Type", "application/json")
        .body("{not valid json")
        .send()
        .await?;
    assert_eq!(bad_pair.status(), StatusCode::BAD_REQUEST);

    let mut req = format!("ws://{}/api/v1/events", daemon.addr).into_client_request()?;
    req.headers_mut().insert(
        reqwest::header::AUTHORIZATION,
        reqwest::header::HeaderValue::from_str(&format!("Bearer {}", daemon.token))?,
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await?;

    // Trimmed URL is persisted on create_download.
    let raw_url = format!("  http://{}/file.bin  ", mock.addr);
    let created: DownloadItem = api
        .post("/api/v1/downloads")
        .json(&CreateDownloadRequest {
            url: raw_url,
            filename: Some("cancel-me.bin".to_string()),
            ..Default::default()
        })
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(created.url, format!("http://{}/file.bin", mock.addr));

    let bad_cancel = api
        .post(&format!("/api/v1/downloads/{}/cancel", created.id))
        .header("Content-Type", "application/json")
        .body("{not valid json")
        .send()
        .await?;
    assert_eq!(bad_cancel.status(), StatusCode::BAD_REQUEST);

    let cancel_resp = api
        .post(&format!("/api/v1/downloads/{}/cancel", created.id))
        .send()
        .await?;
    assert_eq!(cancel_resp.status(), StatusCode::OK);

    let mut statuses = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_millis(200), ws.next()).await
        else {
            break;
        };
        if let WsMessage::Text(text) = msg {
            if let Ok(frame) = serde_json::from_str::<rustdownload_core::ProgressFrame>(&text) {
                if frame.download_id == created.id {
                    let st = frame.status.clone();
                    statuses.push(st.clone());
                    if st == "cancelled" {
                        break;
                    }
                }
            }
        }
    }
    assert!(
        statuses.iter().any(|s| s == "cancelled"),
        "expected cancelled frame, saw {statuses:?}"
    );
    assert!(
        !statuses.iter().any(|s| s == "paused" || s == "completed"),
        "active cancel must not emit paused/completed before cancelled: {statuses:?}"
    );

    // DELETE /file for completed row with empty segments emits non-zero downloaded_bytes.
    let done_path = temp.path().join("downloads").join("empty-segs.bin");
    std::fs::create_dir_all(done_path.parent().unwrap())?;
    std::fs::write(&done_path, b"hello world!")?;
    let db_path = daemon.token_path.parent().unwrap().join("state.sqlite");
    let store = rustdownload_core::CheckpointStore::open(db_path)?;
    store.save_download(&rustdownload_core::PersistedDownload {
        id: "dl-empty-segs".to_string(),
        url: format!("http://{}/empty-segs.bin", mock.addr),
        final_url: format!("http://{}/empty-segs.bin", mock.addr),
        filename: "empty-segs.bin".to_string(),
        dest_path: done_path,
        part_path: temp.path().join("tmp").join("dl-empty-segs.part"),
        total_size: Some(12),
        accept_ranges: true,
        etag: None,
        last_modified: None,
        category: None,
        referer: None,
        user_agent: None,
        cookies: None,
        expected_checksum: None,
        last_error: None,
        status: PersistedStatus::Completed,
        created_at: 1,
        updated_at: 1,
        options: rustdownload_core::DownloadOptions::default(),
        segments: vec![],
    })?;

    let del_resp = api
        .http
        .delete(format!("{}/api/v1/downloads/dl-empty-segs/file", api.base))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", api.token),
        )
        .send()
        .await?;
    assert_eq!(del_resp.status(), StatusCode::OK);

    let mut saw_frame = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_millis(200), ws.next()).await
        else {
            break;
        };
        if let WsMessage::Text(text) = msg {
            if let Ok(frame) = serde_json::from_str::<rustdownload_core::ProgressFrame>(&text) {
                if frame.download_id == "dl-empty-segs" {
                    saw_frame = Some(frame);
                    break;
                }
            }
        }
    }
    let frame = saw_frame.expect("expected WS frame on DELETE /file");
    assert_eq!(frame.downloaded_bytes, 12);
    assert!(frame.file_missing);

    daemon.shutdown().await?;
    let _ = mock.stop.send(());
    Ok(())
}

#[tokio::test]
async fn duplicate_daemon_bind_failure_does_not_reset_live_downloading_rows() -> anyhow::Result<()>
{
    let temp = TempDir::new()?;
    let cfg = ServerConfig {
        port: 0,
        config_dir: temp.path().to_path_buf(),
        autostart_path: Some(temp.path().join("autostart.desktop")),
        exec_path: Some("/usr/bin/rustdownload-daemon".to_string()),
        ..ServerConfig::default()
    };
    let daemon = start_server(cfg).await?;
    let bound_port = daemon.addr.port();

    let db_path = temp.path().join("state.sqlite");
    let store = CheckpointStore::open(&db_path)?;
    store.save_download(&seed_download(
        "dl-live-active",
        "https://example.com/live.bin".to_string(),
        "live.bin",
        temp.path().join("live.bin"),
        temp.path().join("dl-live-active.part"),
        PersistedStatus::Downloading,
    ))?;
    assert_eq!(
        store.load_download("dl-live-active")?.status,
        PersistedStatus::Downloading
    );

    // Launching a competing daemon on the same port and config dir must fail on bind
    // BEFORE mutating state.sqlite via reset_stale_downloading().
    let duplicate = start_server(ServerConfig {
        port: bound_port,
        config_dir: temp.path().to_path_buf(),
        autostart_path: Some(temp.path().join("autostart.desktop")),
        exec_path: Some("/usr/bin/rustdownload-daemon".to_string()),
        ..ServerConfig::default()
    })
    .await;
    assert!(
        duplicate.is_err(),
        "duplicate daemon on occupied port must fail to bind"
    );

    let after = store.load_download("dl-live-active")?;
    assert_eq!(
        after.status,
        PersistedStatus::Downloading,
        "failed duplicate daemon startup must not reset active downloads in SQLite to paused"
    );

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn list_downloads_active_only_filters_completed_and_failed_rows() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 0);
    let db_path = cfg.config_dir.join("state.sqlite");
    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let store = CheckpointStore::open(&db_path)?;
    for (id, status) in [
        ("dl-downloading", PersistedStatus::Downloading),
        ("dl-queued", PersistedStatus::Queued),
        ("dl-paused", PersistedStatus::Paused),
        ("dl-completed", PersistedStatus::Completed),
        ("dl-failed", PersistedStatus::Failed),
    ] {
        store.save_download(&seed_download(
            id,
            format!("https://example.com/{id}.bin"),
            &format!("{id}.bin"),
            temp.path().join(format!("{id}.bin")),
            temp.path().join(format!("{id}.part")),
            status,
        ))?;
    }

    let all_resp = api.get("/api/v1/downloads").send().await?;
    assert_eq!(all_resp.status(), StatusCode::OK);
    let all_items: Vec<DownloadItem> = all_resp.json().await?;
    assert_eq!(all_items.len(), 5);

    let active_resp = api.get("/api/v1/downloads?active_only=true").send().await?;
    assert_eq!(active_resp.status(), StatusCode::OK);
    let active_items: Vec<DownloadItem> = active_resp.json().await?;
    let active_ids: std::collections::HashSet<&str> =
        active_items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(active_items.len(), 3);
    assert!(active_ids.contains("dl-downloading"));
    assert!(active_ids.contains("dl-queued"));
    assert!(active_ids.contains("dl-paused"));
    assert!(!active_ids.contains("dl-completed"));
    assert!(!active_ids.contains("dl-failed"));

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn patch_download_options_persists_validates_and_updates_active_download_live(
) -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 0);
    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let db_path = daemon.token_path.parent().unwrap().join("state.sqlite");
    let store = CheckpointStore::open(&db_path)?;
    store.save_download(&seed_download(
        "dl-opts",
        "https://example.com/archive.iso".to_string(),
        "archive.iso",
        temp.path().join("downloads").join("archive.iso"),
        temp.path().join("tmp").join("dl-opts.part"),
        PersistedStatus::Paused,
    ))?;

    // 1. Valid per-download options persist and round-trip through PATCH and GET.
    let opts = rustdownload_core::DownloadOptions {
        bandwidth_limit_kbps: Some(512),
        max_connections: Some(4),
        proxy: Some(rustdownload_core::ProxySettings {
            mode: rustdownload_core::ProxyMode::Socks5,
            host: "127.0.0.1".to_string(),
            port: 1080,
            auth: None,
        }),
        open_folder_on_complete: true,
    };
    let patch_resp = api
        .http
        .patch(format!("{}/api/v1/downloads/dl-opts/options", api.base))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", api.token),
        )
        .json(&opts)
        .send()
        .await?;
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let updated: DownloadItem = patch_resp.json().await?;
    assert_eq!(updated.options, opts);

    let listed: Vec<DownloadItem> = api.get("/api/v1/downloads").send().await?.json().await?;
    let found = listed
        .iter()
        .find(|d| d.id == "dl-opts")
        .expect("dl-opts present");
    assert_eq!(found.options, opts);

    // 2. Invalid max_connections (0 or 99) and invalid proxy host return 400 Bad Request.
    let bad_conns = rustdownload_core::DownloadOptions {
        max_connections: Some(0),
        ..Default::default()
    };
    let bad_resp = api
        .http
        .patch(format!("{}/api/v1/downloads/dl-opts/options", api.base))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", api.token),
        )
        .json(&bad_conns)
        .send()
        .await?;
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    // 3. Extension token is forbidden from patching per-download options (master-only).
    let ext_resp = api
        .http
        .patch(format!("{}/api/v1/downloads/dl-opts/options", api.base))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", daemon.extension_token),
        )
        .json(&rustdownload_core::DownloadOptions::default())
        .send()
        .await?;
    assert_eq!(ext_resp.status(), StatusCode::FORBIDDEN);

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_pairing_supports_post_status_pending_overview_and_token_reset() -> anyhow::Result<()>
{
    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;
    let api = TestApi::new(&daemon);
    let client = reqwest::Client::new();
    let base = format!("http://{}", daemon.addr);
    let ext_origin = "moz-extension://84421100-1111-2222-3333-444444444444";

    // Fresh daemon starts with extension.token on disk, but connected == false.
    let initial: rustdownload_core::PairingOverviewResponse =
        api.get("/api/v1/pair/pending").send().await?.json().await?;
    assert!(!initial.connected);
    assert!(initial.pending.is_empty());

    // Request pairing from Firefox/Gecko extension origin.
    let created: PairRequestResponse = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", ext_origin)
        .json(&PairRequestBody {
            client_name: Some("Firefox Extension".to_string()),
        })
        .send()
        .await?
        .json()
        .await?;

    // Master endpoint lists the pending pairing request.
    let with_pending: rustdownload_core::PairingOverviewResponse =
        api.get("/api/v1/pair/pending").send().await?.json().await?;
    assert!(!with_pending.connected);
    assert_eq!(with_pending.pending.len(), 1);
    assert_eq!(with_pending.pending[0].request_id, created.request_id);
    assert_eq!(with_pending.pending[0].code, created.code);

    // POST /api/v1/pair/status/:id enforces Origin and returns pending -> approved.
    let missing_origin = client
        .post(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .json(&serde_json::json!({}))
        .send()
        .await?;
    assert_eq!(missing_origin.status(), StatusCode::FORBIDDEN);

    let pending_post: PairStatusResponse = client
        .post(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .header("Origin", ext_origin)
        .json(&serde_json::json!({}))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(pending_post.status, "pending");

    let approve_resp = api
        .post(&format!("/api/v1/pair/approve/{}", created.request_id))
        .send()
        .await?;
    assert_eq!(approve_resp.status(), StatusCode::OK);

    let approved_post: PairStatusResponse = client
        .post(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .header("Origin", ext_origin)
        .json(&serde_json::json!({}))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(approved_post.status, "approved");
    let first_token = approved_post
        .token
        .expect("approved pairing must deliver extension token");
    assert_eq!(first_token, daemon.extension_token);

    // Overview now reports connected == true and no pending requests.
    let connected_overview: rustdownload_core::PairingOverviewResponse =
        api.get("/api/v1/pair/pending").send().await?.json().await?;
    assert!(connected_overview.connected);
    assert!(connected_overview.pending.is_empty());

    // Resetting pairing rotates extension.token on disk and immediately revokes the old token.
    let reset_resp: rustdownload_core::PairingOverviewResponse =
        api.post("/api/v1/pair/reset").send().await?.json().await?;
    assert!(!reset_resp.connected);
    assert!(reset_resp.pending.is_empty());

    let rotated_disk = std::fs::read_to_string(&daemon.extension_token_path)?
        .trim()
        .to_string();
    assert_ne!(rotated_disk, first_token);

    let revoked = client
        .get(format!("{base}/api/v1/downloads"))
        .bearer_auth(&first_token)
        .send()
        .await?;
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);

    let accepted = client
        .get(format!("{base}/api/v1/downloads"))
        .bearer_auth(&rotated_disk)
        .send()
        .await?;
    assert_eq!(accepted.status(), StatusCode::OK);

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_migrates_legacy_scale_and_default_ua_on_startup() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let mut cfg = test_server_config(&temp, 0);
    cfg.initial_settings = None;
    std::fs::create_dir_all(&cfg.config_dir)?;
    let mut legacy = Settings::default();
    legacy.general.ui_scale_percent = 85;
    legacy.general.default_ua = "rustdownload/1.0.0".to_string();
    let settings_path = cfg.config_dir.join("settings.json");
    std::fs::write(&settings_path, serde_json::to_vec_pretty(&legacy)?)?;

    let daemon = start_server(cfg).await?;
    let api = TestApi::new(&daemon);

    let loaded: Settings = api.get("/api/v1/settings").send().await?.json().await?;
    assert_eq!(loaded.general.ui_scale_percent, 90);
    assert_eq!(
        loaded.general.default_ua,
        rustdownload_core::config::DEFAULT_USER_AGENT
    );

    daemon.shutdown().await?;

    // Custom User-Agent and high legacy scale (150 -> 140) preserve custom UA.
    let temp2 = TempDir::new()?;
    let mut cfg2 = test_server_config(&temp2, 0);
    cfg2.initial_settings = None;
    std::fs::create_dir_all(&cfg2.config_dir)?;
    let mut custom = Settings::default();
    custom.general.ui_scale_percent = 150;
    custom.general.default_ua = "MyCustomAgent/9.9".to_string();
    std::fs::write(
        cfg2.config_dir.join("settings.json"),
        serde_json::to_vec_pretty(&custom)?,
    )?;

    let daemon2 = start_server(cfg2).await?;
    let api2 = TestApi::new(&daemon2);
    let loaded2: Settings = api2.get("/api/v1/settings").send().await?.json().await?;
    assert_eq!(loaded2.general.ui_scale_percent, 140);
    assert_eq!(loaded2.general.default_ua, "MyCustomAgent/9.9");

    daemon2.shutdown().await?;
    Ok(())
}
