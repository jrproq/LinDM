use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, ETAG, IF_RANGE,
    LAST_MODIFIED, RANGE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use lindm_core::{
    build_http_client, probe_url, CheckpointStore, DownloadEngine, DownloadOutcome,
    DownloadTaskSpec, PersistedStatus, ProbeOptions, Settings, SpawnMode, BYTES_PER_KB,
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const PAYLOAD_SIZE: usize = 10 * 1024 * 1024; // 10 MiB
const TEST_ETAG: &str = "\"lindm-test-10mb-v1\"";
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
        // xorshift64* deterministic PRNG so any offset corruption breaks SHA-256.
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
    // Intentionally omit `Accept-Ranges`.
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
    // Intentionally omit `Accept-Ranges` and ignore any `Range` header.
    resp
}

async fn head_method_not_allowed() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn get_skewed_payload(State(state): State<ServerState>, req_headers: HeaderMap) -> Response {
    if let Some(range_val) = req_headers.get(RANGE).and_then(|v| v.to_str().ok()) {
        if let Some((start, _)) = parse_single_range(range_val, state.payload.len()) {
            // Delay the first segment slightly so faster workers finish and steal its tail.
            if start == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
        }
    }
    get_payload(State(state), req_headers).await
}

fn build_router(state: ServerState) -> Router {
    Router::new()
        .route("/payload.bin", get(get_payload).head(head_payload))
        .route("/no-ranges.bin", get(get_no_ranges).head(head_no_ranges))
        .route("/no-head.bin", get(get_payload).head(head_method_not_allowed))
        .route("/skewed.bin", get(get_skewed_payload).head(head_payload))
        .with_state(state)
}

async fn spawn_test_server(
    payload: Bytes,
) -> std::io::Result<(SocketAddr, Arc<ServerMetrics>, oneshot::Sender<()>)> {
    let metrics = Arc::new(ServerMetrics::default());
    let state = ServerState {
        payload,
        metrics: metrics.clone(),
    };
    let app = build_router(state);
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

    Ok((addr, metrics, shutdown_tx))
}

fn make_settings(temp: &TempDir, max_connections: u8, bandwidth_limit_kbps: u64) -> Settings {
    let mut settings = Settings::default();
    settings.general.max_connections = max_connections;
    settings.general.bandwidth_limit_kbps = bandwidth_limit_kbps;
    settings.general.download_dir = temp.path().join("downloads");
    settings.general.temp_dir = temp.path().join("tmp");
    settings.general.preserve_server_mtime = true;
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

    let completed = match outcome {
        DownloadOutcome::Completed(c) => c,
        DownloadOutcome::Paused(p) => panic!("expected completion, got paused: {p:?}"),
    };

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

    // Ensure the temporary .part file was moved into place and cleaned up.
    let part_path = settings
        .general
        .temp_dir
        .join(format!("{}.part", completed.download_id));
    assert!(!part_path.exists(), ".part file should be removed after finalize");

    let _ = shutdown.send(());
}

#[test]
fn pause_at_40_percent_drop_runtime_resume_from_sqlite_matches_sha256() {
    let payload = generate_deterministic_payload(PAYLOAD_SIZE);
    let expected_sha = sha256_bytes(&payload);

    // Run the HTTP test server on an independent runtime thread so it survives
    // dropping the client Tokio runtime completely.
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

    // Phase 1: Start in Runtime #1, pause at ~40%, persist to SQLite, then drop Runtime #1.
    let (download_id, bytes_before_pause, bytes_served_before_pause) = {
        let runtime1 = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();

        let result = runtime1.block_on(async {
            // Pace at 4 MB/s during phase 1 so ~40% is reached deterministically (~1.0s).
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
            (handle.download_id().to_string(), paused.downloaded_bytes, served)
        });

        drop(runtime1);
        result
    };

    // Verify durable SQLite state right after Runtime #1 has been completely dropped.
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

    // Phase 2: Spin up a brand new Runtime #2, resume from SQLite, verify final SHA-256.
    let completed = {
        let runtime2 = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();

        let done = runtime2.block_on(async {
            let settings = make_settings(&temp, 8, 0);
            let engine = DownloadEngine::new(settings, &db_path).unwrap();
            let outcome = engine.resume(&download_id).await.unwrap();
            match outcome {
                DownloadOutcome::Completed(c) => c,
                DownloadOutcome::Paused(p) => {
                    panic!("expected resumed download to complete, got paused: {p:?}")
                }
            }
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

    let completed = match outcome {
        DownloadOutcome::Completed(c) => c,
        DownloadOutcome::Paused(p) => panic!("expected completion, got paused: {p:?}"),
    };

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

    let completed = match outcome {
        DownloadOutcome::Completed(c) => c,
        DownloadOutcome::Paused(p) => panic!("expected completion, got paused: {p:?}"),
    };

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

    let client = build_http_client(&settings).unwrap();
    let url = format!("http://{addr}/no-head.bin");

    // Verify HEAD 405 cleanly falls back to GET Range: bytes=0-0.
    let probe = probe_url(&client, &url, &settings, &ProbeOptions::default())
        .await
        .unwrap();
    assert!(probe.accept_ranges);
    assert_eq!(probe.content_length, Some(PAYLOAD_SIZE as u64));
    assert_eq!(probe.etag.as_deref(), Some(TEST_ETAG));
    assert_eq!(probe.last_modified.as_deref(), Some(TEST_LAST_MODIFIED));
    assert_eq!(probe.filename.as_deref(), Some(TEST_FILENAME));

    // Verify OneByOne spawn mode downloads cleanly and matches SHA-256.
    let db_path = temp.path().join("one_by_one.sqlite");
    let engine = DownloadEngine::new(settings, &db_path).unwrap();
    let outcome = engine
        .download(DownloadTaskSpec {
            url,
            ..Default::default()
        })
        .await
        .unwrap();

    let completed = match outcome {
        DownloadOutcome::Completed(c) => c,
        DownloadOutcome::Paused(p) => panic!("expected completion, got paused: {p:?}"),
    };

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
    let settings = make_settings(&temp, 8, 0);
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

    let completed = match outcome {
        DownloadOutcome::Completed(c) => c,
        DownloadOutcome::Paused(p) => panic!("expected completion, got paused: {p:?}"),
    };

    assert!(
        completed.work_steals > 0,
        "expected dynamic work-stealing to split slow segment, got 0 steals"
    );
    assert_eq!(completed.total_bytes, PAYLOAD_SIZE as u64);
    assert_eq!(sha256_file(&completed.final_path).unwrap(), expected_sha);

    let _ = shutdown.send(());
}
