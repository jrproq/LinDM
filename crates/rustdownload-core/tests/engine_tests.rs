use std::collections::BTreeMap;
use std::net::SocketAddr;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{
    ACCEPT_RANGES, AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, COOKIE, ETAG,
    IF_RANGE, LAST_MODIFIED, LOCATION, RANGE, REFERER, RETRY_AFTER,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use rustdownload_core::{
    probe_url, CheckpointStore, CompletedDownload, CoreError, DownloadEngine, DownloadOutcome,
    DownloadTaskSpec, PersistedStatus, ProbeOptions, Settings, SpawnMode, BYTES_PER_KB,
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch, Notify};

const PAYLOAD_SIZE: usize = 10 * 1024 * 1024;
const TEST_ETAG: &str = "\"rustdownload-test-10mb-v1\"";
const TEST_LAST_MODIFIED: &str = "Wed, 21 Oct 2015 07:28:00 GMT";
const TEST_FILENAME: &str = "deterministic-10mb.bin";
const TEST_CONTENT_DISPOSITION: &str = "attachment; filename=\"deterministic-10mb.bin\"";

#[derive(Default)]
struct ServerMetrics {
    range_requests: AtomicUsize,
    if_range_headers_seen: AtomicUsize,
    range_bytes_served: AtomicU64,
    no_range_get_requests: AtomicUsize,
    no_range_in_flight: AtomicUsize,
    no_range_max_in_flight: AtomicUsize,
    skewed_stolen: AtomicBool,
    skewed_notify: Notify,
}

#[derive(Clone)]
struct ServerState {
    payload: Bytes,
    metrics: Arc<ServerMetrics>,
}

fn generate_deterministic_payload(size: usize) -> Bytes {
    let mut data = vec![0u8; size];
    let mut state: u64 = 0x5EED_CAFE_1234_ABCD;
    for chunk in data.chunks_mut(8) {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let word = state.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes();
        for (dst, src) in chunk.iter_mut().zip(word.iter()) {
            *dst = *src;
        }
    }
    Bytes::from(data)
}

fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let data = std::fs::read(path)?;
    Ok(sha256_bytes(&data))
}

fn insert_header(headers: &mut HeaderMap, name: axum::http::HeaderName, value: &str) {
    if let Ok(val) = HeaderValue::from_str(value) {
        headers.insert(name, val);
    }
}

fn parse_single_range(header: &str, total: usize) -> Option<(usize, usize)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    let (start_str, end_str) = spec.split_once('-')?;
    let start: usize = start_str.trim().parse().ok()?;
    let end: usize = if end_str.trim().is_empty() {
        total.saturating_sub(1)
    } else {
        end_str.trim().parse().ok()?
    };
    if start >= total || start > end {
        return None;
    }
    Some((start, end.min(total - 1)))
}

async fn head_payload(State(state): State<ServerState>) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    insert_header(headers, CONTENT_LENGTH, &state.payload.len().to_string());
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(ETAG, HeaderValue::from_static(TEST_ETAG));
    headers.insert(LAST_MODIFIED, HeaderValue::from_static(TEST_LAST_MODIFIED));
    headers.insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_static(TEST_CONTENT_DISPOSITION),
    );
    resp
}

async fn get_payload(State(state): State<ServerState>, req_headers: HeaderMap) -> Response {
    let total = state.payload.len();
    let if_range_valid = match req_headers.get(IF_RANGE).and_then(|v| v.to_str().ok()) {
        Some(val) => {
            state
                .metrics
                .if_range_headers_seen
                .fetch_add(1, Ordering::Relaxed);
            val.trim() == TEST_ETAG || val.trim() == TEST_LAST_MODIFIED
        }
        None => true,
    };

    if if_range_valid {
        if let Some(range_val) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) {
            if let Some((start, end)) = parse_single_range(range_val, total) {
                state.metrics.range_requests.fetch_add(1, Ordering::Relaxed);
                let slice = state.payload.slice(start..=end);
                let slice_len = slice.len();
                state
                    .metrics
                    .range_bytes_served
                    .fetch_add(slice_len as u64, Ordering::Relaxed);

                let mut resp = Response::new(Body::from(slice));
                *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
                let headers = resp.headers_mut();
                insert_header(headers, CONTENT_LENGTH, &slice_len.to_string());
                insert_header(
                    headers,
                    CONTENT_RANGE,
                    &format!("bytes {start}-{end}/{total}"),
                );
                headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                headers.insert(ETAG, HeaderValue::from_static(TEST_ETAG));
                headers.insert(LAST_MODIFIED, HeaderValue::from_static(TEST_LAST_MODIFIED));
                headers.insert(
                    CONTENT_DISPOSITION,
                    HeaderValue::from_static(TEST_CONTENT_DISPOSITION),
                );
                return resp;
            }
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        }
    }

    let mut resp = Response::new(Body::from(state.payload.clone()));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    insert_header(headers, CONTENT_LENGTH, &total.to_string());
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(ETAG, HeaderValue::from_static(TEST_ETAG));
    headers.insert(LAST_MODIFIED, HeaderValue::from_static(TEST_LAST_MODIFIED));
    headers.insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_static(TEST_CONTENT_DISPOSITION),
    );
    resp
}

async fn head_no_ranges(State(state): State<ServerState>) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    insert_header(headers, CONTENT_LENGTH, &state.payload.len().to_string());
    headers.insert(ETAG, HeaderValue::from_static(TEST_ETAG));
    headers.insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"single-conn.bin\""),
    );

    resp
}

async fn get_no_ranges(State(state): State<ServerState>) -> Response {
    state
        .metrics
        .no_range_get_requests
        .fetch_add(1, Ordering::Relaxed);
    let current = state
        .metrics
        .no_range_in_flight
        .fetch_add(1, Ordering::SeqCst)
        + 1;
    state
        .metrics
        .no_range_max_in_flight
        .fetch_max(current, Ordering::SeqCst);

    let payload = state.payload.clone();
    let total = payload.len();
    state
        .metrics
        .no_range_in_flight
        .fetch_sub(1, Ordering::SeqCst);

    let mut resp = Response::new(Body::from(payload));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    insert_header(headers, CONTENT_LENGTH, &total.to_string());
    headers.insert(ETAG, HeaderValue::from_static(TEST_ETAG));
    headers.insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"single-conn.bin\""),
    );

    resp
}

async fn head_method_not_allowed() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn get_skewed_payload(State(state): State<ServerState>, req_headers: HeaderMap) -> Response {
    let total = state.payload.len();
    if let Some(range_val) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) {
        if let Some((start, end)) = parse_single_range(range_val, total) {
            if start == 0 && end > 0 {
                let notified = state.metrics.skewed_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if !state.metrics.skewed_stolen.load(Ordering::Acquire) {
                    let _ = tokio::time::timeout(Duration::from_secs(5), notified).await;
                }
            } else if start > 0 && start < total / 4 {
                state.metrics.skewed_stolen.store(true, Ordering::Release);
                state.metrics.skewed_notify.notify_waiters();
            }
        }
    }
    get_payload(State(state), req_headers).await
}

fn build_router(state: ServerState) -> Router {
    Router::new()
        .route("/payload.bin", get(get_payload).head(head_payload))
        .route("/no-ranges.bin", get(get_no_ranges).head(head_no_ranges))
        .route(
            "/no-head.bin",
            get(get_payload).head(head_method_not_allowed),
        )
        .route("/skewed.bin", get(get_skewed_payload).head(head_payload))
        .with_state(state)
}

async fn spawn_router(app: Router) -> std::io::Result<(SocketAddr, oneshot::Sender<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await;
    });
    Ok((addr, shutdown_tx))
}

fn head_response(
    len: usize,
    accept_ranges: Option<&'static str>,
    etag: Option<&'static str>,
) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::OK;
    insert_header(resp.headers_mut(), CONTENT_LENGTH, &len.to_string());
    if let Some(ar) = accept_ranges {
        resp.headers_mut()
            .insert(ACCEPT_RANGES, HeaderValue::from_static(ar));
    }
    if let Some(et) = etag {
        resp.headers_mut()
            .insert(ETAG, HeaderValue::from_static(et));
    }
    resp
}

fn status_with_retry_after(status: StatusCode, retry_after: &'static str) -> Response {
    let mut resp = status.into_response();
    resp.headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from_static(retry_after));
    resp
}

fn expect_completed(outcome: DownloadOutcome) -> CompletedDownload {
    match outcome {
        DownloadOutcome::Completed(c) => c,
        DownloadOutcome::Paused(p) => panic!("expected completion, got paused: {p:?}"),
    }
}

async fn spawn_test_server(
    payload: Bytes,
) -> std::io::Result<(SocketAddr, Arc<ServerMetrics>, oneshot::Sender<()>)> {
    let metrics = Arc::new(ServerMetrics::default());
    let state = ServerState {
        payload,
        metrics: metrics.clone(),
    };
    let (addr, shutdown_tx) = spawn_router(build_router(state)).await?;
    Ok((addr, metrics, shutdown_tx))
}

fn make_settings(temp: &TempDir, max_connections: u8, bandwidth_limit_kbps: u64) -> Settings {
    let mut settings = Settings::default();
    settings.general.max_connections = max_connections;
    settings.general.bandwidth_limit_kbps = bandwidth_limit_kbps;
    settings.general.download_dir = temp.path().join("downloads");
    settings.general.temp_dir = temp.path().join("tmp");
    settings
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eight_connection_segmented_download_matches_sha256() {
    let payload = generate_deterministic_payload(PAYLOAD_SIZE);
    let expected_sha = sha256_bytes(&payload);
    let (addr, metrics, shutdown) = spawn_test_server(payload).await.unwrap();

    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 8, 0);
    let db_path = temp.path().join("state.sqlite");
    let engine = DownloadEngine::new(settings.clone(), &db_path).unwrap();

    let url = format!("http://{addr}/payload.bin");
    let outcome = engine
        .download(DownloadTaskSpec {
            url,
            ..Default::default()
        })
        .await
        .unwrap();

    let completed = expect_completed(outcome);

    assert!(completed.segmented, "expected segmented download");
    assert_eq!(completed.total_bytes, PAYLOAD_SIZE as u64);
    assert_eq!(
        completed.final_path.file_name().and_then(|n| n.to_str()),
        Some(TEST_FILENAME)
    );
    assert!(
        metrics.range_requests.load(Ordering::Relaxed) >= 8,
        "expected at least 8 ranged HTTP requests, got {}",
        metrics.range_requests.load(Ordering::Relaxed)
    );
    assert!(
        metrics.if_range_headers_seen.load(Ordering::Relaxed) >= 8,
        "expected If-Range headers on ranged requests"
    );

    let actual_sha = sha256_file(&completed.final_path).unwrap();
    assert_eq!(actual_sha, expected_sha);

    let part_path = settings
        .general
        .temp_dir
        .join(format!("{}.part", completed.download_id));
    assert!(
        !part_path.exists(),
        ".part file should be removed after finalize"
    );

    let _ = shutdown.send(());
}

#[test]
fn pause_at_40_percent_drop_runtime_resume_from_sqlite_matches_sha256() {
    let payload = generate_deterministic_payload(PAYLOAD_SIZE);
    let expected_sha = sha256_bytes(&payload);

    let (addr_tx, addr_rx) = std::sync::mpsc::channel();
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let server_metrics = Arc::new(ServerMetrics::default());
    let server_metrics_clone = server_metrics.clone();

    let server_thread = std::thread::spawn(move || {
        let server_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        server_rt.block_on(async move {
            let state = ServerState {
                payload,
                metrics: server_metrics_clone,
            };
            let app = build_router(state);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            addr_tx.send(addr).unwrap();

            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stop_rx.await;
                })
                .await;
        });
    });

    let addr = addr_rx.recv().unwrap();
    let url = format!("http://{addr}/payload.bin");

    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("checkpoints.sqlite");
    let target_pause_bytes = (PAYLOAD_SIZE as u64 * 40) / 100;

    let (download_id, bytes_before_pause, bytes_served_before_pause) = {
        let runtime1 = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();

        let result = runtime1.block_on(async {
            let settings = make_settings(&temp, 8, 4096);
            let engine = DownloadEngine::new(settings, &db_path).unwrap();

            let (handle, join_handle) = engine
                .start_download(DownloadTaskSpec {
                    url: url.clone(),
                    ..Default::default()
                })
                .await
                .unwrap();

            let mut progress_rx = handle.subscribe_progress();
            while progress_rx.borrow().downloaded_bytes < target_pause_bytes {
                if progress_rx.changed().await.is_err() {
                    break;
                }
            }

            handle.pause();
            let outcome = join_handle.await.unwrap().unwrap();
            let paused = match outcome {
                DownloadOutcome::Paused(p) => p,
                DownloadOutcome::Completed(c) => {
                    panic!("expected download to pause at ~40%, but it completed: {c:?}")
                }
            };

            let served = server_metrics.range_bytes_served.load(Ordering::Relaxed);
            (
                handle.download_id().to_string(),
                paused.downloaded_bytes,
                served,
            )
        });

        drop(runtime1);
        result
    };

    assert!(
        bytes_before_pause >= (PAYLOAD_SIZE as u64 * 35) / 100
            && bytes_before_pause < (PAYLOAD_SIZE as u64 * 85) / 100,
        "expected pause near ~40%, got {bytes_before_pause} / {PAYLOAD_SIZE} bytes"
    );

    {
        let store = CheckpointStore::open(&db_path).unwrap();
        let persisted = store.load_download(&download_id).unwrap();
        assert_eq!(persisted.status, PersistedStatus::Paused);
        assert_eq!(persisted.etag.as_deref(), Some(TEST_ETAG));
        assert_eq!(persisted.total_size, Some(PAYLOAD_SIZE as u64));
        let persisted_written: u64 = persisted
            .segments
            .iter()
            .map(|s| s.written_byte.saturating_sub(s.start_byte))
            .sum();
        assert_eq!(persisted_written, bytes_before_pause);
        assert!(persisted.part_path.exists());
    }

    let completed = {
        let runtime2 = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();

        let done = runtime2.block_on(async {
            let settings = make_settings(&temp, 8, 0);
            let engine = DownloadEngine::new(settings, &db_path).unwrap();
            expect_completed(engine.resume(&download_id).await.unwrap())
        });

        drop(runtime2);
        done
    };

    assert_eq!(completed.total_bytes, PAYLOAD_SIZE as u64);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);

    let total_served_after_resume = server_metrics.range_bytes_served.load(Ordering::Relaxed);
    let resume_served = total_served_after_resume.saturating_sub(bytes_served_before_pause);
    assert!(
        resume_served < PAYLOAD_SIZE as u64,
        "expected resume to request only remaining bytes, but served {resume_served} bytes"
    );
    assert!(
        server_metrics.if_range_headers_seen.load(Ordering::Relaxed) >= 8,
        "expected If-Range headers on resumed range requests"
    );

    let store = CheckpointStore::open(&db_path).unwrap();
    let final_record = store.load_download(&download_id).unwrap();
    assert_eq!(final_record.status, PersistedStatus::Completed);

    let _ = stop_tx.send(());
    let _ = server_thread.join();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bandwidth_throttling_500_kbps_within_15_percent() {
    let payload = generate_deterministic_payload(PAYLOAD_SIZE);
    let expected_sha = sha256_bytes(&payload);
    let (addr, _metrics, shutdown) = spawn_test_server(payload).await.unwrap();

    let target_kbps: u64 = 500;
    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 8, target_kbps);
    let db_path = temp.path().join("throttle.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();

    let url = format!("http://{addr}/payload.bin");
    let start = Instant::now();
    let outcome = engine
        .download(DownloadTaskSpec {
            url,
            ..Default::default()
        })
        .await
        .unwrap();
    let elapsed = start.elapsed();

    let completed = expect_completed(outcome);

    assert_eq!(completed.total_bytes, PAYLOAD_SIZE as u64);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);

    let actual_kbps = (completed.total_bytes as f64 / BYTES_PER_KB as f64) / elapsed.as_secs_f64();
    let min_kbps = (target_kbps as f64) * 0.85;
    let max_kbps = (target_kbps as f64) * 1.15;

    assert!(
        actual_kbps >= min_kbps && actual_kbps <= max_kbps,
        "expected throttled rate within +/-15% of {target_kbps} KB/s ({min_kbps:.1}..={max_kbps:.1} KB/s), got {actual_kbps:.1} KB/s over {:.2}s",
        elapsed.as_secs_f64()
    );

    let _ = shutdown.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fallback_to_single_connection_when_accept_ranges_omitted() {
    let payload = generate_deterministic_payload(PAYLOAD_SIZE);
    let expected_sha = sha256_bytes(&payload);
    let (addr, metrics, shutdown) = spawn_test_server(payload).await.unwrap();

    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 8, 0);
    let db_path = temp.path().join("fallback.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();

    let url = format!("http://{addr}/no-ranges.bin");
    let outcome = engine
        .download(DownloadTaskSpec {
            url,
            ..Default::default()
        })
        .await
        .unwrap();

    let completed = expect_completed(outcome);

    assert!(!completed.segmented, "expected single-connection fallback");
    assert_eq!(completed.peak_connections, 1);
    assert_eq!(completed.total_bytes, PAYLOAD_SIZE as u64);
    assert_eq!(metrics.no_range_get_requests.load(Ordering::Relaxed), 1);
    assert_eq!(metrics.no_range_max_in_flight.load(Ordering::Relaxed), 1);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);

    let _ = shutdown.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probe_falls_back_to_get_range_and_one_by_one_spawn_matches_sha256() {
    let payload = generate_deterministic_payload(PAYLOAD_SIZE);
    let expected_sha = sha256_bytes(&payload);
    let (addr, _metrics, shutdown) = spawn_test_server(payload).await.unwrap();

    let temp = TempDir::new().unwrap();
    let mut settings = make_settings(&temp, 8, 0);
    settings.general.spawn_mode = SpawnMode::OneByOne;

    let url = format!("http://{addr}/no-head.bin");

    let probe = probe_url(&url, &settings, &ProbeOptions::default())
        .await
        .unwrap();
    assert!(probe.accept_ranges);
    assert_eq!(probe.content_length, Some(PAYLOAD_SIZE as u64));
    assert_eq!(probe.etag.as_deref(), Some(TEST_ETAG));
    assert_eq!(probe.last_modified.as_deref(), Some(TEST_LAST_MODIFIED));
    assert_eq!(probe.filename.as_deref(), Some(TEST_FILENAME));

    let db_path = temp.path().join("one_by_one.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();
    let outcome = engine
        .download(DownloadTaskSpec {
            url,
            ..Default::default()
        })
        .await
        .unwrap();

    let completed = expect_completed(outcome);

    assert!(completed.segmented);
    assert_eq!(completed.total_bytes, PAYLOAD_SIZE as u64);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);

    let _ = shutdown.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dynamic_work_stealing_splits_slow_segment_and_matches_sha256() {
    let payload = generate_deterministic_payload(PAYLOAD_SIZE);
    let expected_sha = sha256_bytes(&payload);
    let (addr, _metrics, shutdown) = spawn_test_server(payload).await.unwrap();

    let temp = TempDir::new().unwrap();

    let settings = make_settings(&temp, 4, 0);
    let db_path = temp.path().join("steal.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();

    let url = format!("http://{addr}/skewed.bin");
    let outcome = engine
        .download(DownloadTaskSpec {
            url,
            ..Default::default()
        })
        .await
        .unwrap();

    let completed = expect_completed(outcome);

    assert!(
        completed.work_steals > 0,
        "expected dynamic work-stealing to split slow segment, got 0 steals"
    );
    assert_eq!(completed.total_bytes, PAYLOAD_SIZE as u64);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);

    let _ = shutdown.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_origin_redirect_strips_cookies_and_authorization_and_dedups_headers() {
    #[derive(Default)]
    struct SeenHeaders {
        cookies: Vec<String>,
        referers: Vec<String>,
        authorizations: Vec<String>,
        custom_api_keys: Vec<String>,
    }

    let payload = generate_deterministic_payload(1024 * 1024);
    let expected_sha = sha256_bytes(&payload);

    let origin_seen = Arc::new(Mutex::new(SeenHeaders::default()));
    let cdn_seen = Arc::new(Mutex::new(SeenHeaders::default()));

    let cdn_payload = payload.clone();
    let cdn_seen_clone = cdn_seen.clone();
    let cdn_head_seen = cdn_seen.clone();
    let cdn_head_len = payload.len();
    let cdn_app = Router::new().route(
        "/cdn.bin",
        get(move |req_headers: HeaderMap| {
            let cdn_payload = cdn_payload.clone();
            let cdn_seen_clone = cdn_seen_clone.clone();
            async move {
                {
                    let mut guard = cdn_seen_clone.lock().unwrap_or_else(|p| p.into_inner());
                    for v in req_headers.get_all(COOKIE) {
                        if let Ok(s) = v.to_str() {
                            guard.cookies.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all(AUTHORIZATION) {
                        if let Ok(s) = v.to_str() {
                            guard.authorizations.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all(REFERER) {
                        if let Ok(s) = v.to_str() {
                            guard.referers.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all("x-api-key") {
                        if let Ok(s) = v.to_str() {
                            guard.custom_api_keys.push(s.to_string());
                        }
                    }
                }
                let total = cdn_payload.len();
                if let Some(raw_range) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) {
                    if let Some((start, end)) = parse_single_range(raw_range, total) {
                        let slice = cdn_payload.slice(start..=end);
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
                        headers.insert(ETAG, HeaderValue::from_static("\"cdn-v1\""));
                        return resp;
                    }
                }
                let mut resp = Response::new(Body::from(cdn_payload));
                *resp.status_mut() = StatusCode::OK;
                insert_header(resp.headers_mut(), CONTENT_LENGTH, &total.to_string());
                resp.headers_mut()
                    .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                resp.headers_mut()
                    .insert(ETAG, HeaderValue::from_static("\"cdn-v1\""));
                resp
            }
        })
        .head(move |req_headers: HeaderMap| {
            let cdn_head_seen = cdn_head_seen.clone();
            async move {
                {
                    let mut guard = cdn_head_seen.lock().unwrap_or_else(|p| p.into_inner());
                    for v in req_headers.get_all(COOKIE) {
                        if let Ok(s) = v.to_str() {
                            guard.cookies.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all(AUTHORIZATION) {
                        if let Ok(s) = v.to_str() {
                            guard.authorizations.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all(REFERER) {
                        if let Ok(s) = v.to_str() {
                            guard.referers.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all("x-api-key") {
                        if let Ok(s) = v.to_str() {
                            guard.custom_api_keys.push(s.to_string());
                        }
                    }
                }
                head_response(cdn_head_len, Some("bytes"), Some("\"cdn-v1\""))
            }
        }),
    );

    let (cdn_addr, cdn_stop_tx) = spawn_router(cdn_app).await.unwrap();

    let redirect_target = format!("http://{cdn_addr}/cdn.bin");
    let origin_seen_head = origin_seen.clone();
    let target_head = redirect_target.clone();
    let origin_app = Router::new().route(
        "/redirect.bin",
        get(move || {
            let redirect_target = redirect_target.clone();
            async move {
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::FOUND;
                insert_header(resp.headers_mut(), LOCATION, &redirect_target);
                resp
            }
        })
        .head(move |req_headers: HeaderMap| {
            let origin_seen_head = origin_seen_head.clone();
            let target_head = target_head.clone();
            async move {
                {
                    let mut guard = origin_seen_head.lock().unwrap_or_else(|p| p.into_inner());
                    for v in req_headers.get_all(COOKIE) {
                        if let Ok(s) = v.to_str() {
                            guard.cookies.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all(REFERER) {
                        if let Ok(s) = v.to_str() {
                            guard.referers.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all(AUTHORIZATION) {
                        if let Ok(s) = v.to_str() {
                            guard.authorizations.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all("x-api-key") {
                        if let Ok(s) = v.to_str() {
                            guard.custom_api_keys.push(s.to_string());
                        }
                    }
                }
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::FOUND;
                insert_header(resp.headers_mut(), LOCATION, &target_head);
                resp
            }
        }),
    );

    let (origin_addr, origin_stop_tx) = spawn_router(origin_app).await.unwrap();

    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 4, 0);
    let db_path = temp.path().join("redirect.sqlite");
    let engine = DownloadEngine::new(settings.clone(), &db_path).unwrap();

    let mut headers = BTreeMap::new();
    headers.insert("Cookie".to_string(), "dup=should_be_stripped".to_string());
    headers.insert(
        "Referer".to_string(),
        "https://dup.example/should_be_stripped".to_string(),
    );
    headers.insert(
        "Authorization".to_string(),
        "Bearer origin-secret".to_string(),
    );
    headers.insert("X-Api-Key".to_string(), "secret-api-key".to_string());

    let origin_referer = format!("http://{origin_addr}/page?secret=1");
    let outcome = engine
        .download(DownloadTaskSpec {
            url: format!("http://{origin_addr}/redirect.bin"),
            cookies: Some("session=real_cookie".to_string()),
            referer: Some(origin_referer.clone()),
            headers,
            ..Default::default()
        })
        .await
        .unwrap();

    let completed = expect_completed(outcome);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);

    #[cfg(unix)]
    {
        let temp_mode = std::fs::metadata(&settings.general.temp_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(temp_mode, 0o700);
    }

    {
        let origin = origin_seen.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(origin.cookies, vec!["session=real_cookie".to_string()]);
        assert_eq!(origin.referers, vec![origin_referer]);
        assert_eq!(
            origin.authorizations,
            vec!["Bearer origin-secret".to_string()]
        );
    }

    {
        let cdn = cdn_seen.lock().unwrap_or_else(|p| p.into_inner());
        assert!(
            cdn.cookies.is_empty(),
            "cross-origin redirect leaked Cookie: {:?}",
            cdn.cookies
        );
        assert!(
            cdn.authorizations.is_empty(),
            "cross-origin redirect leaked Authorization: {:?}",
            cdn.authorizations
        );
        assert!(
            cdn.custom_api_keys.is_empty(),
            "cross-origin redirect leaked custom header: {:?}",
            cdn.custom_api_keys
        );
        assert!(
            !cdn.referers.is_empty()
                && cdn
                    .referers
                    .iter()
                    .all(|r| r == &format!("http://{origin_addr}/")),
            "expected origin-only Referer on cross-origin CDN, got {:?}",
            cdn.referers
        );
    }

    let _ = origin_stop_tx.send(());
    let _ = cdn_stop_tx.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unique_filename_collision_avoidance_disk_sqlite_and_finalize() {
    let payload = generate_deterministic_payload(512 * 1024);
    let expected_sha = sha256_bytes(&payload);
    let (addr, _metrics, shutdown) = spawn_test_server(payload).await.unwrap();

    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 2, 0);
    let db_path = temp.path().join("collisions.sqlite");
    let engine = DownloadEngine::new(settings.clone(), &db_path).unwrap();

    std::fs::create_dir_all(&settings.general.download_dir).unwrap();
    let existing_disk = settings.general.download_dir.join("report.bin");
    std::fs::write(&existing_disk, b"existing-disk-file").unwrap();

    let slow_settings = make_settings(&temp, 2, 128);
    let slow_engine = DownloadEngine::new(slow_settings, &db_path).unwrap();
    let (handle1, join1) = slow_engine
        .start_download(DownloadTaskSpec {
            url: format!("http://{addr}/payload.bin"),
            filename: Some("report.bin".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    handle1.pause();
    let _ = join1.await.unwrap().unwrap();

    let paused_rec = engine.store().load_download(handle1.download_id()).unwrap();
    assert_eq!(paused_rec.filename, "report (1).bin");
    assert_eq!(
        paused_rec.dest_path,
        settings.general.download_dir.join("report (1).bin")
    );

    #[cfg(unix)]
    {
        let part_mode = std::fs::metadata(&paused_rec.part_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(part_mode, 0o600);
    }

    let outcome2 = engine
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/payload.bin"),
            filename: Some("report.bin".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let completed2 = expect_completed(outcome2);
    assert_eq!(
        completed2.final_path,
        settings.general.download_dir.join("report (2).bin")
    );
    assert_eq!(sha256_file(&completed2.final_path).unwrap(), expected_sha);

    let external_path = settings.general.download_dir.join("report (1).bin");
    std::fs::write(&external_path, b"external-created-while-paused").unwrap();

    let resumed = engine.resume(handle1.download_id()).await.unwrap();
    let completed1 = expect_completed(resumed);

    assert_eq!(
        std::fs::read(&existing_disk).unwrap(),
        b"existing-disk-file"
    );
    assert_eq!(
        std::fs::read(&external_path).unwrap(),
        b"external-created-while-paused"
    );
    assert_ne!(completed1.final_path, external_path);
    assert_eq!(sha256_file(&completed1.final_path).unwrap(), expected_sha);

    let updated_rec = engine.store().load_download(handle1.download_id()).unwrap();
    assert_eq!(updated_rec.dest_path, completed1.final_path);

    let _ = shutdown.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn content_range_mismatch_rejected_and_aborts_sibling_workers_fast() {
    let total_size: usize = 2 * 1024 * 1024;
    let app = Router::new().route(
        "/bad-range.bin",
        get(move |req_headers: HeaderMap| async move {
            if let Some(raw_range) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) {
                if let Some((start, end)) = parse_single_range(raw_range, total_size) {
                    if start == 0 {
                        let mut resp = Response::new(Body::from(vec![0u8; end - start + 1]));
                        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
                        insert_header(
                            resp.headers_mut(),
                            CONTENT_RANGE,
                            &format!("bytes 123-{end}/{total_size}"),
                        );
                        resp.headers_mut()
                            .insert(ETAG, HeaderValue::from_static("\"bad-range-v1\""));
                        return resp;
                    }

                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            }
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        })
        .head(move || async move {
            head_response(total_size, Some("bytes"), Some("\"bad-range-v1\""))
        }),
    );

    let (addr, stop_tx) = spawn_router(app).await.unwrap();

    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 4, 0);
    let db_path = temp.path().join("bad_range.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();

    let started = Instant::now();
    let res = engine
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/bad-range.bin"),
            ..Default::default()
        })
        .await;
    let elapsed = started.elapsed();

    match res {
        Err(CoreError::InvalidState(msg)) => {
            assert!(
                msg.contains("Content-Range"),
                "expected Content-Range error, got: {msg}"
            );
        }
        other => panic!("expected InvalidState Content-Range error, got: {other:?}"),
    }
    assert!(
        elapsed < Duration::from_secs(3),
        "expected sibling workers to abort immediately, took {elapsed:?}"
    );

    let _ = stop_tx.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_rejects_disappearing_etag_changed_last_modified_and_refreshes_redirect() {
    #[derive(Clone)]
    struct MutatingState {
        payload: Bytes,
        drop_etag: Arc<AtomicBool>,
        change_lm: Arc<AtomicBool>,
        disable_ranges: Arc<AtomicBool>,
        use_v2_redirect: Arc<AtomicBool>,
        pause_gate: Arc<Notify>,
    }

    let payload = generate_deterministic_payload(1024 * 1024);
    let expected_sha = sha256_bytes(&payload);
    let state = MutatingState {
        payload: payload.clone(),
        drop_etag: Arc::new(AtomicBool::new(false)),
        change_lm: Arc::new(AtomicBool::new(false)),
        disable_ranges: Arc::new(AtomicBool::new(false)),
        use_v2_redirect: Arc::new(AtomicBool::new(false)),
        pause_gate: Arc::new(Notify::new()),
    };

    let serve_blob = |st: MutatingState, req_headers: HeaderMap, is_head: bool| {
        let total = st.payload.len();
        let ranges_ok = !st.disable_ranges.load(Ordering::SeqCst);
        let etag_val = if st.drop_etag.load(Ordering::SeqCst) {
            None
        } else {
            Some("\"stable-etag\"")
        };
        let lm_val = if st.change_lm.load(Ordering::SeqCst) {
            "Thu, 22 Oct 2015 07:28:00 GMT"
        } else {
            TEST_LAST_MODIFIED
        };

        let mut resp = if is_head {
            Response::new(Body::empty())
        } else if ranges_ok {
            if let Some(raw_range) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) {
                if let Some((start, end)) = parse_single_range(raw_range, total) {
                    let slice = st.payload.slice(start..=end);
                    let mut r = Response::new(Body::from(slice.clone()));
                    *r.status_mut() = StatusCode::PARTIAL_CONTENT;
                    insert_header(r.headers_mut(), CONTENT_LENGTH, &slice.len().to_string());
                    insert_header(
                        r.headers_mut(),
                        CONTENT_RANGE,
                        &format!("bytes {start}-{end}/{total}"),
                    );
                    if let Some(et) = etag_val {
                        r.headers_mut().insert(ETAG, HeaderValue::from_static(et));
                    }
                    r.headers_mut()
                        .insert(LAST_MODIFIED, HeaderValue::from_static(lm_val));
                    r.headers_mut()
                        .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                    return r;
                }
            }
            Response::new(Body::from(st.payload.clone()))
        } else {
            Response::new(Body::from(st.payload.clone()))
        };

        *resp.status_mut() = StatusCode::OK;
        insert_header(resp.headers_mut(), CONTENT_LENGTH, &total.to_string());
        if ranges_ok {
            resp.headers_mut()
                .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        } else {
            resp.headers_mut()
                .insert(ACCEPT_RANGES, HeaderValue::from_static("none"));
        }
        if let Some(et) = etag_val {
            resp.headers_mut()
                .insert(ETAG, HeaderValue::from_static(et));
        }
        resp.headers_mut()
            .insert(LAST_MODIFIED, HeaderValue::from_static(lm_val));
        resp
    };

    let app = Router::new()
        .route(
            "/entry",
            get(|State(st): State<MutatingState>| async move {
                let loc = if st.use_v2_redirect.load(Ordering::SeqCst) {
                    "/blob-v2"
                } else {
                    "/blob-v1"
                };
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::FOUND;
                resp.headers_mut()
                    .insert(LOCATION, HeaderValue::from_static(loc));
                resp
            })
            .head(|State(st): State<MutatingState>| async move {
                let loc = if st.use_v2_redirect.load(Ordering::SeqCst) {
                    "/blob-v2"
                } else {
                    "/blob-v1"
                };
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::FOUND;
                resp.headers_mut()
                    .insert(LOCATION, HeaderValue::from_static(loc));
                resp
            }),
        )
        .route(
            "/blob-v1",
            get(
                move |State(st): State<MutatingState>, h: HeaderMap| async move {
                    if st.use_v2_redirect.load(Ordering::SeqCst) {
                        return StatusCode::GONE.into_response();
                    }
                    // Hold trailing ranges so segment 0 commits partial bytes without finishing before pause.
                    if let Some(raw_range) = h.get(RANGE).and_then(|v| v.to_str().ok()) {
                        if let Some((start, _)) = parse_single_range(raw_range, st.payload.len()) {
                            if start > 0 {
                                let _ = tokio::time::timeout(
                                    Duration::from_secs(15),
                                    st.pause_gate.notified(),
                                )
                                .await;
                            }
                        }
                    }
                    serve_blob(st, h, false)
                },
            )
            .head(
                move |State(st): State<MutatingState>, h: HeaderMap| async move {
                    if st.use_v2_redirect.load(Ordering::SeqCst) {
                        return StatusCode::GONE.into_response();
                    }
                    serve_blob(st, h, true)
                },
            ),
        )
        .route(
            "/blob-v2",
            get(
                move |State(st): State<MutatingState>, h: HeaderMap| async move {
                    serve_blob(st, h, false)
                },
            )
            .head(
                move |State(st): State<MutatingState>, h: HeaderMap| async move {
                    serve_blob(st, h, true)
                },
            ),
        )
        .with_state(state.clone());

    let (addr, stop_tx) = spawn_router(app).await.unwrap();

    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("resume_validate.sqlite");
    let engine = DownloadEngine::new(make_settings(&temp, 2, 0), &db_path).unwrap();

    let (handle, join) = engine
        .start_download(DownloadTaskSpec {
            url: format!("http://{addr}/entry"),
            filename: Some("validated.bin".to_string()),
            cookies: Some("auth=persist_me".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let total = payload.len() as u64;
    let mut progress_rx = handle.subscribe_progress();
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        progress_rx.wait_for(|p| p.downloaded_bytes > 0),
    )
    .await;
    let partial = handle.downloaded_bytes();
    assert!(
        partial > 0 && partial < total,
        "expected 0 < partial < total before pause, got partial={partial}, total={total}"
    );
    handle.pause();
    let paused = join.await.unwrap().unwrap();
    state.pause_gate.notify_waiters();
    assert!(
        matches!(paused, DownloadOutcome::Paused(_)),
        "expected Paused outcome before resume checks, got {paused:?}"
    );
    let id = handle.download_id().to_string();

    let fast_engine = DownloadEngine::new(make_settings(&temp, 2, 0), &db_path).unwrap();

    state.drop_etag.store(true, Ordering::SeqCst);
    assert!(matches!(
        fast_engine.resume(&id).await,
        Err(CoreError::ValidatorMismatch { .. })
    ));
    state.drop_etag.store(false, Ordering::SeqCst);

    state.change_lm.store(true, Ordering::SeqCst);
    assert!(matches!(
        fast_engine.resume(&id).await,
        Err(CoreError::ValidatorMismatch { .. })
    ));
    state.change_lm.store(false, Ordering::SeqCst);

    state.disable_ranges.store(true, Ordering::SeqCst);
    assert!(matches!(
        fast_engine.resume(&id).await,
        Err(CoreError::ValidatorMismatch { .. })
    ));
    state.disable_ranges.store(false, Ordering::SeqCst);

    state.use_v2_redirect.store(true, Ordering::SeqCst);
    let outcome = fast_engine.resume(&id).await.unwrap();
    let completed = expect_completed(outcome);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);

    let listed = fast_engine.store().list_downloads().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].status, PersistedStatus::Completed);
    assert!(listed[0].final_url.ends_with("/blob-v2"));
    assert!(
        listed[0].cookies.is_none(),
        "cookies must be cleared upon completion"
    );

    let _ = stop_tx.send(());
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn part_file_preallocates_disk_blocks_on_linux() {
    use std::os::unix::fs::MetadataExt;

    let payload = generate_deterministic_payload(512 * 1024);
    let (addr, _metrics, shutdown) = spawn_test_server(payload).await.unwrap();

    let temp = TempDir::new().unwrap();

    let settings = make_settings(&temp, 1, 1);
    let db_path = temp.path().join("fallocate.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();

    let (handle, join) = engine
        .start_download(DownloadTaskSpec {
            url: format!("http://{addr}/payload.bin"),
            ..Default::default()
        })
        .await
        .unwrap();
    handle.pause();
    let _ = join.await.unwrap().unwrap();

    let rec = engine.store().load_download(handle.download_id()).unwrap();
    let meta = std::fs::metadata(&rec.part_path).unwrap();
    assert_eq!(meta.len(), 512 * 1024);
    assert!(
        meta.blocks() * 512 >= 512 * 1024,
        "expected fallocate to preallocate >= 512 KiB of blocks, got {} bytes ({} blocks)",
        meta.blocks() * 512,
        meta.blocks()
    );

    let _ = shutdown.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transient_body_error_flushes_buffer_and_retries_without_aborting_siblings() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let total_size: usize = 4 * 1024 * 1024;
    let payload = generate_deterministic_payload(total_size);
    let expected_sha = sha256_bytes(&payload);
    let seg0_attempts = Arc::new(AtomicUsize::new(0));
    let seg0_retry_start = Arc::new(AtomicU64::new(u64::MAX));
    let sibling_requests = Arc::new(AtomicUsize::new(0));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    let payload_srv = payload.clone();
    let seg0_attempts_srv = seg0_attempts.clone();
    let seg0_retry_start_srv = seg0_retry_start.clone();
    let sibling_requests_srv = sibling_requests.clone();

    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                res = listener.accept() => res,
                _ = &mut stop_rx => break,
            };
            let Ok((mut stream, _)) = accepted else {
                break;
            };
            let payload = payload_srv.clone();
            let seg0_attempts = seg0_attempts_srv.clone();
            let seg0_retry_start = seg0_retry_start_srv.clone();
            let sibling_requests = sibling_requests_srv.clone();
            tokio::spawn(async move {
                let mut req_buf = vec![0u8; 4096];
                let mut read_len = 0usize;
                while read_len < req_buf.len() {
                    let Ok(n) = stream.read(&mut req_buf[read_len..]).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    read_len += n;
                    if req_buf[..read_len].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let req_text = String::from_utf8_lossy(&req_buf[..read_len]);
                let first_line = req_text.lines().next().unwrap_or("");
                let is_head = first_line.starts_with("HEAD ");
                let total = payload.len();

                if is_head {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nETag: \"flaky-v1\"\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }

                let range_val = req_text.lines().find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("range").then(|| v.trim())
                });
                let Some((start, end)) = range_val.and_then(|r| parse_single_range(r, total))
                else {
                    let _ = stream
                        .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                };

                let expected_len = end - start + 1;
                let headers = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {expected_len}\r\nContent-Range: bytes {start}-{end}/{total}\r\nAccept-Ranges: bytes\r\nETag: \"flaky-v1\"\r\nConnection: close\r\n\r\n"
                );
                if stream.write_all(headers.as_bytes()).await.is_err() {
                    return;
                }

                if start < 1024 * 1024 {
                    let attempt = seg0_attempts.fetch_add(1, Ordering::SeqCst);
                    if attempt == 0 {
                        let _ = stream.write_all(&payload[start..start + 40 * 1024]).await;
                        let _ = stream.flush().await;
                        return;
                    }
                    seg0_retry_start.store(start as u64, Ordering::SeqCst);
                } else {
                    sibling_requests.fetch_add(1, Ordering::SeqCst);

                    tokio::time::sleep(Duration::from_millis(60)).await;
                }

                let _ = stream.write_all(&payload[start..=end]).await;
                let _ = stream.flush().await;
            });
        }
    });

    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 4, 0);
    let db_path = temp.path().join("flaky.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();

    let outcome = engine
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/flaky.bin"),
            ..Default::default()
        })
        .await
        .unwrap();

    let completed = expect_completed(outcome);
    assert_eq!(completed.total_bytes, total_size as u64);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);
    assert_eq!(seg0_attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        seg0_retry_start.load(Ordering::SeqCst),
        40 * 1024,
        "retry must resume from flushed buffered bytes (40 KiB)"
    );
    assert_eq!(
        sibling_requests.load(Ordering::SeqCst),
        3,
        "sibling workers must not be aborted or re-requested on transient body error"
    );

    let _ = stop_tx.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_stream_buffered_and_zero_copy_pwrite_matches_sha256() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let total_size: usize = 700 * 1024;
    let payload = generate_deterministic_payload(total_size);
    let expected_sha = sha256_bytes(&payload);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    let payload_srv = payload.clone();

    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                res = listener.accept() => res,
                _ = &mut stop_rx => break,
            };
            let Ok((mut stream, _)) = accepted else {
                break;
            };
            let payload = payload_srv.clone();
            tokio::spawn(async move {
                let mut req_buf = vec![0u8; 2048];
                let mut n = 0usize;
                while n < req_buf.len() {
                    let Ok(r) = stream.read(&mut req_buf[n..]).await else {
                        return;
                    };
                    if r == 0 {
                        return;
                    }
                    n += r;
                    if req_buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&req_buf[..n]);
                let is_head = text.starts_with("HEAD ");
                let total = payload.len();
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                );
                if stream.write_all(hdr.as_bytes()).await.is_err() || is_head {
                    return;
                }

                let mut pos = 0usize;
                let plan = [19 * 1024, 19 * 1024, 300 * 1024, 240 * 1024, 37 * 1024];
                for sz in plan {
                    let end = (pos + sz).min(total);
                    if stream.write_all(&payload[pos..end]).await.is_err() {
                        return;
                    }
                    let _ = stream.flush().await;
                    pos = end;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                if pos < total {
                    let _ = stream.write_all(&payload[pos..total]).await;
                    let _ = stream.flush().await;
                }
            });
        }
    });

    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 4, 0);
    let db_path = temp.path().join("single_buf.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();

    let outcome = engine
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/stream.bin"),
            ..Default::default()
        })
        .await
        .unwrap();

    let completed = expect_completed(outcome);
    assert!(!completed.segmented);
    assert_eq!(completed.total_bytes, total_size as u64);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);

    let _ = stop_tx.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_lowering_bandwidth_limit_slows_active_download() {
    #[derive(Clone)]
    struct GatedThrottleState {
        payload: Bytes,
        first_get_entered: Arc<Notify>,
        allow_body: watch::Receiver<bool>,
    }

    async fn head_gated(State(st): State<GatedThrottleState>) -> Response {
        head_response(st.payload.len(), Some("bytes"), None)
    }

    async fn get_gated(State(st): State<GatedThrottleState>, req_headers: HeaderMap) -> Response {
        st.first_get_entered.notify_one();
        let mut allow = st.allow_body.clone();
        let _ = allow.wait_for(|released| *released).await;

        let total = st.payload.len();
        if let Some(range_val) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) {
            if let Some((start, end)) = parse_single_range(range_val, total) {
                let slice = st.payload.slice(start..=end);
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
                return resp;
            }
        }
        let mut resp = Response::new(Body::from(st.payload.clone()));
        *resp.status_mut() = StatusCode::OK;
        insert_header(resp.headers_mut(), CONTENT_LENGTH, &total.to_string());
        resp
    }

    let payload_size = 512 * 1024;
    let payload = generate_deterministic_payload(payload_size);
    let expected_sha = sha256_bytes(&payload);
    let first_get_entered = Arc::new(Notify::new());
    let (allow_body_tx, allow_body_rx) = watch::channel(false);
    let app = Router::new()
        .route("/payload.bin", get(get_gated).head(head_gated))
        .with_state(GatedThrottleState {
            payload,
            first_get_entered: Arc::clone(&first_get_entered),
            allow_body: allow_body_rx,
        });
    let (addr, shutdown) = spawn_router(app).await.unwrap();

    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 2, 2000);
    let db_path = temp.path().join("live_throttle.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();

    let (handle, join) = engine
        .start_download(DownloadTaskSpec {
            url: format!("http://{addr}/payload.bin"),
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(3), first_get_entered.notified())
        .await
        .expect("expected active download worker to send GET before lowering cap");
    handle.set_bandwidth_limit_kbps(256);
    let throttled_started = Instant::now();
    let _ = allow_body_tx.send(true);

    let outcome = join.await.unwrap().unwrap();
    let elapsed = throttled_started.elapsed();

    let completed = expect_completed(outcome);
    assert_eq!(completed.total_bytes, payload_size as u64);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);
    assert!(
        elapsed >= Duration::from_millis(800),
        "lowering bandwidth limit live to 256 KB/s should slow 512 KiB download, took {elapsed:?}"
    );

    let _ = shutdown.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_url_retries_head_429_and_503_without_falling_back_to_get() {
    #[derive(Clone)]
    struct ProbeRateLimitState {
        head_calls: Arc<AtomicUsize>,
        get_calls: Arc<AtomicUsize>,
    }

    async fn head_flaky(State(st): State<ProbeRateLimitState>) -> Response {
        match st.head_calls.fetch_add(1, Ordering::SeqCst) {
            0 => status_with_retry_after(StatusCode::TOO_MANY_REQUESTS, "0"),
            1 => status_with_retry_after(StatusCode::SERVICE_UNAVAILABLE, "0"),
            _ => head_response(4096, Some("bytes"), None),
        }
    }

    async fn get_unexpected(State(st): State<ProbeRateLimitState>) -> Response {
        st.get_calls.fetch_add(1, Ordering::SeqCst);
        let mut resp = Response::new(Body::from(vec![0u8; 1]));
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
        resp.headers_mut()
            .insert(CONTENT_RANGE, HeaderValue::from_static("bytes 0-0/4096"));
        resp
    }

    let state = ProbeRateLimitState {
        head_calls: Arc::new(AtomicUsize::new(0)),
        get_calls: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/probe.bin", get(get_unexpected).head(head_flaky))
        .with_state(state.clone());
    let (addr, stop_tx) = spawn_router(app).await.unwrap();

    let settings = Settings::default();
    let probe = probe_url(
        &format!("http://{addr}/probe.bin"),
        &settings,
        &ProbeOptions::default(),
    )
    .await
    .unwrap();

    assert_eq!(probe.content_length, Some(4096));
    assert!(probe.accept_ranges);
    assert_eq!(
        state.head_calls.load(Ordering::SeqCst),
        3,
        "HEAD probe should retry 429 and 503 up to success"
    );
    assert_eq!(
        state.get_calls.load(Ordering::SeqCst),
        0,
        "HEAD 429/503 must NOT fall back to GET Range: bytes=0-0"
    );

    let _ = stop_tx.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn aimd_halves_concurrency_on_429_respects_cooldown_and_matches_sha256() {
    struct InFlightGuard(Arc<AtomicUsize>);
    impl Drop for InFlightGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[derive(Clone)]
    struct RateLimitServerState {
        payload: Bytes,
        in_flight: Arc<AtomicUsize>,
        rejected_429: Arc<AtomicUsize>,
        post_convergence_429: Arc<AtomicUsize>,
        accepted_206: Arc<AtomicUsize>,
    }

    async fn head_ok(State(st): State<RateLimitServerState>) -> Response {
        head_response(st.payload.len(), Some("bytes"), Some("\"aimd-v1\""))
    }

    async fn get_rate_limited(
        State(st): State<RateLimitServerState>,
        req_headers: HeaderMap,
    ) -> Response {
        let current = st.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        let _guard = InFlightGuard(st.in_flight.clone());

        if current > 2 {
            st.rejected_429.fetch_add(1, Ordering::SeqCst);
            if st.accepted_206.load(Ordering::SeqCst) >= 4 {
                st.post_convergence_429.fetch_add(1, Ordering::SeqCst);
            }
            return status_with_retry_after(StatusCode::TOO_MANY_REQUESTS, "1");
        }

        tokio::time::sleep(Duration::from_millis(80)).await;

        let total = st.payload.len();
        let Some(range_val) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Some((start, end)) = parse_single_range(range_val, total) else {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        };

        st.accepted_206.fetch_add(1, Ordering::SeqCst);

        let slice = st.payload.slice(start..=end);
        let slice_len = slice.len();
        let mut resp = Response::new(Body::from(slice));
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
        insert_header(resp.headers_mut(), CONTENT_LENGTH, &slice_len.to_string());
        insert_header(
            resp.headers_mut(),
            CONTENT_RANGE,
            &format!("bytes {start}-{end}/{total}"),
        );
        resp.headers_mut()
            .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        resp.headers_mut()
            .insert(ETAG, HeaderValue::from_static("\"aimd-v1\""));
        resp
    }

    let total_size = 4 * 1024 * 1024;
    let payload = generate_deterministic_payload(total_size);
    let expected_sha = sha256_bytes(&payload);

    let state = RateLimitServerState {
        payload,
        in_flight: Arc::new(AtomicUsize::new(0)),
        rejected_429: Arc::new(AtomicUsize::new(0)),
        post_convergence_429: Arc::new(AtomicUsize::new(0)),
        accepted_206: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/limited.bin", get(get_rate_limited).head(head_ok))
        .with_state(state.clone());
    let (addr, stop_tx) = spawn_router(app).await.unwrap();

    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 8, 0);
    let db_path = temp.path().join("aimd.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();

    let started = Instant::now();
    let outcome = engine
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/limited.bin"),
            ..Default::default()
        })
        .await
        .unwrap();
    let elapsed = started.elapsed();

    let completed = expect_completed(outcome);

    assert_eq!(completed.total_bytes, total_size as u64);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);
    assert!(
        state.rejected_429.load(Ordering::SeqCst) > 0,
        "expected server to trigger 429 rate-limiting on initial 8-connection burst"
    );
    assert!(
        elapsed >= Duration::from_millis(900),
        "expected AIMD to respect Retry-After: 1 cooldown, completed too fast in {elapsed:?}"
    );
    assert_eq!(
        state.post_convergence_429.load(Ordering::SeqCst),
        0,
        "after AIMD halves 8 -> 4 -> 2, remaining segments must not trigger 429s"
    );

    let _ = stop_tx.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aimd_pauses_promptly_mid_cooldown() {
    #[derive(Clone)]
    struct CooldownState {
        got_429: Arc<AtomicBool>,
    }

    async fn get_long_429(State(st): State<CooldownState>) -> Response {
        st.got_429.store(true, Ordering::SeqCst);
        status_with_retry_after(StatusCode::TOO_MANY_REQUESTS, "30")
    }

    let state = CooldownState {
        got_429: Arc::new(AtomicBool::new(false)),
    };
    let app = Router::new()
        .route(
            "/cooldown.bin",
            get(get_long_429).head(|| async { head_response(1_048_576, Some("bytes"), None) }),
        )
        .with_state(state.clone());
    let (addr, stop_tx) = spawn_router(app).await.unwrap();

    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 2, 0);
    let db_path = temp.path().join("cooldown_pause.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();

    let (handle, join) = engine
        .start_download(DownloadTaskSpec {
            url: format!("http://{addr}/cooldown.bin"),
            ..Default::default()
        })
        .await
        .unwrap();

    let mut progress_rx = handle.subscribe_progress();
    tokio::time::timeout(
        Duration::from_secs(3),
        progress_rx.wait_for(|p| p.adaptive_concurrency_cap.is_some() && p.active_workers == 0),
    )
    .await
    .expect("expected worker to hit 429 and enter cooldown before pause")
    .unwrap();
    assert!(
        state.got_429.load(Ordering::SeqCst),
        "expected worker to hit 429 before pause"
    );

    let pause_started = Instant::now();
    handle.pause();
    let outcome = tokio::time::timeout(Duration::from_secs(2), join)
        .await
        .expect("pause must cancel mid-cooldown without waiting 30s")
        .unwrap()
        .unwrap();
    let pause_elapsed = pause_started.elapsed();

    assert!(matches!(outcome, DownloadOutcome::Paused(_)));
    assert!(
        pause_elapsed < Duration::from_secs(1),
        "expected prompt cancel mid-cooldown, took {pause_elapsed:?}"
    );

    let _ = stop_tx.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_stream_recovers_from_429_and_503_via_host_gate() {
    #[derive(Clone)]
    struct SingleStreamRlState {
        payload: Bytes,
        get_calls: Arc<AtomicUsize>,
    }

    async fn head_no_range(State(st): State<SingleStreamRlState>) -> Response {
        head_response(st.payload.len(), Some("none"), None)
    }

    async fn get_flaky_single(State(st): State<SingleStreamRlState>) -> Response {
        match st.get_calls.fetch_add(1, Ordering::SeqCst) {
            0 => status_with_retry_after(StatusCode::TOO_MANY_REQUESTS, "0"),
            1 => status_with_retry_after(StatusCode::SERVICE_UNAVAILABLE, "0"),
            _ => {
                let mut resp = Response::new(Body::from(st.payload.clone()));
                *resp.status_mut() = StatusCode::OK;
                insert_header(
                    resp.headers_mut(),
                    CONTENT_LENGTH,
                    &st.payload.len().to_string(),
                );
                resp
            }
        }
    }

    let payload = generate_deterministic_payload(300 * 1024);
    let expected_sha = sha256_bytes(&payload);
    let state = SingleStreamRlState {
        payload,
        get_calls: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/single.bin", get(get_flaky_single).head(head_no_range))
        .with_state(state.clone());
    let (addr, stop_tx) = spawn_router(app).await.unwrap();

    let temp = TempDir::new().unwrap();
    let settings = make_settings(&temp, 4, 0);
    let db_path = temp.path().join("single_rl.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();

    let outcome = engine
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/single.bin"),
            ..Default::default()
        })
        .await
        .unwrap();

    let completed = expect_completed(outcome);
    assert!(!completed.segmented);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);
    assert_eq!(state.get_calls.load(Ordering::SeqCst), 3);

    let _ = stop_tx.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_url_fails_fast_on_excessive_retry_after_and_exhausted_429() {
    #[derive(Clone)]
    struct ProbeExhaustState {
        head_calls: Arc<AtomicUsize>,
        get_calls: Arc<AtomicUsize>,
    }

    async fn head_too_long(State(st): State<ProbeExhaustState>) -> Response {
        st.head_calls.fetch_add(1, Ordering::SeqCst);
        status_with_retry_after(StatusCode::TOO_MANY_REQUESTS, "301")
    }

    async fn head_always_429(State(st): State<ProbeExhaustState>) -> Response {
        st.head_calls.fetch_add(1, Ordering::SeqCst);
        status_with_retry_after(StatusCode::TOO_MANY_REQUESTS, "0")
    }

    async fn get_never(State(st): State<ProbeExhaustState>) -> Response {
        st.get_calls.fetch_add(1, Ordering::SeqCst);
        StatusCode::OK.into_response()
    }

    let state_long = ProbeExhaustState {
        head_calls: Arc::new(AtomicUsize::new(0)),
        get_calls: Arc::new(AtomicUsize::new(0)),
    };
    let state_exhaust = ProbeExhaustState {
        head_calls: Arc::new(AtomicUsize::new(0)),
        get_calls: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route(
            "/too-long.bin",
            get(get_never)
                .head(head_too_long)
                .with_state(state_long.clone()),
        )
        .route(
            "/always-429.bin",
            get(get_never)
                .head(head_always_429)
                .with_state(state_exhaust.clone()),
        );
    let (addr, stop_tx) = spawn_router(app).await.unwrap();

    let settings = Settings::default();

    let started = Instant::now();
    let err_long = probe_url(
        &format!("http://{addr}/too-long.bin"),
        &settings,
        &ProbeOptions::default(),
    )
    .await
    .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "Retry-After > 300s must fail fast"
    );
    assert!(
        matches!(
            err_long,
            CoreError::RateLimited {
                retry_after: Some(d),
                ..
            } if d == Duration::from_secs(301)
        ),
        "expected CoreError::RateLimited with 301s retry_after, got {err_long:?}"
    );
    assert_eq!(state_long.head_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state_long.get_calls.load(Ordering::SeqCst), 0);

    let err_exhaust = probe_url(
        &format!("http://{addr}/always-429.bin"),
        &settings,
        &ProbeOptions::default(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err_exhaust, CoreError::RateLimited { .. }),
        "expected CoreError::RateLimited after exhausting retries, got {err_exhaust:?}"
    );
    assert_eq!(state_exhaust.head_calls.load(Ordering::SeqCst), 4);
    assert_eq!(state_exhaust.get_calls.load(Ordering::SeqCst), 0);

    let _ = stop_tx.send(());
}

#[test]
fn expected_checksum_parser_accepts_sha256_sha512_and_rejects_malformed() {
    use rustdownload_core::engine::ExpectedChecksum;

    let hex256 = "A".repeat(64);
    let parsed_prefixed = ExpectedChecksum::parse(&format!("  SHA256:{hex256}  ")).unwrap();
    let parsed_bare = ExpectedChecksum::parse(&hex256.to_lowercase()).unwrap();
    assert_eq!(parsed_prefixed, parsed_bare);
    assert_eq!(
        parsed_prefixed.to_canonical(),
        format!("sha256:{}", "a".repeat(64))
    );

    let hex512 = "0f".repeat(64);
    let parsed_512 = ExpectedChecksum::parse(&format!("sha512:{hex512}")).unwrap();
    assert_eq!(
        parsed_512,
        ExpectedChecksum::parse(&hex512.to_uppercase()).unwrap()
    );
    assert_eq!(parsed_512.to_canonical(), format!("sha512:{hex512}"));

    for bad in [
        "",
        "   ",
        "md5:d41d8cd98f00b204e9800998ecf8427e",
        "sha256:1234",
        &"z".repeat(64),
    ] {
        assert!(
            matches!(
                ExpectedChecksum::parse(bad),
                Err(CoreError::InvalidConfig {
                    field: "checksum",
                    ..
                })
            ),
            "expected InvalidConfig for {bad:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checksum_verification_succeeds_and_fails_cleanly_with_persisted_last_error() {
    let payload = generate_deterministic_payload(512 * 1024);
    let good_sha = sha256_bytes(&payload);
    let (addr, _metrics, shutdown) = spawn_test_server(payload).await.unwrap();

    let temp = TempDir::new().unwrap();
    let engine =
        DownloadEngine::new(make_settings(&temp, 4, 0), temp.path().join("state.sqlite")).unwrap();

    let ok_outcome = engine
        .download(DownloadTaskSpec {
            id: Some("dl-sha-ok".to_string()),
            url: format!("http://{addr}/payload.bin"),
            filename: Some("ok.bin".to_string()),
            checksum: Some(format!("SHA256:{good_sha}")),
            ..Default::default()
        })
        .await
        .unwrap();
    let completed = expect_completed(ok_outcome);
    assert!(completed.final_path.is_file());
    let ok_rec = engine.store().load_download("dl-sha-ok").unwrap();
    assert_eq!(ok_rec.status, PersistedStatus::Completed);
    assert_eq!(ok_rec.last_error, None);

    let err = engine
        .download(DownloadTaskSpec {
            id: Some("dl-sha-bad".to_string()),
            url: format!("http://{addr}/payload.bin"),
            filename: Some("bad.bin".to_string()),
            checksum: Some("0".repeat(64)),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err, CoreError::ChecksumMismatch { .. }),
        "got {err:?}"
    );

    let bad_rec = engine.store().load_download("dl-sha-bad").unwrap();
    assert_eq!(bad_rec.status, PersistedStatus::Failed);
    assert!(
        !bad_rec.dest_path.exists(),
        "corrupt file must never be finalized"
    );
    assert!(
        bad_rec.part_path.is_file(),
        ".part should remain in place on mismatch"
    );
    assert!(
        bad_rec
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("checksum mismatch")),
        "expected persisted last_error, got {:?}",
        bad_rec.last_error
    );

    let _ = shutdown.send(());
}

#[test]
fn pre_v0_2_0_sqlite_migrates_expected_checksum_and_last_error_cleanly() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("legacy.sqlite");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE downloads (
                id TEXT PRIMARY KEY, url TEXT NOT NULL, final_url TEXT NOT NULL,
                filename TEXT NOT NULL, dest_path TEXT NOT NULL, part_path TEXT NOT NULL,
                total_size INTEGER, accept_ranges INTEGER NOT NULL, etag TEXT,
                last_modified TEXT, status TEXT NOT NULL,
                created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
            );
            INSERT INTO downloads VALUES (
                'dl-legacy', 'https://example.com/a.bin', 'https://example.com/a.bin',
                'a.bin', '/tmp/a.bin', '/tmp/dl-legacy.part', 1024, 1, NULL, NULL,
                'paused', 100, 100
            );",
        )
        .unwrap();
    }

    let store = CheckpointStore::open(&db_path).unwrap();
    let rec = store.load_download("dl-legacy").unwrap();
    assert_eq!(rec.status, PersistedStatus::Paused);
    assert_eq!(rec.expected_checksum, None);
    assert_eq!(rec.last_error, None);

    store
        .save_failed_download("dl-legacy", &[], "disk full")
        .unwrap();
    let failed = store.load_download("dl-legacy").unwrap();
    assert_eq!(failed.status, PersistedStatus::Failed);
    assert_eq!(failed.last_error.as_deref(), Some("disk full"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_stream_aborts_when_response_exceeds_content_length(
) -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let addr = listener.local_addr()?;
    let srv = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 1024];
            let Ok(n) = tokio::io::AsyncReadExt::read(&mut stream, &mut buf).await else {
                continue;
            };
            let is_head = buf[..n].starts_with(b"HEAD ");
            if is_head {
                let _ = tokio::io::AsyncWriteExt::write_all(
                    &mut stream,
                    b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\nAccept-Ranges: none\r\nConnection: close\r\n\r\n",
                )
                .await;
            } else {
                let chunk = vec![b'A'; 2048];
                let _ = tokio::io::AsyncWriteExt::write_all(
                    &mut stream,
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n800\r\n",
                )
                .await;
                let _ = tokio::io::AsyncWriteExt::write_all(&mut stream, &chunk).await;
                let _ = tokio::io::AsyncWriteExt::write_all(&mut stream, b"\r\n0\r\n\r\n").await;
            }
        }
    });

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 1, 0);
    let engine = DownloadEngine::new(settings, temp.path().join("overrun.sqlite"))?;
    let res = engine
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/overrun.bin"),
            ..Default::default()
        })
        .await;
    assert!(
        matches!(res, Err(CoreError::InvalidState(ref msg)) if msg.contains("Content-Length")),
        "expected InvalidState on single-stream Content-Length overrun, got {res:?}"
    );
    srv.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redirect_ssrf_guard_blocks_private_targets_bad_schemes_and_excess_hops(
) -> Result<(), Box<dyn std::error::Error>> {
    use axum::http::Uri;

    let app = Router::new()
        .route(
            "/scheme",
            get(|| async {
                let mut r = StatusCode::FOUND.into_response();
                insert_header(r.headers_mut(), LOCATION, "file:///etc/passwd");
                r
            }),
        )
        .route(
            "/loop",
            get(|| async {
                let mut r = StatusCode::FOUND.into_response();
                insert_header(r.headers_mut(), LOCATION, "/loop");
                r
            }),
        )
        .fallback(get(|uri: Uri| async move {
            let target = match uri.path() {
                "/to-loopback" => "http://127.0.0.1:9/secret",
                "/to-localhost" => "http://localhost/secret",
                "/to-sub-localhost" => "http://api.localhost/secret",
                "/to-link-local" => "http://169.254.169.254/latest/meta-data",
                "/to-rfc1918" => "http://10.0.0.1/admin",
                "/to-unspecified" => "http://0.0.0.0/secret",
                "/to-ipv6-loopback" => "http://[::1]/secret",
                _ => "http://public-cdn.example/ok.bin",
            };
            let mut r = StatusCode::FOUND.into_response();
            insert_header(r.headers_mut(), LOCATION, target);
            r
        }));
    let (addr, stop_tx) = spawn_router(app).await?;

    let direct_settings = Settings::default();
    assert!(probe_url(
        &format!("http://{addr}/scheme"),
        &direct_settings,
        &ProbeOptions::default()
    )
    .await
    .is_err());
    assert!(probe_url(
        &format!("http://{addr}/loop"),
        &direct_settings,
        &ProbeOptions::default()
    )
    .await
    .is_err());

    let mut proxy_settings = Settings::default();
    proxy_settings.proxy.mode = rustdownload_core::ProxyMode::Http;
    proxy_settings.proxy.host = "127.0.0.1".to_string();
    proxy_settings.proxy.port = addr.port();

    for path in [
        "/to-loopback",
        "/to-localhost",
        "/to-sub-localhost",
        "/to-link-local",
        "/to-rfc1918",
        "/to-unspecified",
        "/to-ipv6-loopback",
    ] {
        let res = probe_url(
            &format!("http://public.example{path}"),
            &proxy_settings,
            &ProbeOptions::default(),
        )
        .await;
        assert!(
            res.is_err(),
            "expected SSRF redirect guard to reject {path}"
        );
    }

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn referer_downgrade_drops_header_and_cross_origin_trims_to_origin(
) -> Result<(), Box<dyn std::error::Error>> {
    let seen = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let seen_h = seen.clone();
    let app = Router::new().route(
        "/probe.bin",
        get(|| async { StatusCode::OK }).head(move |headers: HeaderMap| {
            let seen_h = seen_h.clone();
            async move {
                let r = headers
                    .get(REFERER)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                seen_h.lock().unwrap_or_else(|p| p.into_inner()).push(r);
                head_response(16, Some("bytes"), None)
            }
        }),
    );
    let (addr, stop_tx) = spawn_router(app).await?;
    let settings = Settings::default();
    let url = format!("http://{addr}/probe.bin");

    probe_url(
        &url,
        &settings,
        &ProbeOptions {
            referer: Some("https://secure.example/private?tok=1".to_string()),
            ..Default::default()
        },
    )
    .await?;

    probe_url(
        &url,
        &settings,
        &ProbeOptions {
            referer: Some("http://other.example:8080/secret/path?tok=2".to_string()),
            ..Default::default()
        },
    )
    .await?;

    let recorded = seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(
        recorded,
        vec![None, Some("http://other.example:8080/".to_string())]
    );

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_download_adopts_content_disposition_filename_unless_explicit(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = Bytes::from_static(b"queued-payload-contents");
    let total = payload.len();
    let get_payload = payload.clone();
    let app = Router::new().route(
        "/download",
        get(move || {
            let body = get_payload.clone();
            async move {
                let mut resp = Response::new(Body::from(body));
                *resp.status_mut() = StatusCode::OK;
                insert_header(resp.headers_mut(), CONTENT_LENGTH, &total.to_string());
                resp.headers_mut().insert(
                    CONTENT_DISPOSITION,
                    HeaderValue::from_static("attachment; filename=\"app.iso\""),
                );
                resp
            }
        })
        .head(move || async move {
            let mut resp = Response::new(Body::empty());
            *resp.status_mut() = StatusCode::OK;
            insert_header(resp.headers_mut(), CONTENT_LENGTH, &total.to_string());
            resp.headers_mut().insert(
                CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"app.iso\""),
            );
            resp
        }),
    );
    let (addr, stop_tx) = spawn_router(app).await?;
    let temp = TempDir::new()?;
    let download_dir = temp.path().join("downloads");
    let mut settings = Settings::default();
    settings.general.download_dir = download_dir.clone();
    settings.general.temp_dir = temp.path().join("parts");
    let db_path = temp.path().join("state.sqlite");
    let engine = DownloadEngine::new(settings, &db_path)?;

    let url = format!("http://{addr}/download?id=9");
    let queued_auto = engine
        .enqueue_record(DownloadTaskSpec {
            url: url.clone(),
            ..Default::default()
        })
        .await?;
    assert_eq!(queued_auto.filename, "download");

    let queued_auto_second = engine
        .enqueue_record(DownloadTaskSpec {
            url: url.clone(),
            ..Default::default()
        })
        .await?;
    assert_eq!(queued_auto_second.filename, "download (1)");

    let queued_explicit = engine
        .enqueue_record(DownloadTaskSpec {
            url,
            filename: Some("custom.bin".to_string()),
            ..Default::default()
        })
        .await?;
    assert_eq!(queued_explicit.filename, "custom.bin");

    let (_h1, jh1) = engine
        .start_persisted_with_cancel(&queued_auto.id, None, || false)
        .await?
        .ok_or("unexpected cancel")?;
    let out1 = jh1.await??;
    let DownloadOutcome::Completed(done1) = out1 else {
        panic!("expected Completed outcome");
    };
    assert_eq!(done1.final_path, download_dir.join("app.iso"));
    let rec1 = engine.store().load_download(&queued_auto.id)?;
    assert_eq!(rec1.filename, "app.iso");
    assert_eq!(rec1.dest_path, download_dir.join("app.iso"));

    let (_h2, jh2) = engine
        .start_persisted_with_cancel(&queued_auto_second.id, None, || false)
        .await?
        .ok_or("unexpected cancel")?;
    let out2 = jh2.await??;
    let DownloadOutcome::Completed(done2) = out2 else {
        panic!("expected Completed outcome");
    };
    assert_eq!(done2.final_path, download_dir.join("app (1).iso"));
    let rec2 = engine.store().load_download(&queued_auto_second.id)?;
    assert_eq!(rec2.filename, "app (1).iso");
    assert_eq!(rec2.dest_path, download_dir.join("app (1).iso"));

    let (_h3, jh3) = engine
        .start_persisted_with_cancel(&queued_explicit.id, None, || false)
        .await?
        .ok_or("unexpected cancel")?;
    let out3 = jh3.await??;
    let DownloadOutcome::Completed(done3) = out3 else {
        panic!("expected Completed outcome");
    };
    assert_eq!(done3.final_path, download_dir.join("custom.bin"));
    let rec3 = engine.store().load_download(&queued_explicit.id)?;
    assert_eq!(rec3.filename, "custom.bin");
    assert_eq!(rec3.dest_path, download_dir.join("custom.bin"));

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finalized_download_keeps_current_mtime_by_default_and_honors_opt_in(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = generate_deterministic_payload(64 * 1024);
    let (addr, _metrics, shutdown) = spawn_test_server(payload).await?;
    let url = format!("http://{addr}/payload.bin");
    let server_ts = httpdate::parse_http_date(TEST_LAST_MODIFIED)?;

    // Default settings must NOT backdate finalized files to the old 2015 Last-Modified header.
    let temp_default = TempDir::new()?;
    let default_settings = make_settings(&temp_default, 2, 0);
    assert!(!default_settings.general.preserve_server_mtime);
    let engine_default =
        DownloadEngine::new(default_settings, temp_default.path().join("state.sqlite"))?;

    let before = std::time::SystemTime::now()
        .checked_sub(Duration::from_secs(5))
        .unwrap_or(std::time::UNIX_EPOCH);
    let default_done = expect_completed(
        engine_default
            .download(DownloadTaskSpec {
                url: url.clone(),
                ..Default::default()
            })
            .await?,
    );
    let after = std::time::SystemTime::now() + Duration::from_secs(5);
    let default_mtime = std::fs::metadata(&default_done.final_path)?.modified()?;
    assert!(
        default_mtime >= before && default_mtime <= after,
        "expected current mtime between {before:?} and {after:?}, got {default_mtime:?}"
    );
    assert_ne!(default_mtime, server_ts);

    // Opt-in preserve_server_mtime = true continues to apply the server Last-Modified timestamp.
    let temp_opt_in = TempDir::new()?;
    let mut opt_in_settings = make_settings(&temp_opt_in, 2, 0);
    opt_in_settings.general.preserve_server_mtime = true;
    let engine_opt_in =
        DownloadEngine::new(opt_in_settings, temp_opt_in.path().join("state.sqlite"))?;
    let opt_in_done = expect_completed(
        engine_opt_in
            .download(DownloadTaskSpec {
                url,
                ..Default::default()
            })
            .await?,
    );
    let opt_in_mtime = std::fs::metadata(&opt_in_done.final_path)?.modified()?;
    assert_eq!(opt_in_mtime, server_ts);

    let _ = shutdown.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_url_206_unknown_total_does_not_truncate_to_one_byte(
) -> Result<(), Box<dyn std::error::Error>> {
    let app = Router::new().route(
        "/unknown-total.bin",
        axum::routing::get(|| async {
            Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(axum::http::header::CONTENT_RANGE, "bytes 0-0/*")
                .header(axum::http::header::CONTENT_LENGTH, "1")
                .body(Body::from("x"))
                .unwrap_or_else(|_| Response::new(Body::empty()))
        })
        .head(|| async { StatusCode::METHOD_NOT_ALLOWED }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await;
    });

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 4, 0);
    let url = format!("http://{addr}/unknown-total.bin");
    let probe = probe_url(&url, &settings, &ProbeOptions::default()).await?;
    assert_eq!(
        probe.content_length, None,
        "206 with Content-Range: bytes 0-0/* must not fall back to 1-byte Content-Length"
    );
    assert!(probe.accept_ranges);

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_and_download_head_accept_ranges_with_get_200_falls_back_to_single_stream(
) -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let payload = generate_deterministic_payload(16 * 1024);
    let payload_srv = Arc::new(payload.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((mut sock, _)) = accepted else { break; };
                    let body = Arc::clone(&payload_srv);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = sock.read(&mut buf).await else { return; };
                        let req = String::from_utf8_lossy(&buf[..n]);
                        if req.starts_with("HEAD ") {
                            let resp = "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n";
                            let _ = sock.write_all(resp.as_bytes()).await;
                        } else {
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = sock.write_all(header.as_bytes()).await;
                            let _ = sock.write_all(&body).await;
                        }
                        let _ = sock.shutdown().await;
                    });
                }
            }
        }
    });

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 4, 0);
    let url = format!("http://{addr}/no-range-on-get.bin");

    let probe = probe_url(&url, &settings, &ProbeOptions::default()).await?;
    assert!(
        !probe.accept_ranges,
        "GET Range returning 200 OK must override HEAD Accept-Ranges: bytes"
    );
    assert_eq!(probe.content_length, Some(payload.len() as u64));

    let engine = DownloadEngine::new(settings, temp.path().join("state.sqlite"))?;
    let done = expect_completed(
        engine
            .download(DownloadTaskSpec {
                url,
                ..Default::default()
            })
            .await?,
    );
    assert_eq!(std::fs::read(&done.final_path)?, payload);

    let _ = stop_tx.send(());
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finalized_same_fs_download_has_standard_readable_permissions(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = generate_deterministic_payload(32 * 1024);
    let (addr, _metrics, shutdown) = spawn_test_server(payload).await?;
    let url = format!("http://{addr}/payload.bin");

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 2, 0);
    let engine = DownloadEngine::new(settings, temp.path().join("state.sqlite"))?;
    let done = expect_completed(
        engine
            .download(DownloadTaskSpec {
                url,
                ..Default::default()
            })
            .await?,
    );

    let ref_file = temp.path().join("umask-reference.bin");
    std::fs::write(&ref_file, b"ok")?;
    let expected_mode = std::fs::metadata(&ref_file)?.permissions().mode() & 0o777;
    let actual_mode = std::fs::metadata(&done.final_path)?.permissions().mode() & 0o777;
    assert_eq!(
        actual_mode, expected_mode,
        "finalized download should match standard umask-derived file permissions ({expected_mode:#o}), got {actual_mode:#o}"
    );

    let _ = shutdown.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn download_time_cross_origin_redirect_strips_custom_headers_and_trims_referer(
) -> Result<(), Box<dyn std::error::Error>> {
    #[derive(Default)]
    struct Seen {
        cookies: Vec<String>,
        authorizations: Vec<String>,
        custom_api_keys: Vec<String>,
        referers: Vec<String>,
    }

    let payload = generate_deterministic_payload(256 * 1024);
    let expected_sha = sha256_bytes(&payload);
    let cdn_seen = Arc::new(Mutex::new(Seen::default()));

    let cdn_payload = payload.clone();
    let cdn_seen_get = cdn_seen.clone();
    let cdn_app = Router::new().route(
        "/cdn.bin",
        get(move |req_headers: HeaderMap| {
            let cdn_payload = cdn_payload.clone();
            let cdn_seen_get = cdn_seen_get.clone();
            async move {
                {
                    let mut guard = cdn_seen_get.lock().unwrap_or_else(|p| p.into_inner());
                    for v in req_headers.get_all(COOKIE) {
                        if let Ok(s) = v.to_str() {
                            guard.cookies.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all(AUTHORIZATION) {
                        if let Ok(s) = v.to_str() {
                            guard.authorizations.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all("x-api-key") {
                        if let Ok(s) = v.to_str() {
                            guard.custom_api_keys.push(s.to_string());
                        }
                    }
                    for v in req_headers.get_all(REFERER) {
                        if let Ok(s) = v.to_str() {
                            guard.referers.push(s.to_string());
                        }
                    }
                }
                let total = cdn_payload.len();
                if let Some(raw_range) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) {
                    if let Some((start, end)) = parse_single_range(raw_range, total) {
                        let slice = cdn_payload.slice(start..=end);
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
                        return resp;
                    }
                }
                let mut resp = Response::new(Body::from(cdn_payload));
                *resp.status_mut() = StatusCode::OK;
                insert_header(resp.headers_mut(), CONTENT_LENGTH, &total.to_string());
                resp
            }
        }),
    );
    let (cdn_addr, cdn_stop_tx) = spawn_router(cdn_app).await?;

    let target = format!("http://{cdn_addr}/cdn.bin");
    let target_seg = target.clone();
    let target_single = target.clone();
    let total_len = payload.len();
    // HEAD returns 200 on origin so final_url stays on origin; GET redirects cross-origin during worker fetch.
    let origin_app = Router::new()
        .route(
            "/segmented.bin",
            get(move || {
                let target_seg = target_seg.clone();
                async move {
                    let mut resp = Response::new(Body::empty());
                    *resp.status_mut() = StatusCode::FOUND;
                    insert_header(resp.headers_mut(), LOCATION, &target_seg);
                    resp
                }
            })
            .head(move || async move { head_response(total_len, Some("bytes"), None) }),
        )
        .route(
            "/single.bin",
            get(move || {
                let target_single = target_single.clone();
                async move {
                    let mut resp = Response::new(Body::empty());
                    *resp.status_mut() = StatusCode::FOUND;
                    insert_header(resp.headers_mut(), LOCATION, &target_single);
                    resp
                }
            })
            .head(move || async move { head_response(total_len, Some("none"), None) }),
        );
    let (origin_addr, origin_stop_tx) = spawn_router(origin_app).await?;

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 4, 0);
    let engine = DownloadEngine::new(settings, temp.path().join("worker-redir.sqlite"))?;

    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        "Bearer worker-secret".to_string(),
    );
    headers.insert("X-Api-Key".to_string(), "worker-api-key".to_string());
    let origin_referer = format!("http://{origin_addr}/private/page?token=123");

    for path in ["/segmented.bin", "/single.bin"] {
        let outcome = engine
            .download(DownloadTaskSpec {
                url: format!("http://{origin_addr}{path}"),
                cookies: Some("session=worker_cookie".to_string()),
                referer: Some(origin_referer.clone()),
                headers: headers.clone(),
                ..Default::default()
            })
            .await?;
        let completed = expect_completed(outcome);
        assert_eq!(sha256_file(&completed.final_path)?, expected_sha);
    }

    let cdn = cdn_seen.lock().unwrap_or_else(|p| p.into_inner());
    assert!(
        cdn.cookies.is_empty(),
        "download-time cross-origin redirect leaked Cookie: {:?}",
        cdn.cookies
    );
    assert!(
        cdn.authorizations.is_empty(),
        "download-time cross-origin redirect leaked Authorization: {:?}",
        cdn.authorizations
    );
    assert!(
        cdn.custom_api_keys.is_empty(),
        "download-time cross-origin redirect leaked X-Api-Key: {:?}",
        cdn.custom_api_keys
    );
    assert!(
        !cdn.referers.is_empty()
            && cdn
                .referers
                .iter()
                .all(|r| r == &format!("http://{origin_addr}/")),
        "expected origin-only Referer on download-time cross-origin redirect, got {:?}",
        cdn.referers
    );

    let _ = origin_stop_tx.send(());
    let _ = cdn_stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn download_time_redirect_blocks_restricted_ssrf_targets(
) -> Result<(), Box<dyn std::error::Error>> {
    let app = Router::new()
        .route(
            "/seg-ssrf.bin",
            get(|| async {
                let mut r = StatusCode::FOUND.into_response();
                insert_header(
                    r.headers_mut(),
                    LOCATION,
                    "http://169.254.169.254/latest/meta-data",
                );
                r
            })
            .head(|| async { head_response(64 * 1024, Some("bytes"), None) }),
        )
        .route(
            "/single-ssrf.bin",
            get(|| async {
                let mut r = StatusCode::FOUND.into_response();
                insert_header(r.headers_mut(), LOCATION, "http://10.0.0.1/admin");
                r
            })
            .head(|| async { head_response(64 * 1024, Some("none"), None) }),
        );
    let (addr, stop_tx) = spawn_router(app).await?;

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 2, 0);
    let engine = DownloadEngine::new(settings, temp.path().join("ssrf-worker.sqlite"))?;

    for path in ["/seg-ssrf.bin", "/single-ssrf.bin"] {
        let res = engine
            .download(DownloadTaskSpec {
                url: format!("http://{addr}{path}"),
                ..Default::default()
            })
            .await;
        assert!(
            matches!(
                res,
                Err(CoreError::InvalidState(ref msg)) if msg.contains("restricted")
            ),
            "expected download-time SSRF redirect guard error for {path}, got {res:?}"
        );
    }

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn global_bandwidth_limit_caps_aggregate_rate_across_concurrent_downloads(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = generate_deterministic_payload(256 * 1024);
    let expected_sha = sha256_bytes(&payload);
    let payload_get = payload.clone();
    let payload_head = payload.len();
    let app = Router::new().route(
        "/throttled.bin",
        get(move |headers: HeaderMap| {
            let data = payload_get.clone();
            async move {
                if let Some((start, end)) = headers
                    .get(RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|raw| parse_single_range(raw, data.len()))
                {
                    let slice = data.slice(start..=end);
                    let mut r = (StatusCode::PARTIAL_CONTENT, Body::from(slice)).into_response();
                    insert_header(
                        r.headers_mut(),
                        CONTENT_LENGTH,
                        &(end - start + 1).to_string(),
                    );
                    insert_header(
                        r.headers_mut(),
                        CONTENT_RANGE,
                        &format!("bytes {start}-{end}/{}", data.len()),
                    );
                    r
                } else {
                    let mut r = (StatusCode::OK, Body::from(data.clone())).into_response();
                    insert_header(r.headers_mut(), CONTENT_LENGTH, &data.len().to_string());
                    r
                }
            }
        })
        .head(move || async move { head_response(payload_head, Some("bytes"), None) }),
    );
    let (addr, stop_tx) = spawn_router(app).await?;

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 2, 256);
    let engine = DownloadEngine::new(settings, temp.path().join("global-throttle.sqlite"))?;

    let start = Instant::now();
    let (r1, r2) = tokio::join!(
        engine.download(DownloadTaskSpec {
            url: format!("http://{addr}/throttled.bin"),
            filename: Some("t1.bin".to_string()),
            ..Default::default()
        }),
        engine.download(DownloadTaskSpec {
            url: format!("http://{addr}/throttled.bin"),
            filename: Some("t2.bin".to_string()),
            ..Default::default()
        }),
    );
    let elapsed = start.elapsed();
    let c1 = expect_completed(r1?);
    let c2 = expect_completed(r2?);
    assert_eq!(sha256_file(&c1.final_path)?, expected_sha);
    assert_eq!(sha256_file(&c2.final_path)?, expected_sha);

    let total_bytes = (2 * payload.len()) as f64;
    let aggregate_kbps = (total_bytes / elapsed.as_secs_f64()) / (BYTES_PER_KB as f64);
    assert!(
        aggregate_kbps <= 295.0,
        "2 concurrent downloads must share global 256 KB/s cap, got {aggregate_kbps:.1} KB/s in {elapsed:?}"
    );
    assert!(
        aggregate_kbps >= 180.0,
        "aggregate rate dropped too far below 256 KB/s cap: {aggregate_kbps:.1} KB/s in {elapsed:?}"
    );

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_unknown_size_206_truncates_stale_trailing_bytes(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{Read, Write};

    let first_payload = generate_deterministic_payload(256 * 1024);
    let second_payload = generate_deterministic_payload(50 * 1024);
    let expected_sha = sha256_bytes(&second_payload);
    let first_p = first_payload.clone();
    let second_p = second_payload.clone();

    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let (sent_tx, sent_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

    let server_thread = std::thread::spawn(move || {
        fn read_req(stream: &mut std::net::TcpStream) -> Option<String> {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                match stream.read(&mut tmp) {
                    Ok(0) => return None,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            return Some(String::from_utf8_lossy(&buf).into_owned());
                        }
                    }
                    Err(_) => return None,
                }
            }
        }

        let mut full_gets = 0usize;
        while let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let Some(req) = read_req(&mut stream) else {
                continue;
            };
            if req.starts_with("HEAD ") {
                let _ = stream.write_all(
                    b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            }
            let has_range = req
                .lines()
                .any(|l| l.to_ascii_lowercase().starts_with("range:"));
            if has_range {
                let header = b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/*\r\nContent-Length: 1\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(header);
                let _ = stream.write_all(&first_p[..1]);
                continue;
            }
            full_gets += 1;
            if full_gets == 1 {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(&first_p);
                let _ = stream.flush();
                let _ = sent_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            } else {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(&second_p);
                let _ = stream.flush();
                return;
            }
        }
    });

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 4, 0);
    let engine = DownloadEngine::new(settings, temp.path().join("unknown-206.sqlite"))?;

    let (handle, join) = engine
        .start_download(DownloadTaskSpec {
            url: format!("http://{addr}/unknown-206.bin"),
            filename: Some("unknown-206.bin".to_string()),
            ..Default::default()
        })
        .await?;
    let id = handle.download_id().to_string();
    let mut progress_rx = handle.subscribe_progress();

    sent_rx.recv_timeout(Duration::from_secs(3))?;
    // Wait deterministically until single-stream flushes and publishes all 256 KiB before pausing.
    tokio::time::timeout(
        Duration::from_secs(3),
        progress_rx.wait_for(|p| p.downloaded_bytes == first_payload.len() as u64),
    )
    .await??;

    handle.pause();
    let _ = release_tx.send(());
    let paused_outcome = join.await??;
    match paused_outcome {
        DownloadOutcome::Paused(p) => assert_eq!(p.downloaded_bytes, first_payload.len() as u64),
        other => panic!("expected Paused(256 KiB), got {other:?}"),
    }

    let resumed = expect_completed(engine.resume(&id).await?);
    let _ = server_thread.join();

    let final_bytes = std::fs::read(&resumed.final_path)?;
    assert_eq!(
        final_bytes.len(),
        50 * 1024,
        "resumed unknown-size 206 download must truncate stale trailing bytes"
    );
    assert_eq!(sha256_bytes(&final_bytes), expected_sha);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn segmented_download_falls_back_to_single_stream_when_get_ignores_range(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = generate_deterministic_payload(64 * 1024);
    let expected_sha = sha256_bytes(&payload);
    let payload_get = payload.clone();
    let payload_len = payload.len();

    let app = Router::new().route(
        "/ignore-range.bin",
        get(move || {
            let data = payload_get.clone();
            async move {
                let mut r = (StatusCode::OK, Body::from(data.clone())).into_response();
                insert_header(r.headers_mut(), CONTENT_LENGTH, &data.len().to_string());
                insert_header(r.headers_mut(), ETAG, "\"ignore-range-v1\"");
                r
            }
        })
        .head(move || async move {
            let mut r = head_response(payload_len, Some("bytes"), None);
            insert_header(r.headers_mut(), ETAG, "\"ignore-range-v1\"");
            r
        }),
    );
    let (addr, stop_tx) = spawn_router(app).await?;

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 4, 0);
    let engine = DownloadEngine::new(settings, temp.path().join("fallback-single.sqlite"))?;

    let completed = expect_completed(
        engine
            .download(DownloadTaskSpec {
                url: format!("http://{addr}/ignore-range.bin"),
                filename: Some("fallback.bin".to_string()),
                ..Default::default()
            })
            .await?,
    );
    assert!(!completed.segmented, "must fall back to single-stream");
    assert_eq!(sha256_file(&completed.final_path)?, expected_sha);
    let record = engine.store().load_download(&completed.download_id)?;
    assert!(
        !record.accept_ranges,
        "persisted record must record accept_ranges = false after fallback"
    );

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn range_capped_cdn_completes_without_retry_backoff_sleep(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = generate_deterministic_payload(2 * 1024 * 1024);
    let expected_sha = sha256_bytes(&payload);
    let payload_get = payload.clone();
    let payload_len = payload.len();
    let max_chunk: usize = 128 * 1024;

    let app = Router::new().route(
        "/capped.bin",
        get(move |headers: HeaderMap| {
            let data = payload_get.clone();
            async move {
                let Some((start, req_end)) = headers
                    .get(RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|raw| parse_single_range(raw, data.len()))
                else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                let capped_end = req_end.min(start + max_chunk - 1);
                let slice = data.slice(start..=capped_end);
                let mut r = (StatusCode::PARTIAL_CONTENT, Body::from(slice)).into_response();
                insert_header(
                    r.headers_mut(),
                    CONTENT_LENGTH,
                    &(capped_end - start + 1).to_string(),
                );
                insert_header(
                    r.headers_mut(),
                    CONTENT_RANGE,
                    &format!("bytes {start}-{capped_end}/{}", data.len()),
                );
                r
            }
        })
        .head(move || async move { head_response(payload_len, Some("bytes"), None) }),
    );
    let (addr, stop_tx) = spawn_router(app).await?;

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 1, 0);
    let engine = DownloadEngine::new(settings, temp.path().join("range-capped.sqlite"))?;

    let start = Instant::now();
    let completed = expect_completed(
        engine
            .download(DownloadTaskSpec {
                url: format!("http://{addr}/capped.bin"),
                filename: Some("capped.bin".to_string()),
                ..Default::default()
            })
            .await?,
    );
    let elapsed = start.elapsed();

    assert_eq!(sha256_file(&completed.final_path)?, expected_sha);
    assert!(
        elapsed < Duration::from_secs(1),
        "128 KiB range-capped 2 MiB download took too long ({elapsed:?}), likely sleeping on clean range-cap EOF"
    );

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn segment_worker_retries_after_idle_keep_alive_connection_reset(
) -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<String> {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        loop {
            match stream.read(&mut tmp).await {
                Ok(0) | Err(_) => return None,
                Ok(n) => {
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        return Some(String::from_utf8_lossy(&buf).into_owned());
                    }
                }
            }
        }
    }

    let payload = generate_deterministic_payload(16 * 1024);
    let expected_sha = sha256_bytes(&payload);
    let payload_srv = payload.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let dropped_reused_conn = Arc::new(AtomicBool::new(false));
    let dropped_flag = Arc::clone(&dropped_reused_conn);
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    let server_task = tokio::spawn(async move {
        loop {
            let stream = tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => stream,
                    Err(_) => break,
                },
            };
            let payload_conn = payload_srv.clone();
            let dropped_conn = Arc::clone(&dropped_flag);
            tokio::spawn(async move {
                let mut stream = stream;
                let mut conn_reqs = 0usize;
                while let Some(req) = read_http_request(&mut stream).await {
                    conn_reqs += 1;
                    if req.starts_with("HEAD ") {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: keep-alive\r\n\r\n",
                            payload_conn.len()
                        );
                        if stream.write_all(resp.as_bytes()).await.is_err()
                            || stream.flush().await.is_err()
                        {
                            break;
                        }
                        continue;
                    }
                    if req.starts_with("GET ") {
                        if conn_reqs > 1 && !dropped_conn.swap(true, Ordering::SeqCst) {
                            // Drop the reused keep-alive socket after reading the request to force a worker retry.
                            break;
                        }
                        let (start, end) = req
                            .lines()
                            .find_map(|line| {
                                let (name, val) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("range")
                                    .then(|| parse_single_range(val.trim(), payload_conn.len()))
                                    .flatten()
                            })
                            .unwrap_or((0, payload_conn.len() - 1));
                        let already_dropped = dropped_conn.load(Ordering::SeqCst);
                        let capped_end = if already_dropped {
                            end
                        } else {
                            end.min(start.saturating_add(4095))
                        };
                        let part = &payload_conn[start..=capped_end];
                        let connection = if already_dropped {
                            "close"
                        } else {
                            "keep-alive"
                        };
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{capped_end}/{}\r\nConnection: {connection}\r\n\r\n",
                            part.len(),
                            payload_conn.len()
                        );
                        if stream.write_all(header.as_bytes()).await.is_err()
                            || stream.write_all(part).await.is_err()
                            || stream.flush().await.is_err()
                            || already_dropped
                        {
                            break;
                        }
                    }
                }
            });
        }
    });

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 1, 0);
    let engine = DownloadEngine::new(settings, temp.path().join("keepalive-reset.sqlite"))?;

    let completed = expect_completed(
        engine
            .download(DownloadTaskSpec {
                url: format!("http://{addr}/reset.bin"),
                filename: Some("reset.bin".to_string()),
                ..Default::default()
            })
            .await?,
    );
    let _ = stop_tx.send(());
    let _ = server_task.await;

    assert!(
        dropped_reused_conn.load(Ordering::SeqCst),
        "test server must have dropped a reused keep-alive connection"
    );
    assert_eq!(sha256_file(&completed.final_path)?, expected_sha);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn segmented_download_rejects_mid_download_last_modified_mismatch_without_etag(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = generate_deterministic_payload(1024 * 1024);
    let payload_get = payload.clone();
    let payload_len = payload.len();
    let get_calls = Arc::new(AtomicUsize::new(0));
    let get_calls_h = Arc::clone(&get_calls);

    let app = Router::new().route(
        "/lm-only.bin",
        get(move |headers: HeaderMap| {
            let data = payload_get.clone();
            let get_calls = Arc::clone(&get_calls_h);
            async move {
                let Some((start, end)) = headers
                    .get(RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|raw| parse_single_range(raw, data.len()))
                else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                let call = get_calls.fetch_add(1, Ordering::SeqCst);
                let lm = if call == 0 {
                    TEST_LAST_MODIFIED
                } else {
                    "Thu, 22 Oct 2015 07:28:00 GMT"
                };
                let slice = data.slice(start..=end);
                let mut r = (StatusCode::PARTIAL_CONTENT, Body::from(slice)).into_response();
                insert_header(
                    r.headers_mut(),
                    CONTENT_LENGTH,
                    &(end - start + 1).to_string(),
                );
                insert_header(
                    r.headers_mut(),
                    CONTENT_RANGE,
                    &format!("bytes {start}-{end}/{}", data.len()),
                );
                insert_header(r.headers_mut(), LAST_MODIFIED, lm);
                r
            }
        })
        .head(move || async move {
            let mut r = head_response(payload_len, Some("bytes"), None);
            insert_header(r.headers_mut(), LAST_MODIFIED, TEST_LAST_MODIFIED);
            r
        }),
    );
    let (addr, stop_tx) = spawn_router(app).await?;

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 2, 0);
    let engine = DownloadEngine::new(settings, temp.path().join("lm-mismatch.sqlite"))?;

    let res = engine
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/lm-only.bin"),
            filename: Some("lm-only.bin".to_string()),
            ..Default::default()
        })
        .await;
    let _ = stop_tx.send(());

    assert!(
        matches!(res, Err(CoreError::ValidatorMismatch { .. })),
        "expected ValidatorMismatch on mid-download Last-Modified change, got {res:?}"
    );
    Ok(())
}

#[tokio::test]
async fn resume_after_checksum_mismatch_or_non_resumable_restarts_with_updated_etag(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload_v1 = Bytes::from(vec![0x11u8; 64 * 1024]);
    let payload_v2 = Bytes::from(vec![0x22u8; 48 * 1024]);
    let expected_sha_v2 = sha256_bytes(&payload_v2);
    let use_v2 = Arc::new(AtomicBool::new(false));
    let use_v2_h = Arc::clone(&use_v2);
    let p1 = payload_v1.clone();
    let p2 = payload_v2.clone();

    let app = Router::new().route(
        "/fixable.bin",
        get(move |headers: HeaderMap| {
            let use_v2 = Arc::clone(&use_v2_h);
            let p1 = p1.clone();
            let p2 = p2.clone();
            async move {
                let (data, etag) = if use_v2.load(Ordering::SeqCst) {
                    (p2, "\"v2\"")
                } else {
                    (p1, "\"v1\"")
                };
                if let Some((start, end)) = headers
                    .get(RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|raw| parse_single_range(raw, data.len()))
                {
                    let slice = data.slice(start..=end);
                    let mut r = (StatusCode::PARTIAL_CONTENT, Body::from(slice)).into_response();
                    insert_header(
                        r.headers_mut(),
                        CONTENT_LENGTH,
                        &(end - start + 1).to_string(),
                    );
                    insert_header(
                        r.headers_mut(),
                        CONTENT_RANGE,
                        &format!("bytes {start}-{end}/{}", data.len()),
                    );
                    insert_header(r.headers_mut(), ETAG, etag);
                    insert_header(r.headers_mut(), ACCEPT_RANGES, "bytes");
                    return r;
                }
                let mut r = (StatusCode::OK, Body::from(data.clone())).into_response();
                insert_header(r.headers_mut(), CONTENT_LENGTH, &data.len().to_string());
                insert_header(r.headers_mut(), ETAG, etag);
                insert_header(r.headers_mut(), ACCEPT_RANGES, "bytes");
                r
            }
        })
        .head({
            let use_v2 = Arc::clone(&use_v2);
            let len1 = payload_v1.len();
            let len2 = payload_v2.len();
            move || {
                let use_v2 = Arc::clone(&use_v2);
                async move {
                    if use_v2.load(Ordering::SeqCst) {
                        head_response(len2, Some("bytes"), Some("\"v2\""))
                    } else {
                        head_response(len1, Some("bytes"), Some("\"v1\""))
                    }
                }
            }
        }),
    );
    let (addr, stop_tx) = spawn_router(app).await?;
    let temp = TempDir::new()?;
    let engine = DownloadEngine::new(make_settings(&temp, 2, 0), temp.path().join("cs.sqlite"))?;

    let first = engine
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/fixable.bin"),
            filename: Some("fixable.bin".to_string()),
            checksum: Some(format!("sha256:{expected_sha_v2}")),
            ..Default::default()
        })
        .await;
    assert!(matches!(first, Err(CoreError::ChecksumMismatch { .. })));

    let rec = engine.store().list_downloads()?.remove(0);
    // Simulate deleted .part and mirror updating the file (new ETag + new length).
    let _ = std::fs::remove_file(&rec.part_path);
    use_v2.store(true, Ordering::SeqCst);

    let resumed = expect_completed(engine.resume(&rec.id).await?);
    assert_eq!(sha256_file(&resumed.final_path)?, expected_sha_v2);
    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test]
async fn queued_redirect_uses_final_url_filename_and_sanitizes_category(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = Bytes::from(vec![0x33u8; 16 * 1024]);
    let payload_len = payload.len();
    let app = Router::new()
        .route(
            "/download",
            get(|| async {
                let mut r = StatusCode::FOUND.into_response();
                insert_header(r.headers_mut(), LOCATION, "/files/installer.iso");
                r
            })
            .head(|| async {
                let mut r = StatusCode::FOUND.into_response();
                insert_header(r.headers_mut(), LOCATION, "/files/installer.iso");
                r
            }),
        )
        .route(
            "/files/installer.iso",
            get({
                let p = payload.clone();
                move || async move {
                    let mut r = (StatusCode::OK, Body::from(p.clone())).into_response();
                    insert_header(r.headers_mut(), CONTENT_LENGTH, &p.len().to_string());
                    insert_header(r.headers_mut(), ACCEPT_RANGES, "none");
                    r
                }
            })
            .head(move || async move { head_response(payload_len, Some("none"), None) }),
        );
    let (addr, stop_tx) = spawn_router(app).await?;
    let temp = TempDir::new()?;
    let db_path = temp.path().join("queued_redirect.sqlite");
    let engine = DownloadEngine::new(make_settings(&temp, 2, 0), &db_path)?;

    let queued = engine
        .enqueue_record(DownloadTaskSpec {
            url: format!("http://{addr}/download"),
            category: Some("../evil/cat".to_string()),
            ..Default::default()
        })
        .await?;
    assert_eq!(queued.category.as_deref(), Some("cat"));

    let (_handle, join) = engine
        .start_persisted_with_cancel(&queued.id, None, || false)
        .await?
        .expect("queued start");
    let done = expect_completed(join.await??);
    assert_eq!(
        done.final_path.file_name().and_then(|n| n.to_str()),
        Some("installer.iso")
    );

    #[cfg(unix)]
    {
        let mode = std::fs::metadata(&db_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "SQLite DB should be 0600 on Unix");
    }

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test]
async fn single_stream_honors_get_content_length_and_detects_truncation(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = Bytes::from(vec![0x44u8; 32 * 1024]);
    let app = Router::new().route(
        "/truncated.bin",
        get({
            let p = payload.clone();
            move |headers: HeaderMap| {
                let p = p.clone();
                async move {
                    if headers.contains_key(RANGE) {
                        let mut r = (StatusCode::PARTIAL_CONTENT, Body::from(p.slice(0..1)))
                            .into_response();
                        insert_header(r.headers_mut(), CONTENT_LENGTH, "1");
                        insert_header(r.headers_mut(), CONTENT_RANGE, "bytes 0-0/*");
                        return r;
                    }
                    // Claim 64 KiB Content-Length but close after 32 KiB.
                    let mut r = (StatusCode::OK, Body::from(p)).into_response();
                    insert_header(r.headers_mut(), CONTENT_LENGTH, "65536");
                    r
                }
            }
        })
        .head(|| async { StatusCode::METHOD_NOT_ALLOWED }),
    );
    let (addr, stop_tx) = spawn_router(app).await?;
    let temp = TempDir::new()?;
    let engine = DownloadEngine::new(make_settings(&temp, 2, 0), temp.path().join("trunc.sqlite"))?;

    let res = engine
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/truncated.bin"),
            filename: Some("truncated.bin".to_string()),
            ..Default::default()
        })
        .await;
    let _ = stop_tx.send(());
    assert!(
        res.is_err(),
        "truncated single-stream download must fail when GET Content-Length mismatches"
    );
    Ok(())
}

#[tokio::test]
async fn late_disk_collision_increments_without_nested_suffixes(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = Bytes::from(vec![0x55u8; 8 * 1024]);
    let payload_len = payload.len();
    let app = Router::new().route(
        "/report.bin",
        get({
            let p = payload.clone();
            move || async move {
                let mut r = (StatusCode::OK, Body::from(p.clone())).into_response();
                insert_header(r.headers_mut(), CONTENT_LENGTH, &p.len().to_string());
                insert_header(r.headers_mut(), ACCEPT_RANGES, "none");
                r
            }
        })
        .head(move || async move { head_response(payload_len, Some("none"), None) }),
    );
    let (addr, stop_tx) = spawn_router(app).await?;
    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 1, 0);
    std::fs::create_dir_all(&settings.general.download_dir)?;
    std::fs::write(
        settings.general.download_dir.join("report.bin"),
        b"existing0",
    )?;
    let engine = DownloadEngine::new(settings.clone(), temp.path().join("collide.sqlite"))?;

    // Enqueue reserves "report (1).bin". Create it on disk before finalization.
    let queued = engine
        .enqueue_record(DownloadTaskSpec {
            url: format!("http://{addr}/report.bin"),
            filename: Some("report.bin".to_string()),
            ..Default::default()
        })
        .await?;
    assert_eq!(queued.filename, "report (1).bin");
    std::fs::write(
        settings.general.download_dir.join("report (1).bin"),
        b"late-collision",
    )?;

    let (_handle, join) = engine
        .start_persisted_with_cancel(&queued.id, None, || false)
        .await?
        .expect("start queued");
    let done = expect_completed(join.await??);
    assert_eq!(
        done.final_path.file_name().and_then(|n| n.to_str()),
        Some("report (2).bin"),
        "must increment to report (2).bin instead of report (1) (1).bin"
    );
    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adaptive_fallback_recovers_from_428_429_503_and_matches_sha256(
) -> Result<(), Box<dyn std::error::Error>> {
    struct InFlightGuard(Arc<AtomicUsize>);
    impl Drop for InFlightGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[derive(Clone)]
    struct BurstRejectState {
        payload: Bytes,
        in_flight: Arc<AtomicUsize>,
        rejected_428: Arc<AtomicUsize>,
        injected_503: Arc<AtomicBool>,
        injected_429: Arc<AtomicBool>,
    }

    async fn head_ok(State(st): State<BurstRejectState>) -> Response {
        head_response(st.payload.len(), Some("bytes"), Some("\"parrot-iso-v1\""))
    }

    async fn get_burst_limited(
        State(st): State<BurstRejectState>,
        req_headers: HeaderMap,
    ) -> Response {
        let current = st.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        let _guard = InFlightGuard(Arc::clone(&st.in_flight));

        // Simulate bunny.deb.parrot.sh rejecting bursts above 4 concurrent connections with HTTP 428,
        // and inject a transient 503 and 429 once the burst has occurred.
        if current > 4 {
            st.rejected_428.fetch_add(1, Ordering::SeqCst);
            return status_with_retry_after(StatusCode::PRECONDITION_REQUIRED, "0");
        }
        if st.rejected_428.load(Ordering::SeqCst) > 0 {
            if !st.injected_503.swap(true, Ordering::SeqCst) {
                return status_with_retry_after(StatusCode::SERVICE_UNAVAILABLE, "0");
            }
            if !st.injected_429.swap(true, Ordering::SeqCst) {
                return status_with_retry_after(StatusCode::TOO_MANY_REQUESTS, "0");
            }
        }

        tokio::time::sleep(Duration::from_millis(80)).await;

        let total = st.payload.len();
        let Some(range_val) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Some((start, end)) = parse_single_range(range_val, total) else {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        };

        let slice = st.payload.slice(start..=end);
        let slice_len = slice.len();
        let mut resp = Response::new(Body::from(slice));
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
        insert_header(resp.headers_mut(), CONTENT_LENGTH, &slice_len.to_string());
        insert_header(
            resp.headers_mut(),
            CONTENT_RANGE,
            &format!("bytes {start}-{end}/{total}"),
        );
        resp.headers_mut()
            .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        resp.headers_mut()
            .insert(ETAG, HeaderValue::from_static("\"parrot-iso-v1\""));
        resp
    }

    let total_size = 4 * 1024 * 1024;
    let payload = generate_deterministic_payload(total_size);
    let expected_sha = sha256_bytes(&payload);
    let state = BurstRejectState {
        payload,
        in_flight: Arc::new(AtomicUsize::new(0)),
        rejected_428: Arc::new(AtomicUsize::new(0)),
        injected_503: Arc::new(AtomicBool::new(false)),
        injected_429: Arc::new(AtomicBool::new(false)),
    };
    let app = Router::new()
        .route("/parrot.iso", get(get_burst_limited).head(head_ok))
        .with_state(state.clone());
    let (addr, stop_tx) = spawn_router(app).await?;

    let temp = TempDir::new()?;
    let settings = make_settings(&temp, 8, 0);
    let engine = DownloadEngine::new(settings, temp.path().join("adaptive_428.sqlite"))?;

    let outcome = engine
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/parrot.iso"),
            ..Default::default()
        })
        .await?;
    let completed = expect_completed(outcome);
    assert_eq!(completed.total_bytes, total_size as u64);
    assert_eq!(sha256_file(&completed.final_path)?, expected_sha);
    assert!(
        state.rejected_428.load(Ordering::SeqCst) > 0,
        "expected HTTP 428 burst rejections at 8 connections"
    );

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adaptive_fallback_steps_down_to_one_connection_and_handles_one_by_one_and_exhaustion(
) -> Result<(), Box<dyn std::error::Error>> {
    struct InFlightGuard(Arc<AtomicUsize>);
    impl Drop for InFlightGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[derive(Clone)]
    struct SingleConnServerState {
        payload: Bytes,
        in_flight: Arc<AtomicUsize>,
        rejected_428: Arc<AtomicUsize>,
    }

    async fn head_ok(State(st): State<SingleConnServerState>) -> Response {
        head_response(st.payload.len(), Some("bytes"), Some("\"single-cap-v1\""))
    }

    async fn get_single_cap(
        State(st): State<SingleConnServerState>,
        req_headers: HeaderMap,
    ) -> Response {
        let current = st.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        let _guard = InFlightGuard(Arc::clone(&st.in_flight));
        if current > 1 {
            st.rejected_428.fetch_add(1, Ordering::SeqCst);
            return status_with_retry_after(StatusCode::PRECONDITION_REQUIRED, "0");
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
        let total = st.payload.len();
        let Some(range_val) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Some((start, end)) = parse_single_range(range_val, total) else {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        };
        let slice = st.payload.slice(start..=end);
        let slice_len = slice.len();
        let mut resp = Response::new(Body::from(slice));
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
        insert_header(resp.headers_mut(), CONTENT_LENGTH, &slice_len.to_string());
        insert_header(
            resp.headers_mut(),
            CONTENT_RANGE,
            &format!("bytes {start}-{end}/{total}"),
        );
        resp.headers_mut()
            .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        resp.headers_mut()
            .insert(ETAG, HeaderValue::from_static("\"single-cap-v1\""));
        resp
    }

    async fn get_always_428() -> Response {
        status_with_retry_after(StatusCode::PRECONDITION_REQUIRED, "0")
    }

    let total_size = 3 * 1024 * 1024;
    let payload = generate_deterministic_payload(total_size);
    let expected_sha = sha256_bytes(&payload);
    let state = SingleConnServerState {
        payload,
        in_flight: Arc::new(AtomicUsize::new(0)),
        rejected_428: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/single-cap.bin", get(get_single_cap).head(head_ok))
        .route(
            "/always-428.bin",
            get(get_always_428).head(|| async { head_response(1_048_576, Some("bytes"), None) }),
        )
        .with_state(state.clone());
    let (addr, stop_tx) = spawn_router(app).await?;

    // 1) AllAtOnce at 8 connections steps down 8 -> 4 -> 2 -> 1 and completes intact.
    let temp_all = TempDir::new()?;
    let engine_all = DownloadEngine::new(
        make_settings(&temp_all, 8, 0),
        temp_all.path().join("all.sqlite"),
    )?;
    let done_all = expect_completed(
        engine_all
            .download(DownloadTaskSpec {
                url: format!("http://{addr}/single-cap.bin"),
                ..Default::default()
            })
            .await?,
    );
    assert_eq!(done_all.total_bytes, total_size as u64);
    assert_eq!(sha256_file(&done_all.final_path)?, expected_sha);
    assert!(state.rejected_428.load(Ordering::SeqCst) > 0);

    // 2) OneByOne at 8 connections also steps down cleanly and completes intact.
    let temp_obo = TempDir::new()?;
    let mut settings_obo = make_settings(&temp_obo, 8, 0);
    settings_obo.general.spawn_mode = SpawnMode::OneByOne;
    let engine_obo = DownloadEngine::new(settings_obo, temp_obo.path().join("obo.sqlite"))?;
    let done_obo = expect_completed(
        engine_obo
            .download(DownloadTaskSpec {
                url: format!("http://{addr}/single-cap.bin"),
                ..Default::default()
            })
            .await?,
    );
    assert_eq!(done_obo.total_bytes, total_size as u64);
    assert_eq!(sha256_file(&done_obo.final_path)?, expected_sha);

    // 3) Server that always returns 428 even at 1 connection fails cleanly with RateLimited.
    let temp_fail = TempDir::new()?;
    let engine_fail = DownloadEngine::new(
        make_settings(&temp_fail, 2, 0),
        temp_fail.path().join("fail428.sqlite"),
    )?;
    let err = engine_fail
        .download(DownloadTaskSpec {
            url: format!("http://{addr}/always-428.bin"),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err, CoreError::RateLimited { .. }),
        "expected CoreError::RateLimited after single-connection exhaustion, got {err:?}"
    );

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn weak_etag_is_omitted_from_if_range_and_falls_back_to_last_modified(
) -> Result<(), Box<dyn std::error::Error>> {
    #[derive(Clone)]
    struct WeakEtagState {
        payload: Bytes,
        saw_weak_if_range: Arc<AtomicBool>,
        saw_last_modified_if_range: Arc<AtomicBool>,
    }

    async fn head_weak(State(st): State<WeakEtagState>) -> Response {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::OK;
        insert_header(
            resp.headers_mut(),
            CONTENT_LENGTH,
            &st.payload.len().to_string(),
        );
        resp.headers_mut()
            .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        resp.headers_mut()
            .insert(ETAG, HeaderValue::from_static("W/\"weak-etag-1\""));
        resp.headers_mut()
            .insert(LAST_MODIFIED, HeaderValue::from_static(TEST_LAST_MODIFIED));
        resp
    }

    async fn get_weak(State(st): State<WeakEtagState>, req_headers: HeaderMap) -> Response {
        if let Some(if_range) = req_headers
            .get(reqwest::header::IF_RANGE)
            .and_then(|v| v.to_str().ok())
        {
            if if_range.trim().starts_with("W/") || if_range.trim().starts_with("w/") {
                st.saw_weak_if_range.store(true, Ordering::SeqCst);
                let mut resp = Response::new(Body::from(st.payload.clone()));
                *resp.status_mut() = StatusCode::OK;
                insert_header(
                    resp.headers_mut(),
                    CONTENT_LENGTH,
                    &st.payload.len().to_string(),
                );
                return resp;
            }
            if if_range.trim() == TEST_LAST_MODIFIED {
                st.saw_last_modified_if_range.store(true, Ordering::SeqCst);
            }
        }

        let total = st.payload.len();
        let Some(range_val) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Some((start, end)) = parse_single_range(range_val, total) else {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        };
        let slice = st.payload.slice(start..=end);
        let slice_len = slice.len();
        let mut resp = Response::new(Body::from(slice));
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
        insert_header(resp.headers_mut(), CONTENT_LENGTH, &slice_len.to_string());
        insert_header(
            resp.headers_mut(),
            CONTENT_RANGE,
            &format!("bytes {start}-{end}/{total}"),
        );
        resp.headers_mut()
            .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        resp.headers_mut()
            .insert(ETAG, HeaderValue::from_static("W/\"weak-etag-1\""));
        resp.headers_mut()
            .insert(LAST_MODIFIED, HeaderValue::from_static(TEST_LAST_MODIFIED));
        resp
    }

    let payload = generate_deterministic_payload(2 * 1024 * 1024);
    let expected_sha = sha256_bytes(&payload);
    let state = WeakEtagState {
        payload,
        saw_weak_if_range: Arc::new(AtomicBool::new(false)),
        saw_last_modified_if_range: Arc::new(AtomicBool::new(false)),
    };
    let app = Router::new()
        .route("/weak.bin", get(get_weak).head(head_weak))
        .with_state(state.clone());
    let (addr, stop_tx) = spawn_router(app).await?;

    let temp = TempDir::new()?;
    let engine = DownloadEngine::new(make_settings(&temp, 4, 0), temp.path().join("weak.sqlite"))?;
    let done = expect_completed(
        engine
            .download(DownloadTaskSpec {
                url: format!("http://{addr}/weak.bin"),
                ..Default::default()
            })
            .await?,
    );
    assert!(done.segmented);
    assert_eq!(sha256_file(&done.final_path)?, expected_sha);
    assert!(
        !state.saw_weak_if_range.load(Ordering::SeqCst),
        "must never send a weak ETag in If-Range"
    );
    assert!(
        state.saw_last_modified_if_range.load(Ordering::SeqCst),
        "should fall back to Last-Modified in If-Range when ETag is weak"
    );

    let _ = stop_tx.send(());
    Ok(())
}

#[tokio::test]
async fn per_download_speed_limit_max_connections_and_proxy_overrides_apply(
) -> Result<(), Box<dyn std::error::Error>> {
    let payload = generate_deterministic_payload(2 * 1024 * 1024);
    let expected_sha = sha256_bytes(&payload);
    let (addr, _metrics, stop_main) = spawn_test_server(payload).await?;

    // 1. Per-download max_connections=1 overrides global max_connections=8 (single initial segment).
    let temp = TempDir::new()?;
    let engine = DownloadEngine::new(make_settings(&temp, 8, 0), temp.path().join("opts.sqlite"))?;
    let done_single = expect_completed(
        engine
            .download(DownloadTaskSpec {
                url: format!("http://{addr}/payload.bin"),
                filename: Some("one.bin".to_string()),
                max_connections: Some(1),
                ..Default::default()
            })
            .await?,
    );
    assert_eq!(done_single.peak_connections, 1);
    assert_eq!(sha256_file(&done_single.final_path)?, expected_sha);

    // 2. Per-download speed limit throttles THIS download without mutating global throttle.
    let small_payload = generate_deterministic_payload(128 * 1024);
    let (small_addr, _small_metrics, stop_small) = spawn_test_server(small_payload).await?;

    let t_start = Instant::now();
    let _ = expect_completed(
        engine
            .download(DownloadTaskSpec {
                url: format!("http://{small_addr}/payload.bin"),
                filename: Some("slow.bin".to_string()),
                bandwidth_limit_kbps: Some(256),
                max_connections: Some(1),
                ..Default::default()
            })
            .await?,
    );
    assert!(
        t_start.elapsed() >= Duration::from_millis(300),
        "per-download 256 KB/s limit should throttle 128 KiB (~500ms), took {:?}",
        t_start.elapsed()
    );

    // Verify an unthrottled download on the same engine stays fast (global throttle untouched).
    let t_fast = Instant::now();
    let _ = expect_completed(
        engine
            .download(DownloadTaskSpec {
                url: format!("http://{small_addr}/payload.bin"),
                filename: Some("fast.bin".to_string()),
                max_connections: Some(1),
                ..Default::default()
            })
            .await?,
    );
    assert!(
        t_fast.elapsed() < Duration::from_millis(380),
        "global throttle must remain unlimited after per-download override, took {:?}",
        t_fast.elapsed()
    );

    // 3. Per-download proxy override (Direct = ProxyMode::None) bypasses an unreachable global proxy.
    let unused_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let dead_port = unused_listener.local_addr()?.port();
    drop(unused_listener);

    let mut bad_proxy_settings = make_settings(&temp, 4, 0);
    bad_proxy_settings.proxy = rustdownload_core::ProxySettings {
        mode: rustdownload_core::ProxyMode::Http,
        host: "127.0.0.1".to_string(),
        port: dead_port,
        auth: None,
    };
    let proxied_engine = DownloadEngine::new(
        bad_proxy_settings,
        temp.path().join("proxy_override.sqlite"),
    )?;

    // Inheriting broken global proxy must fail.
    let inherited = proxied_engine
        .download(DownloadTaskSpec {
            url: format!("http://{small_addr}/payload.bin"),
            filename: Some("inherit.bin".to_string()),
            ..Default::default()
        })
        .await;
    assert!(
        inherited.is_err(),
        "inheriting unreachable global proxy must fail"
    );

    // Overriding with Direct (ProxyMode::None) must succeed cleanly!
    let direct = expect_completed(
        proxied_engine
            .download(DownloadTaskSpec {
                url: format!("http://{small_addr}/payload.bin"),
                filename: Some("direct.bin".to_string()),
                proxy: Some(rustdownload_core::ProxySettings {
                    mode: rustdownload_core::ProxyMode::None,
                    host: String::new(),
                    port: 0,
                    auth: None,
                }),
                ..Default::default()
            })
            .await?,
    );
    assert_eq!(direct.total_bytes, 128 * 1024);

    let _ = stop_main.send(());
    let _ = stop_small.send(());
    Ok(())
}
