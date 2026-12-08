use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, COOKIE, ETAG,
    LAST_MODIFIED, RANGE, REFERER, USER_AGENT,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use futures_util::StreamExt;
use lindm_core::{
    CheckpointStore, PersistedDownload, PersistedStatus, SegmentSnapshot, Settings,
};
use lindm_daemon::{
    is_autostart_enabled_at, load_or_create_token, set_autostart_at, start_server,
    start_server_with_pairing_ttl, CancelResponse, CreateDownloadRequest, DownloadItem,
    HealthResponse, PairRequestBody, PairRequestResponse, PairStatusResponse,
    PairingRequestedEvent, ProgressFrame, ServerConfig, AUTH_TOKEN_FILENAME,
};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[derive(Default)]
struct RecordedHeaders {
    cookie: Option<String>,
    referer: Option<String>,
    user_agent: Option<String>,
    custom_x_token: Option<String>,
}

#[derive(Clone)]
struct MockFileState {
    payload: Bytes,
    recorded: Arc<Mutex<RecordedHeaders>>,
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
    if let Some(val) = req_headers.get("x-custom-test").and_then(|v| v.to_str().ok()) {
        guard.custom_x_token = Some(val.to_string());
    }
}

async fn mock_head(State(state): State<MockFileState>, req_headers: HeaderMap) -> Response {
    record_headers(&state, &req_headers);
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

async fn start_mock_file_server(
    payload: Bytes,
) -> anyhow::Result<(SocketAddr, Arc<Mutex<RecordedHeaders>>, oneshot::Sender<()>)> {
    let recorded = Arc::new(Mutex::new(RecordedHeaders::default()));
    let state = MockFileState {
        payload,
        recorded: recorded.clone(),
    };
    let app = Router::new()
        .route("/file.bin", get(mock_get).head(mock_head))
        .with_state(state);

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let addr = listener.local_addr()?;
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await;
    });
    Ok((addr, recorded, stop_tx))
}

fn test_server_config(temp: &TempDir, bandwidth_limit_kbps: u64) -> ServerConfig {
    let mut settings = Settings::default();
    settings.general.download_dir = temp.path().join("downloads");
    settings.general.temp_dir = temp.path().join("tmp");
    settings.general.max_connections = 4;
    settings.general.bandwidth_limit_kbps = bandwidth_limit_kbps;

    ServerConfig {
        port: 0,
        config_dir: temp.path().join("config"),
        autostart_path: Some(temp.path().join("autostart").join("lindm.desktop")),
        exec_path: Some("/usr/bin/lindm-daemon".to_string()),
        initial_settings: Some(settings),
    }
}

#[test]
fn autostart_helper_writes_and_removes_desktop_entry() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let desktop_path = temp.path().join("autostart").join("lindm.desktop");

    assert!(!is_autostart_enabled_at(&desktop_path));

    set_autostart_at(&desktop_path, true, "/usr/bin/lindm-daemon")?;
    assert!(is_autostart_enabled_at(&desktop_path));
    let contents = std::fs::read_to_string(&desktop_path)?;
    assert!(contents.contains("[Desktop Entry]"));
    assert!(contents.contains("Exec=/usr/bin/lindm-daemon"));
    assert!(contents.contains("X-GNOME-Autostart-enabled=true"));

    set_autostart_at(&desktop_path, false, "/usr/bin/lindm-daemon")?;
    assert!(!is_autostart_enabled_at(&desktop_path));
    // Removing twice must be idempotent.
    set_autostart_at(&desktop_path, false, "/usr/bin/lindm-daemon")?;

    Ok(())
}

#[tokio::test]
async fn daemon_enforces_loopback_0600_token_and_rejects_unauthorized_401() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;

    // Bound exclusively to 127.0.0.1.
    assert_eq!(daemon.addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

    // Token is 32-byte hex (64 lowercase hex chars) saved with 0600 permissions.
    assert_eq!(daemon.token.len(), 64);
    assert!(daemon.token.chars().all(|c| c.is_ascii_hexdigit()));
    let mode = std::fs::metadata(&daemon.token_path)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "auth.token must have 0600 permissions");

    // Re-loading the token file returns the exact same token.
    assert_eq!(load_or_create_token(&daemon.token_path)?, daemon.token);

    let client = reqwest::Client::new();
    let base = format!("http://{}", daemon.addr);

    // Unauthenticated GET /health is allowed.
    let health_resp = client.get(format!("{base}/health")).send().await?;
    assert_eq!(health_resp.status(), StatusCode::OK);
    let health: HealthResponse = health_resp.json().await?;
    assert_eq!(health.status, "ok");
    assert_eq!(health.version, "0.1.1");

    // Missing Authorization header -> 401.
    let no_auth_post = client
        .post(format!("{base}/api/v1/downloads"))
        .json(&CreateDownloadRequest {
            url: "http://127.0.0.1/file.bin".to_string(),
            ..Default::default()
        })
        .send()
        .await?;
    assert_eq!(no_auth_post.status(), StatusCode::UNAUTHORIZED);

    // Wrong Bearer token -> 401 on mutations and reads.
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

    // Query-string ?token= fallback must not authenticate /api/v1/events (header auth only).
    let query_token_ws = client
        .get(format!("{base}/api/v1/events?token={}", daemon.token))
        .send()
        .await?;
    assert_eq!(query_token_ws.status(), StatusCode::UNAUTHORIZED);

    assert!(lindm_daemon::auth::constant_time_eq(b"secret", b"secret"));
    assert!(!lindm_daemon::auth::constant_time_eq(b"secret", b"secreT"));
    assert!(!lindm_daemon::auth::constant_time_eq(b"secret", b"short"));

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_queues_authorized_download_and_streams_ws_progress_frames() -> anyhow::Result<()> {
    // 1.5 MiB payload throttled at 1500 KB/s (~1.0s) guarantees live 250ms WS frames + completion.
    let payload = make_payload(1536 * 1024);
    let (mock_addr, recorded, mock_stop) = start_mock_file_server(payload.clone()).await?;

    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 1500)).await?;
    let base = format!("http://{}", daemon.addr);

    // Connect WebSocket client with Bearer auth header BEFORE starting download.
    let mut ws_req = format!("ws://{}/api/v1/events", daemon.addr).into_client_request()?;
    ws_req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", daemon.token))?,
    );
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(ws_req).await?;

    // Queue download via authorized POST /api/v1/downloads with cookies/referer/UA/headers/category.
    let mut headers = BTreeMap::new();
    headers.insert("X-Custom-Test".to_string(), "lindm-header-ok".to_string());

    let client = reqwest::Client::new();
    let create_resp = client
        .post(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .json(&CreateDownloadRequest {
            url: format!("http://{mock_addr}/file.bin"),
            filename: Some("verified.bin".to_string()),
            cookies: Some("session=abc123".to_string()),
            referer: Some("https://example.org/releases".to_string()),
            user_agent: Some("CustomTestAgent/1.0".to_string()),
            headers,
            category: Some("ISOs".to_string()),
            checksum: None,
        })
        .send()
        .await?;

    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: DownloadItem = create_resp.json().await?;
    assert_eq!(created.filename, "verified.bin");
    assert_eq!(created.category.as_deref(), Some("ISOs"));
    assert_eq!(created.total_bytes, Some(payload.len() as u64));

    // Collect WebSocket progress frames until completed (with timeout).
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

    // Verify 250ms throttling between consecutive downloading frames.
    for pair in downloading_timestamps.windows(2) {
        let gap = pair[1].duration_since(pair[0]);
        assert!(
            gap >= Duration::from_millis(180),
            "expected ~250ms throttled interval, got {gap:?}"
        );
    }

    // Verify per-segment byte ranges, speed, ETA, and terminal status on frames.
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

    // Verify mock server received forwarded Cookie, Referer, User-Agent, and custom headers.
    {
        let rec = recorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(rec.cookie.as_deref(), Some("session=abc123"));
        assert_eq!(rec.referer.as_deref(), Some("https://example.org/releases"));
        assert_eq!(rec.user_agent.as_deref(), Some("CustomTestAgent/1.0"));
        assert_eq!(rec.custom_x_token.as_deref(), Some("lindm-header-ok"));
    }

    // Verify file content on disk inside category folder matches exact payload.
    let expected_path = temp
        .path()
        .join("downloads")
        .join("ISOs")
        .join("verified.bin");
    let disk_bytes = std::fs::read(&expected_path)?;
    assert_eq!(disk_bytes.as_slice(), payload.as_ref());

    // Verify GET /api/v1/downloads lists the completed download.
    let list_resp = client
        .get(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .send()
        .await?;
    assert_eq!(list_resp.status(), StatusCode::OK);
    let items: Vec<DownloadItem> = list_resp.json().await?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, created.id);
    assert_eq!(items[0].status, PersistedStatus::Completed);

    let _ = mock_stop.send(());
    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_pause_resume_cancel_and_settings_endpoints() -> anyhow::Result<()> {
    // 2 MiB payload throttled at 500 KB/s (~4s) so we can pause and cancel mid-flight.
    let payload = make_payload(2 * 1024 * 1024);
    let (mock_addr, _recorded, mock_stop) = start_mock_file_server(payload.clone()).await?;

    let temp = TempDir::new()?;
    let cfg = test_server_config(&temp, 500);
    let autostart_path = cfg
        .autostart_path
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing autostart_path"))?;
    let daemon = start_server(cfg).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();

    // GET /api/v1/settings and PUT /api/v1/settings (including autostart toggle + validation).
    let mut settings: Settings = client
        .get(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json()
        .await?;
    assert!(!settings.general.autostart);

    settings.general.autostart = true;
    let put_resp = client
        .put(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .json(&settings)
        .send()
        .await?;
    assert_eq!(put_resp.status(), StatusCode::OK);
    assert!(is_autostart_enabled_at(&autostart_path));

    // Invalid settings rejected with 400.
    let mut bad_settings = settings.clone();
    bad_settings.general.max_connections = 0;
    let bad_resp = client
        .put(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .json(&bad_settings)
        .send()
        .await?;
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

    // Disable autostart via PUT /api/v1/settings.
    settings.general.autostart = false;
    let put_off = client
        .put(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .json(&settings)
        .send()
        .await?;
    assert_eq!(put_off.status(), StatusCode::OK);
    assert!(!is_autostart_enabled_at(&autostart_path));

    // Queue a download, pause it mid-flight, then resume it to completion (removing throttle first).
    let created: DownloadItem = client
        .post(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .json(&CreateDownloadRequest {
            url: format!("http://{mock_addr}/file.bin"),
            filename: Some("resumable.bin".to_string()),
            ..Default::default()
        })
        .send()
        .await?
        .json()
        .await?;

    tokio::time::sleep(Duration::from_millis(200)).await;

    let paused: DownloadItem = client
        .post(format!("{base}/api/v1/downloads/{}/pause", created.id))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(paused.status, PersistedStatus::Paused);

    // Uncap bandwidth so resume finishes quickly.
    settings.general.bandwidth_limit_kbps = 0;
    let _ = client
        .put(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .json(&settings)
        .send()
        .await?;

    let resume_resp = client
        .post(format!("{base}/api/v1/downloads/{}/resume", created.id))
        .bearer_auth(&daemon.token)
        .send()
        .await?;
    assert_eq!(resume_resp.status(), StatusCode::OK);

    // Wait for resumed download to complete.
    let mut completed = false;
    for _ in 0..50 {
        let items: Vec<DownloadItem> = client
            .get(format!("{base}/api/v1/downloads"))
            .bearer_auth(&daemon.token)
            .send()
            .await?
            .json()
            .await?;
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

    // Queue another throttled download and cancel it.
    settings.general.bandwidth_limit_kbps = 200;
    let _ = client
        .put(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .json(&settings)
        .send()
        .await?;

    let to_cancel: DownloadItem = client
        .post(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .json(&CreateDownloadRequest {
            url: format!("http://{mock_addr}/file.bin"),
            filename: Some("cancelled.bin".to_string()),
            ..Default::default()
        })
        .send()
        .await?
        .json()
        .await?;

    let cancel_resp: CancelResponse = client
        .post(format!("{base}/api/v1/downloads/{}/cancel", to_cancel.id))
        .bearer_auth(&daemon.token)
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

    let remaining: Vec<DownloadItem> = client
        .get(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json()
        .await?;
    assert!(!remaining.iter().any(|d| d.id == to_cancel.id));

    let _ = mock_stop.send(());
    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_binary_starts_and_serves_health_endpoint() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let probe_listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let port = probe_listener.local_addr()?.port();
    drop(probe_listener);

    let config_dir = temp.path().join("bin-config");
    let mut child = Command::new(env!("CARGO_BIN_EXE_lindm-daemon"))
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

    let health = health.ok_or_else(|| anyhow::anyhow!("lindm-daemon binary did not answer /health"))?;
    assert_eq!(health.status, "ok");
    assert_eq!(health.version, "0.1.1");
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

    // Missing Origin and non-extension web origins must be rejected with 403.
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

    // Subscribe authenticated UI WebSocket to observe PairingRequested event.
    let mut ws_req = format!("ws://{}/api/v1/events", daemon.addr).into_client_request()?;
    ws_req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", daemon.token))?,
    );
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(ws_req).await?;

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

    // Verify PairingRequested broadcast over /api/v1/events.
    let ws_msg = tokio::time::timeout(Duration::from_secs(3), ws_stream.next()).await?;
    let Some(Ok(WsMessage::Text(text))) = ws_msg else {
        anyhow::bail!("expected PairingRequested WS text message");
    };
    let event: PairingRequestedEvent = serde_json::from_str(&text)?;
    assert_eq!(event.kind, "pairing_requested");
    assert_eq!(event.request_id, created.request_id);
    assert_eq!(event.code, created.code);
    assert_eq!(event.client_name, "Chrome Extension");

    // Polling from a web origin or a different extension origin must fail with 403.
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

    // Same origin poll returns pending before approval.
    let pending: PairStatusResponse = client
        .get(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .header("Origin", ext_origin)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(pending.status, "pending");
    assert!(pending.token.is_none());

    // Approve endpoint requires valid Bearer auth.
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

    // First poll after approval returns token exactly once.
    let approved: PairStatusResponse = client
        .get(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .header("Origin", ext_origin)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(approved.status, "approved");
    assert_eq!(approved.token.as_deref(), Some(daemon.token.as_str()));

    // Second poll must not re-deliver the token (once-only consumption).
    let second: PairStatusResponse = client
        .get(format!("{base}/api/v1/pair/status/{}", created.request_id))
        .header("Origin", ext_origin)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(second.status, "expired");
    assert!(second.token.is_none());

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn daemon_pairing_denies_and_expires_cleanly() -> anyhow::Result<()> {
    let temp = TempDir::new()?;
    let daemon =
        start_server_with_pairing_ttl(test_server_config(&temp, 0), Duration::from_millis(150))
            .await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();
    let ext_origin = "moz-extension://12345678-1234-1234-1234-123456789abc";

    // Flow 1: Authenticated deny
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

    // Flow 2: TTL expiry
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

    let mut ws_req = format!("ws://{}/api/v1/events", daemon.addr).into_client_request()?;
    ws_req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", daemon.token))?,
    );
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(ws_req).await?;

    let origin_a = "chrome-extension://aaaaaaaaaaaaaaaa";
    let origin_b = "moz-extension://bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";

    // Request 1: dirty control/bidi chars and >64 chars must be sanitized and capped to <=64 chars.
    let dirty_name = format!(
        "  \x00Chrome\r\n\t\u{202E} Spoof {}  ",
        "é".repeat(80)
    );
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

    // Request 2 from same origin: control-only name falls back to default browser label.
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

    // Request 3 from same origin while 2 are pending must return 429 Too Many Requests.
    let req3_resp = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", origin_a)
        .json(&PairRequestBody {
            client_name: Some("Third Attempt".to_string()),
        })
        .send()
        .await?;
    assert_eq!(req3_resp.status(), StatusCode::TOO_MANY_REQUESTS);

    // Different origin still has its own 2-request allowance.
    let other_resp = client
        .post(format!("{base}/api/v1/pair/request"))
        .header("Origin", origin_b)
        .json(&PairRequestBody {
            client_name: Some("Firefox Nightly".to_string()),
        })
        .send()
        .await?;
    assert_eq!(other_resp.status(), StatusCode::OK);

    // Denying one pending request from origin_a frees a slot for origin_a.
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
    let (mock_addr, recorded, mock_stop) = start_mock_file_server(payload.clone()).await?;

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

    // Seed SQLite with a stale `downloading` row carrying persisted auth metadata.
    {
        let store = CheckpointStore::open(&db_path)?;
        store.save_download(&PersistedDownload {
            id: "dl-stale".to_string(),
            url: format!("http://{mock_addr}/file.bin"),
            final_url: format!("http://{mock_addr}/file.bin"),
            filename: "stale.bin".to_string(),
            dest_path: temp.path().join("downloads").join("stale.bin"),
            part_path: part_path.clone(),
            total_size: Some(payload.len() as u64),
            accept_ranges: true,
            etag: Some("\"mock-etag-v1\"".to_string()),
            last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string()),
            category: Some("Archives".to_string()),
            referer: Some("https://persisted.example/dl".to_string()),
            user_agent: Some("PersistedAgent/2.0".to_string()),
            cookies: Some("session=persisted_across_restart".to_string()),
            expected_checksum: None,
            last_error: None,
            status: PersistedStatus::Downloading,
            segments: vec![SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                written_byte: 0,
                end_byte: payload.len() as u64,
                completed: false,
            }],
        })?;
    }

    let daemon = start_server(cfg).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();

    // Verify 0700 on config_dir and 0600 on state.sqlite.
    let dir_mode = std::fs::metadata(&config_dir)?.permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "config_dir must have 0700 permissions");
    let db_mode = std::fs::metadata(&db_path)?.permissions().mode() & 0o777;
    assert_eq!(db_mode, 0o600, "state.sqlite must have 0600 permissions");

    // Verify startup reset `downloading` -> `paused` and preserved category.
    let items: Vec<DownloadItem> = client
        .get(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "dl-stale");
    assert_eq!(items[0].status, PersistedStatus::Paused);
    assert_eq!(items[0].category.as_deref(), Some("Archives"));

    // Resuming after restart must forward persisted cookies, referer, and user_agent.
    let resume_resp = client
        .post(format!("{base}/api/v1/downloads/dl-stale/resume"))
        .bearer_auth(&daemon.token)
        .send()
        .await?;
    assert_eq!(resume_resp.status(), StatusCode::OK);

    let mut completed = false;
    for _ in 0..60 {
        let listed: Vec<DownloadItem> = client
            .get(format!("{base}/api/v1/downloads"))
            .bearer_auth(&daemon.token)
            .send()
            .await?
            .json()
            .await?;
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
        let rec = recorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            rec.cookie.as_deref(),
            Some("session=persisted_across_restart")
        );
        assert_eq!(rec.referer.as_deref(), Some("https://persisted.example/dl"));
        assert_eq!(rec.user_agent.as_deref(), Some("PersistedAgent/2.0"));
    }

    // Stored cookies must be cleared in SQLite once completed.
    {
        let store = CheckpointStore::open(&db_path)?;
        let rec = store.load_download("dl-stale")?;
        assert_eq!(rec.status, PersistedStatus::Completed);
        assert!(rec.cookies.is_none(), "cookies must be cleared on completion");
    }

    // Start a throttled download and shut down: pause_all_active must await done_rx so SQLite
    // already reflects `paused` by the time shutdown() returns.
    let mut settings: Settings = client
        .get(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json()
        .await?;
    settings.general.bandwidth_limit_kbps = 128;
    let _ = client
        .put(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .json(&settings)
        .send()
        .await?;

    let created: DownloadItem = client
        .post(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .json(&CreateDownloadRequest {
            url: format!("http://{mock_addr}/file.bin"),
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

    let _ = mock_stop.send(());
    Ok(())
}

#[tokio::test]
async fn daemon_double_resume_returns_409_conflict() -> anyhow::Result<()> {
    let payload = make_payload(1024 * 1024);
    let head_delay_active = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let head_payload = payload.clone();
    let head_flag = head_delay_active.clone();
    let get_payload_bytes = payload.clone();

    let app = Router::new().route(
        "/slow-head.bin",
        get(move |req_headers: HeaderMap| {
            let get_payload_bytes = get_payload_bytes.clone();
            async move {
                let total = get_payload_bytes.len();
                if let Some(raw_range) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) {
                    if let Some((start, end)) = parse_range(raw_range, total) {
                        let slice = get_payload_bytes.slice(start..=end);
                        let mut resp = Response::new(Body::from(slice.clone()));
                        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
                        insert_header(resp.headers_mut(), CONTENT_LENGTH, &slice.len().to_string());
                        insert_header(
                            resp.headers_mut(),
                            CONTENT_RANGE,
                            &format!("bytes {start}-{end}/{total}"),
                        );
                        resp.headers_mut()
                            .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                        resp.headers_mut()
                            .insert(ETAG, HeaderValue::from_static("\"double-resume-v1\""));
                        return resp;
                    }
                }
                let mut resp = Response::new(Body::from(get_payload_bytes));
                *resp.status_mut() = StatusCode::OK;
                insert_header(resp.headers_mut(), CONTENT_LENGTH, &total.to_string());
                resp.headers_mut()
                    .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                resp.headers_mut()
                    .insert(ETAG, HeaderValue::from_static("\"double-resume-v1\""));
                resp
            }
        })
        .head(move || {
            let head_len = head_payload.len();
            let head_flag = head_flag.clone();
            async move {
                if head_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::OK;
                insert_header(resp.headers_mut(), CONTENT_LENGTH, &head_len.to_string());
                resp.headers_mut()
                    .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                resp.headers_mut()
                    .insert(ETAG, HeaderValue::from_static("\"double-resume-v1\""));
                resp
            }
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let mock_addr = listener.local_addr()?;
    let (mock_stop, mock_stop_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = mock_stop_rx.await;
            })
            .await;
    });

    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 128)).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();

    let created: DownloadItem = client
        .post(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .json(&CreateDownloadRequest {
            url: format!("http://{mock_addr}/slow-head.bin"),
            filename: Some("double-resume.bin".to_string()),
            ..Default::default()
        })
        .send()
        .await?
        .json()
        .await?;

    let paused: DownloadItem = client
        .post(format!("{base}/api/v1/downloads/{}/pause", created.id))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(paused.status, PersistedStatus::Paused);

    // Delay HEAD on resume so both concurrent resume requests overlap inside engine.resume_download.
    head_delay_active.store(true, std::sync::atomic::Ordering::SeqCst);

    let req_a = client
        .post(format!("{base}/api/v1/downloads/{}/resume", created.id))
        .bearer_auth(&daemon.token)
        .send();
    let req_b = client
        .post(format!("{base}/api/v1/downloads/{}/resume", created.id))
        .bearer_auth(&daemon.token)
        .send();

    let (res_a, res_b) = tokio::join!(req_a, req_b);
    let mut statuses = [res_a?.status(), res_b?.status()];
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(
        statuses,
        [StatusCode::OK, StatusCode::CONFLICT],
        "expected one 200 OK and one 409 Conflict on concurrent double-resume"
    );

    daemon.shutdown().await?;
    let _ = mock_stop.send(());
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

    let dir_mode = std::fs::metadata(&config_dir)?.permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let file_mode = std::fs::metadata(&token_path)?.permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600);

    // Also verify atomic write_private_file replaces contents cleanly with 0600 and no leftover tmp files.
    let settings_path = config_dir.join("settings.json");
    lindm_daemon::auth::write_private_file(&settings_path, b"{\"v\":1}\n")?;
    lindm_daemon::auth::write_private_file(&settings_path, b"{\"v\":2}\n")?;
    assert_eq!(std::fs::read_to_string(&settings_path)?, "{\"v\":2}\n");
    let settings_mode = std::fs::metadata(&settings_path)?.permissions().mode() & 0o777;
    assert_eq!(settings_mode, 0o600);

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
fn legacy_settings_json_defaults_max_concurrent_downloads_and_validates_bounds() -> anyhow::Result<()>
{
    let mut val = serde_json::to_value(Settings::default())?;
    if let Some(general) = val.get_mut("general").and_then(|v| v.as_object_mut()) {
        general.remove("max_concurrent_downloads");
    }
    let parsed: Settings = serde_json::from_value(val)?;
    assert_eq!(parsed.general.max_concurrent_downloads, 3);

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
    let (mock_addr, _recorded, mock_stop) = start_mock_file_server(payload).await?;

    let temp = TempDir::new()?;
    let mut cfg = test_server_config(&temp, 32);
    if let Some(settings) = cfg.initial_settings.as_mut() {
        settings.general.max_concurrent_downloads = 2;
        settings.general.max_connections = 1;
    }
    let daemon = start_server(cfg).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();

    let mut ws_req = format!("ws://{}/api/v1/events", daemon.addr).into_client_request()?;
    ws_req.headers_mut().insert(
        axum::http::header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", daemon.token))?,
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_req).await?;

    let post_dl = |url: String, name: &str| {
        let client = client.clone();
        let base = base.clone();
        let token = daemon.token.clone();
        let filename = Some(name.to_string());
        async move {
            client
                .post(format!("{base}/api/v1/downloads"))
                .bearer_auth(&token)
                .json(&CreateDownloadRequest { url, filename, ..Default::default() })
                .send()
                .await?
                .json::<DownloadItem>()
                .await
        }
    };

    let good_url = format!("http://{mock_addr}/file.bin");
    let d1 = post_dl(good_url.clone(), "q1.bin").await?;
    let d2 = post_dl(good_url.clone(), "q2.bin").await?;
    let d3 = post_dl(good_url.clone(), "q3.bin").await?;
    let d4 = post_dl(good_url.clone(), "q4.bin").await?;
    assert_eq!(d1.status, PersistedStatus::Downloading);
    assert_eq!(d2.status, PersistedStatus::Downloading);
    assert_eq!(d3.status, PersistedStatus::Queued);
    assert_eq!(d4.status, PersistedStatus::Queued);
    assert!(!temp.path().join("tmp").join(format!("{}.part", d3.id)).exists());

    // Pause queued d3 so it leaves the queue; enqueue a dead URL ahead of re-queued d3.
    let d3_paused: DownloadItem = client
        .post(format!("{base}/api/v1/downloads/{}/pause", d3.id))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(d3_paused.status, PersistedStatus::Paused);

    let d_bad = post_dl(format!("http://{mock_addr}/missing.bin"), "bad.bin").await?;
    assert_eq!(d_bad.status, PersistedStatus::Queued);

    // Resuming paused d3 while at capacity re-queues it (and second resume is deduplicated).
    for _ in 0..2 {
        let resp: DownloadItem = client
            .post(format!("{base}/api/v1/downloads/{}/resume", d3.id))
            .bearer_auth(&daemon.token)
            .send()
            .await?
            .json()
            .await?;
        assert_eq!(resp.status, PersistedStatus::Queued);
    }

    // Lowering max_concurrent_downloads live must NOT pause already-running d1/d2.
    let mut settings: Settings = client
        .get(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json()
        .await?;
    settings.general.max_concurrent_downloads = 1;
    let put_lower = client
        .put(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .json(&settings)
        .send()
        .await?;
    assert_eq!(put_lower.status(), StatusCode::OK);
    let listed: Vec<DownloadItem> = client
        .get(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(
        listed.iter().filter(|i| i.status == PersistedStatus::Downloading).count(),
        2
    );

    // Cancel d1 (still at cap=1 because d2 is running), then raise cap=2 + unthrottle to promote FIFO.
    let cancel_resp = client
        .post(format!("{base}/api/v1/downloads/{}/cancel", d1.id))
        .bearer_auth(&daemon.token)
        .send()
        .await?;
    assert_eq!(cancel_resp.status(), StatusCode::OK);

    settings.general.max_concurrent_downloads = 2;
    settings.general.bandwidth_limit_kbps = 0;
    let put_raise = client
        .put(format!("{base}/api/v1/settings"))
        .bearer_auth(&daemon.token)
        .json(&settings)
        .send()
        .await?;
    assert_eq!(put_raise.status(), StatusCode::OK);

    // Wait for d2, d4, d3 to complete and d_bad to fail without stalling d3 behind it.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let items: Vec<DownloadItem> = client
            .get(format!("{base}/api/v1/downloads"))
            .bearer_auth(&daemon.token)
            .send()
            .await?
            .json()
            .await?;
        let status_of = |id: &str| items.iter().find(|i| i.id == id).map(|i| i.status);
        if status_of(&d2.id) == Some(PersistedStatus::Completed)
            && status_of(&d4.id) == Some(PersistedStatus::Completed)
            && status_of(&d3.id) == Some(PersistedStatus::Completed)
            && status_of(&d_bad.id) == Some(PersistedStatus::Failed)
        {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for queue drain: {items:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Drain WS frames and verify queued + failed events were emitted.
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
    let _ = mock_stop.send(());
    Ok(())
}

#[tokio::test]
async fn startup_recovers_queued_rows_in_fifo_order_without_starting_paused() -> anyhow::Result<()>
{
    let payload = make_payload(64 * 1024);
    let (mock_addr, _recorded, mock_stop) = start_mock_file_server(payload).await?;

    let temp = TempDir::new()?;
    let config_dir = temp.path().join("config");
    std::fs::create_dir_all(&config_dir)?;
    let store = CheckpointStore::open(config_dir.join("state.sqlite"))?;

    let mk = |id: &str, name: &str, status: PersistedStatus| PersistedDownload {
        id: id.to_string(),
        url: format!("http://{mock_addr}/file.bin"),
        final_url: format!("http://{mock_addr}/file.bin"),
        filename: name.to_string(),
        dest_path: temp.path().join("downloads").join(name),
        part_path: temp.path().join("tmp").join(format!("{id}.part")),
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
        segments: Vec::new(),
    };
    store.save_download(&mk("dl-paused", "paused.bin", PersistedStatus::Paused))?;
    store.save_download(&mk("dl-q1", "q1.bin", PersistedStatus::Queued))?;
    store.save_download(&mk("dl-q2", "q2.bin", PersistedStatus::Queued))?;
    drop(store);

    let mut cfg = test_server_config(&temp, 0);
    if let Some(settings) = cfg.initial_settings.as_mut() {
        settings.general.max_concurrent_downloads = 1;
    }
    let daemon = start_server(cfg).await?;
    let client = reqwest::Client::new();
    let base = format!("http://{}", daemon.addr);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let items: Vec<DownloadItem> = client
            .get(format!("{base}/api/v1/downloads"))
            .bearer_auth(&daemon.token)
            .send()
            .await?
            .json()
            .await?;
        let status_of = |id: &str| items.iter().find(|i| i.id == id).map(|i| i.status);
        if status_of("dl-q1") == Some(PersistedStatus::Completed)
            && status_of("dl-q2") == Some(PersistedStatus::Completed)
        {
            assert_eq!(status_of("dl-paused"), Some(PersistedStatus::Paused));
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for startup recovery: {items:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    daemon.shutdown().await?;
    let _ = mock_stop.send(());
    Ok(())
}

#[tokio::test]
async fn daemon_rejects_malformed_checksum_before_probing_and_persists_mismatch_last_error()
-> anyhow::Result<()> {
    let payload = make_payload(64 * 1024);
    let (mock_addr, _recorded, mock_stop) = start_mock_file_server(payload).await?;

    let temp = TempDir::new()?;
    let daemon = start_server(test_server_config(&temp, 0)).await?;
    let client = reqwest::Client::new();
    let base = format!("http://{}", daemon.addr);

    // 1. Malformed checksum fails with 400 Bad Request before probing (unreachable port 1).
    let bad_resp = client
        .post(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .json(&CreateDownloadRequest {
            url: "http://127.0.0.1:1/never-probed.bin".to_string(),
            checksum: Some("sha256:not-valid-hex".to_string()),
            ..Default::default()
        })
        .send()
        .await?;
    assert_eq!(bad_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    // 2. Mismatched SHA-256 fails, keeps dest_path absent, and exposes last_error via REST.
    let created: DownloadItem = client
        .post(format!("{base}/api/v1/downloads"))
        .bearer_auth(&daemon.token)
        .json(&CreateDownloadRequest {
            url: format!("http://{mock_addr}/file.bin"),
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
        let items: Vec<DownloadItem> = client
            .get(format!("{base}/api/v1/downloads"))
            .bearer_auth(&daemon.token)
            .send()
            .await?
            .json()
            .await?;
        if let Some(item) = items.into_iter().find(|i| i.id == created.id) {
            if item.status == PersistedStatus::Failed {
                assert!(!item.dest_path.exists());
                assert!(
                    item.last_error.as_deref().is_some_and(|e| e.contains("checksum mismatch")),
                    "expected checksum mismatch last_error, got {:?}",
                    item.last_error
                );
                break;
            }
        }
        assert!(Instant::now() < deadline, "timed out waiting for checksum failure");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    daemon.shutdown().await?;
    let _ = mock_stop.send(());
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

    let seed = |store: &CheckpointStore, id: &str, status: PersistedStatus, dest: std::path::PathBuf| {
        store.save_download(&PersistedDownload {
            id: id.to_string(),
            url: format!("https://example.com/{id}.bin"),
            final_url: format!("https://example.com/{id}.bin"),
            filename: format!("{id}.bin"),
            dest_path: dest,
            part_path: tmp_dir.join(format!("{id}.part")),
            total_size: Some(12),
            etag: None,
            last_modified: None,
            accept_ranges: true,
            status,
            segments: vec![],
            category: None,
            referer: None,
            user_agent: None,
            cookies: None,
            expected_checksum: None,
            last_error: None,
        })
    };

    let f_empty = dl_dir.join("empty-body.bin");
    let f_false = dl_dir.join("false-flag.bin");
    let f_true = dl_dir.join("delete-me.bin");
    let f_missing = dl_dir.join("already-gone.bin");
    let f_sym_target = dl_dir.join("target.bin");
    let f_symlink = dl_dir.join("link.bin");
    let f_paused = dl_dir.join("paused-external.bin");
    for p in [&f_empty, &f_false, &f_true, &f_sym_target, &f_paused] {
        std::fs::write(p, b"sample-bytes")?;
    }
    std::os::unix::fs::symlink(&f_sym_target, &f_symlink)?;

    {
        let store = CheckpointStore::open(config_dir.join("state.sqlite"))?;
        seed(&store, "dl-empty", PersistedStatus::Completed, f_empty.clone())?;
        seed(&store, "dl-false", PersistedStatus::Completed, f_false.clone())?;
        seed(&store, "dl-true", PersistedStatus::Completed, f_true.clone())?;
        seed(&store, "dl-missing", PersistedStatus::Completed, f_missing.clone())?;
        seed(&store, "dl-symlink", PersistedStatus::Completed, f_symlink.clone())?;
        seed(&store, "dl-paused", PersistedStatus::Paused, f_paused.clone())?;
    }

    let daemon = start_server(cfg).await?;
    let base = format!("http://{}", daemon.addr);
    let client = reqwest::Client::new();

    // 1. Empty body keeps completed file (backward compatibility).
    let r: CancelResponse = client
        .post(format!("{base}/api/v1/downloads/dl-empty/cancel"))
        .bearer_auth(&daemon.token)
        .send()
        .await?
        .json()
        .await?;
    assert!(!r.deleted_from_disk);
    assert!(f_empty.exists());

    // 2. {"delete_file": false} keeps completed file.
    let r: CancelResponse = client
        .post(format!("{base}/api/v1/downloads/dl-false/cancel"))
        .bearer_auth(&daemon.token)
        .json(&lindm_core::api::CancelDownloadRequest { delete_file: false })
        .send()
        .await?
        .json()
        .await?;
    assert!(!r.deleted_from_disk);
    assert!(f_false.exists());

    // 3. {"delete_file": true} unlinks completed regular file.
    let r: CancelResponse = client
        .post(format!("{base}/api/v1/downloads/dl-true/cancel"))
        .bearer_auth(&daemon.token)
        .json(&lindm_core::api::CancelDownloadRequest { delete_file: true })
        .send()
        .await?
        .json()
        .await?;
    assert!(r.deleted_from_disk);
    assert!(!f_true.exists());

    // 4. Already-missing file is non-fatal (deleted_from_disk: false).
    let resp = client
        .post(format!("{base}/api/v1/downloads/dl-missing/cancel"))
        .bearer_auth(&daemon.token)
        .json(&lindm_core::api::CancelDownloadRequest { delete_file: true })
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    let r: CancelResponse = resp.json().await?;
    assert!(!r.deleted_from_disk);

    // 5. Symlink is never unlinked (and target stays intact).
    let r: CancelResponse = client
        .post(format!("{base}/api/v1/downloads/dl-symlink/cancel"))
        .bearer_auth(&daemon.token)
        .json(&lindm_core::api::CancelDownloadRequest { delete_file: true })
        .send()
        .await?
        .json()
        .await?;
    assert!(!r.deleted_from_disk);
    assert!(std::fs::symlink_metadata(&f_symlink)?.file_type().is_symlink());
    assert!(f_sym_target.exists());

    // 6. Paused download never unlinks an external file at dest_path.
    let r: CancelResponse = client
        .post(format!("{base}/api/v1/downloads/dl-paused/cancel"))
        .bearer_auth(&daemon.token)
        .json(&lindm_core::api::CancelDownloadRequest { delete_file: true })
        .send()
        .await?
        .json()
        .await?;
    assert!(!r.deleted_from_disk);
    assert!(f_paused.exists());

    daemon.shutdown().await?;
    Ok(())
}
