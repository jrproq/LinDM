use std::fs::OpenOptions;

use rusqlite::Connection;

use super::recovery::*;
use super::segments::*;
use super::worker::*;
use super::*;

#[test]
fn sanitize_download_id_restricts_to_safe_charset() {
    assert_eq!(
        sanitize_download_id("dl-123_ABC").as_deref(),
        Some("dl-123_ABC")
    );
    assert_eq!(
        sanitize_download_id("../../etc/passwd").as_deref(),
        Some("etcpasswd")
    );
    assert_eq!(sanitize_download_id("../.."), None);
    assert_eq!(sanitize_download_id("   "), None);
    let long = "a".repeat(200);
    assert_eq!(sanitize_download_id(&long).map(|s| s.len()), Some(128));
}

#[cfg(target_os = "linux")]
#[test]
fn preallocate_part_file_preserves_existing_prefix_and_handles_errors() {
    use rustix::io::Errno;
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;

    let dir = tempfile::tempdir().unwrap();

    let existing_path = dir.path().join("existing.part");
    {
        let mut f = open_part_file_create(&existing_path).unwrap();
        f.write_all(b"header-bytes-intact").unwrap();
        preallocate_part_file(&f, &existing_path, 128 * 1024, false).unwrap();
        let meta = f.metadata().unwrap();
        assert_eq!(meta.len(), 128 * 1024);
        assert!(meta.blocks() * 512 >= 128 * 1024);
    }
    let data = std::fs::read(&existing_path).unwrap();
    assert_eq!(&data[..19], b"header-bytes-intact");

    for errno in [Errno::OPNOTSUPP, Errno::NOSYS, Errno::INVAL] {
        let p = dir
            .path()
            .join(format!("fallback-{}.part", errno.raw_os_error()));
        let f = open_part_file_create(&p).unwrap();
        handle_fallocate_result(Err(errno), &f, &p, 64 * 1024, true).unwrap();
        assert_eq!(f.metadata().unwrap().len(), 64 * 1024);
        assert!(p.exists());
    }

    let new_path = dir.path().join("enospc-new.part");
    {
        let f = open_part_file_create(&new_path).unwrap();
        let err =
            handle_fallocate_result(Err(Errno::NOSPC), &f, &new_path, 64 * 1024, true).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOSPC));
    }
    assert!(
        !new_path.exists(),
        "newly created 0-byte .part file must be removed on ENOSPC"
    );

    let keep_path = dir.path().join("enospc-existing.part");
    {
        let mut f = open_part_file_create(&keep_path).unwrap();
        f.write_all(b"resume-data").unwrap();
        let err = handle_fallocate_result(Err(Errno::NOSPC), &f, &keep_path, 64 * 1024, false)
            .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOSPC));
    }
    assert_eq!(std::fs::read(&keep_path).unwrap(), b"resume-data");
}

#[test]
fn publish_locked_throttles_routine_commits_and_flushes_state_transitions() {
    let initial = vec![SegmentSnapshot {
        segment_id: 0,
        start_byte: 0,
        written_byte: 0,
        end_byte: 1024 * 1024,
        completed: false,
    }];
    let (tx, mut rx) = watch::channel(make_progress(
        "dl-throttle-pub",
        0,
        Some(1024 * 1024),
        initial.clone(),
        PersistedStatus::Downloading,
        false,
    ));
    let coord = Coordinator::new("dl-throttle-pub".into(), Some(1024 * 1024), &initial, tx);

    let work = coord.acquire_work().unwrap();
    assert!(rx.has_changed().unwrap());
    let _ = rx.borrow_and_update();

    assert!(!coord.commit_chunk_write(work, 4096));
    assert!(
        !rx.has_changed().unwrap(),
        "routine commit within 50ms of previous publish should be throttled"
    );

    assert!(coord.commit_chunk_write(work, 1024 * 1024 - 4096));
    assert!(
        rx.has_changed().unwrap(),
        "segment completion transition must publish immediately"
    );
    assert_eq!(rx.borrow_and_update().downloaded_bytes, 1024 * 1024);
}

#[test]
fn claim_chunk_write_does_not_mark_completed_before_commit() {
    let initial = vec![SegmentSnapshot {
        segment_id: 0,
        start_byte: 0,
        written_byte: 0,
        end_byte: 64 * 1024,
        completed: false,
    }];
    let (tx, _rx) = watch::channel(make_progress(
        "dl-claim",
        0,
        Some(64 * 1024),
        initial.clone(),
        PersistedStatus::Downloading,
        false,
    ));
    let coord = Coordinator::new("dl-claim".into(), Some(64 * 1024), &initial, tx);
    let work = coord.acquire_work().unwrap();

    match coord.claim_chunk_write(work, 64 * 1024) {
        ChunkPlan::Write {
            offset: 0,
            len: 65536,
            remaining_after: 0,
        } => {}
        _ => panic!("expected full write plan"),
    }

    assert!(matches!(
        coord.claim_chunk_write(work, 1024),
        ChunkPlan::Done
    ));
    assert!(
        !coord.is_all_complete(),
        "claim_chunk_write must not mark segment Completed before pwrite commits"
    );
    assert!(!coord.snapshot_segments()[0].completed);

    assert!(coord.commit_chunk_write(work, 64 * 1024));
    assert!(coord.is_all_complete());
    assert!(coord.snapshot_segments()[0].completed);
}

#[test]
fn work_stealing_uses_2mb_threshold_and_page_aligns_midpoint() {
    let small = vec![SegmentSnapshot {
        segment_id: 0,
        start_byte: 0,
        written_byte: 0,
        end_byte: 1536 * 1024,
        completed: false,
    }];
    let (tx1, _rx1) = watch::channel(make_progress(
        "dl-small",
        0,
        Some(1536 * 1024),
        small.clone(),
        PersistedStatus::Downloading,
        false,
    ));
    let coord1 = Coordinator::new("dl-small".into(), Some(1536 * 1024), &small, tx1);
    let _w0 = coord1.acquire_work().unwrap();
    assert!(
        coord1.acquire_work().is_none(),
        "segment with 1.5 MiB remaining must not be stolen when threshold is 2 MiB"
    );

    let large = vec![SegmentSnapshot {
        segment_id: 0,
        start_byte: 0,
        written_byte: 0,
        end_byte: 5 * 1024 * 1024,
        completed: false,
    }];
    let (tx2, _rx2) = watch::channel(make_progress(
        "dl-large",
        0,
        Some(5 * 1024 * 1024),
        large.clone(),
        PersistedStatus::Downloading,
        false,
    ));
    let coord2 = Coordinator::new("dl-large".into(), Some(5 * 1024 * 1024), &large, tx2);
    let w0 = coord2.acquire_work().unwrap();
    let _ = coord2.claim_chunk_write(w0, 1234);

    let stolen = coord2
        .acquire_work()
        .expect("expected 5 MiB segment to be stolen");
    let snaps = coord2.snapshot_segments();
    let stolen_seg = snaps.iter().find(|s| s.segment_id == stolen).unwrap();
    assert_eq!(
        stolen_seg.start_byte % 4096,
        0,
        "stolen midpoint {} must be 4096-byte page-aligned",
        stolen_seg.start_byte
    );
    assert!(stolen_seg.start_byte > 1234);
}

#[test]
fn coordinator_dirty_gen_tracks_mutations_and_skips_unchanged() {
    let initial = vec![SegmentSnapshot {
        segment_id: 0,
        start_byte: 0,
        written_byte: 0,
        end_byte: 4 * 1024 * 1024,
        completed: false,
    }];
    let (tx, _rx) = watch::channel(make_progress(
        "dl-dirty",
        0,
        Some(4 * 1024 * 1024),
        initial.clone(),
        PersistedStatus::Downloading,
        false,
    ));
    let coord = Coordinator::with_steal_config(
        "dl-dirty".into(),
        Some(4 * 1024 * 1024),
        &initial,
        tx,
        1024 * 1024,
        Duration::from_secs(2),
    );

    assert!(coord.snapshot_if_dirty(0).is_none());

    let w0 = coord.acquire_work().unwrap();
    assert!(coord.snapshot_if_dirty(0).is_none());

    let _ = coord.claim_chunk_write(w0, 4096);
    assert!(!coord.commit_chunk_write(w0, 4096));
    let (gen1, snaps1) = coord.snapshot_if_dirty(0).expect("commit must dirty state");
    assert_eq!(snaps1[0].written_byte, 4096);
    assert!(coord.snapshot_if_dirty(gen1).is_none());

    let _w1 = coord.acquire_work().expect("steal should succeed");
    let (gen2, snaps2) = coord
        .snapshot_if_dirty(gen1)
        .expect("steal must dirty state");
    assert_ne!(gen2, gen1);
    assert_eq!(snaps2.len(), 2);
    assert!(coord.snapshot_if_dirty(gen2).is_none());
}

#[test]
fn save_segments_and_status_upserts_existing_and_stolen_segments() {
    let store = CheckpointStore::open_in_memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let rec = PersistedDownload {
        id: "dl-upsert".to_string(),
        url: "http://example.test/file.bin".to_string(),
        final_url: "http://example.test/file.bin".to_string(),
        filename: "file.bin".to_string(),
        dest_path: dir.path().join("file.bin"),
        part_path: dir.path().join("dl-upsert.part"),
        total_size: Some(4 * 1024 * 1024),
        accept_ranges: true,
        etag: Some("\"v1\"".to_string()),
        last_modified: None,
        category: None,
        referer: None,
        user_agent: None,
        cookies: None,
        expected_checksum: None,
        last_error: None,
        status: PersistedStatus::Downloading,
        created_at: 0,
        updated_at: 0,
        options: DownloadOptions::default(),
        segments: vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: 4 * 1024 * 1024,
            completed: false,
        }],
    };
    store.save_download(&rec).unwrap();

    let updated = vec![
        SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 256 * 1024,
            end_byte: 2 * 1024 * 1024,
            completed: false,
        },
        SegmentSnapshot {
            segment_id: 1,
            start_byte: 2 * 1024 * 1024,
            written_byte: 2 * 1024 * 1024 + 4096,
            end_byte: 4 * 1024 * 1024,
            completed: false,
        },
    ];
    store
        .save_segments_and_status("dl-upsert", PersistedStatus::Downloading, &updated)
        .unwrap();

    let loaded = store.load_download("dl-upsert").unwrap();
    assert_eq!(loaded.segments, updated);
}

#[test]
fn build_initial_segments_decoupled_from_steal_threshold() {
    let segs = build_initial_segments(Some(1024 * 1024), true, 4, SpawnMode::AllAtOnce);
    assert_eq!(segs.len(), 2);
    assert_eq!(
        segs[0].end_byte - segs[0].start_byte,
        MIN_INITIAL_SEGMENT_BYTES
    );
    assert_eq!(
        segs[1].end_byte - segs[1].start_byte,
        MIN_INITIAL_SEGMENT_BYTES
    );
}

#[test]
fn work_stealing_prioritizes_longest_idle_stalled_segment_and_clamps_concurrent_shrink() {
    let initial = vec![
        SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: 8 * 1024 * 1024,
            completed: false,
        },
        SegmentSnapshot {
            segment_id: 1,
            start_byte: 8 * 1024 * 1024,
            written_byte: 8 * 1024 * 1024,
            end_byte: 12 * 1024 * 1024,
            completed: false,
        },
        SegmentSnapshot {
            segment_id: 2,
            start_byte: 12 * 1024 * 1024,
            written_byte: 12 * 1024 * 1024,
            end_byte: 13 * 1024 * 1024 + 512 * 1024,
            completed: false,
        },
    ];
    let (tx, _rx) = watch::channel(make_progress(
        "dl-stall-prio",
        0,
        Some(13 * 1024 * 1024 + 512 * 1024),
        initial.clone(),
        PersistedStatus::Downloading,
        false,
    ));
    let coord = Coordinator::with_steal_config(
        "dl-stall-prio".into(),
        Some(13 * 1024 * 1024 + 512 * 1024),
        &initial,
        tx,
        1024 * 1024,
        Duration::from_secs(2),
    );

    let w0 = coord.acquire_work().unwrap();
    let w1 = coord.acquire_work().unwrap();
    let w2 = coord.acquire_work().unwrap();
    assert_eq!((w0, w1, w2), (0, 1, 2));

    {
        let mut guard = coord.state.lock().unwrap();
        let now = Instant::now();
        guard.segments[0].last_activity = now;
        guard.segments[1].last_activity = now - Duration::from_secs(3);
        guard.segments[2].last_activity = now - Duration::from_secs(6);
    }

    let steal1 = coord.acquire_work().unwrap();
    let snaps = coord.snapshot_segments();
    let s1 = snaps.iter().find(|s| s.segment_id == steal1).unwrap();
    assert!(
        s1.start_byte > 12 * 1024 * 1024 && s1.end_byte == 13 * 1024 * 1024 + 512 * 1024,
        "expected steal from longest-idle seg 2, got {s1:?}"
    );

    let steal2 = coord.acquire_work().unwrap();
    let snaps = coord.snapshot_segments();
    let s2 = snaps.iter().find(|s| s.segment_id == steal2).unwrap();
    assert!(
        s2.start_byte > 8 * 1024 * 1024 && s2.end_byte == 12 * 1024 * 1024,
        "expected steal from second longest-idle seg 1, got {s2:?}"
    );

    let seg2_end = snaps.iter().find(|s| s.segment_id == 2).unwrap().end_byte;
    let near_end_len = (seg2_end - 12 * 1024 * 1024 - 100) as usize;
    assert!(matches!(
        coord.claim_chunk_write(2, near_end_len),
        ChunkPlan::Write { len, .. } if len == near_end_len
    ));
    assert!(matches!(
        coord.claim_chunk_write(2, 4096),
        ChunkPlan::Write { len: 100, .. }
    ));
    assert!(matches!(coord.claim_chunk_write(2, 4096), ChunkPlan::Done));
}

#[tokio::test]
async fn flush_write_buf_reuses_capacity_via_mem_take() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("buf.part");
    let file = Arc::new(open_part_file_create(&path).unwrap());

    let mut buf = Vec::with_capacity(WRITE_BUFFER_BYTES);
    buf.extend_from_slice(&[0xABu8; 4096]);
    let initial_cap = buf.capacity();

    let written = flush_write_buf(&file, &mut buf, 0).await.unwrap();
    assert_eq!(written, 4096);
    assert!(buf.is_empty());
    assert_eq!(
        buf.capacity(),
        initial_cap,
        "buffer capacity must be returned intact for reuse"
    );
    assert_eq!(std::fs::read(&path).unwrap(), vec![0xABu8; 4096]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn download_segment_loop_flushes_buffer_and_retries_on_stall_timeout() {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let total_size = 64 * 1024usize;
    let payload: Vec<u8> = (0..total_size).map(|i| (i % 251) as u8).collect();
    let attempts = Arc::new(AtomicUsize::new(0));
    let retry_start = Arc::new(AtomicU64::new(u64::MAX));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let payload_srv = payload.clone();
    let attempts_srv = attempts.clone();
    let retry_start_srv = retry_start.clone();

    let srv = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let payload = payload_srv.clone();
            let attempts = attempts_srv.clone();
            let retry_start = retry_start_srv.clone();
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
                let range = text
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("range").then(|| v.trim())
                    })
                    .unwrap();
                let spec = range.strip_prefix("bytes=").unwrap();
                let (s_str, e_str) = spec.split_once('-').unwrap();
                let start: usize = s_str.parse().unwrap();
                let end: usize = e_str.parse().unwrap();
                let len = end - start + 1;

                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {len}\r\nContent-Range: bytes {start}-{end}/{total_size}\r\nETag: \"stall-v1\"\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(hdr.as_bytes()).await;

                if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = stream.write_all(&payload[start..start + 16 * 1024]).await;
                    let _ = stream.flush().await;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    return;
                }
                retry_start.store(start as u64, Ordering::SeqCst);
                let _ = stream.write_all(&payload[start..=end]).await;
                let _ = stream.flush().await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let part_path = dir.path().join("stall.part");
    let file = Arc::new(open_part_file_create(&part_path).unwrap());
    preallocate_part_file(&file, &part_path, total_size as u64, true).unwrap();

    let initial = vec![SegmentSnapshot {
        segment_id: 0,
        start_byte: 0,
        written_byte: 0,
        end_byte: total_size as u64,
        completed: false,
    }];
    let (tx, _rx) = watch::channel(make_progress(
        "dl-stall",
        0,
        Some(total_size as u64),
        initial.clone(),
        PersistedStatus::Downloading,
        false,
    ));
    let coord = Arc::new(Coordinator::new(
        "dl-stall".into(),
        Some(total_size as u64),
        &initial,
        tx,
    ));
    let work = coord.acquire_work().unwrap();
    let settings = Settings::default();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let url = format!("http://{addr}/stall.bin");
    let mut ctx = WorkerContext {
        shared: Arc::new(WorkerShared {
            client: build_http_client(&settings).unwrap(),
            settings,
            options: ProbeOptions::default(),
            origin_url: url.clone(),
            url,
            expected_total_size: Some(total_size as u64),
            expected_etag: Some("\"stall-v1\"".to_string()),
            expected_last_modified: None,
            if_range: Some("\"stall-v1\"".to_string()),
            file,
            coordinator: coord.clone(),
            host_gate: Arc::new(HostGate::new(1)),
            throttle: DownloadThrottle::new(BandwidthThrottle::new(0), BandwidthThrottle::new(0)),
            max_workers: AtomicUsize::new(1),
            stall_timeout: Duration::from_millis(150),
            fallback_single_stream: AtomicBool::new(false),
        }),
        cancel_rx,
    };
    let mut write_buf = Vec::with_capacity(WRITE_BUFFER_BYTES);

    let outcome = download_segment_loop(&mut ctx, work, 0, &mut write_buf)
        .await
        .unwrap();
    assert!(matches!(outcome, SegmentOutcome::Finished));
    assert!(coord.is_all_complete());
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        retry_start.load(Ordering::SeqCst),
        16 * 1024,
        "buffered 16 KiB must be flushed before stall-timeout retry"
    );
    assert_eq!(std::fs::read(&part_path).unwrap(), payload);

    srv.abort();
}

#[test]
fn host_key_normalizes_case_and_default_ports() {
    assert_eq!(
        HostKey::from_url("http://Example.COM/a.bin"),
        HostKey::from_url("http://example.com:80/b.bin")
    );
    assert_eq!(
        HostKey::from_url("https://CDN.Example.ORG/a.bin"),
        HostKey::from_url("https://cdn.example.org:443/b.bin")
    );
    assert_ne!(
        HostKey::from_url("http://example.com:8080/a.bin"),
        HostKey::from_url("http://example.com/a.bin")
    );
}

#[test]
fn host_rate_limiter_prunes_idle_entries_above_128_hosts() {
    let limiter = HostRateLimiter::new();

    let pinned = limiter.gate_for("https://pinned.example.test/file", 4);
    {
        let cooling = limiter.gate_for("https://cooling.example.test/file", 4);
        cooling.record_rate_limit(Some(Duration::from_secs(60)));
    }

    for i in 0..127 {
        let _ = limiter.gate_for(&format!("https://idle-{i}.example.test/file"), 4);
    }
    let map = limiter.hosts.lock().unwrap();
    assert_eq!(
        map.len(),
        3,
        "expected prune at >128 to leave only pinned, cooling, and the newly inserted host"
    );
    assert!(map.contains_key(&HostKey::from_url("https://pinned.example.test/file")));
    assert!(map.contains_key(&HostKey::from_url("https://cooling.example.test/file")));
    assert!(map.contains_key(&HostKey::from_url("https://idle-126.example.test/file")));
    drop(map);
    drop(pinned);
}

#[test]
fn aimd_md_debounces_within_1s_and_extends_cooldown_max() {
    let gate = HostGate::new(8);
    let t0 = Instant::now();

    gate.record_rate_limit_at(Some(Duration::from_secs(1)), t0);
    {
        let g = gate.state.lock().unwrap();
        assert_eq!(g.cwnd, 4);
        assert_eq!(g.consecutive_429s, 1);
        assert_eq!(g.cooldown_until, Some(t0 + Duration::from_secs(1)));
    }

    gate.record_rate_limit_at(
        Some(Duration::from_secs(3)),
        t0 + Duration::from_millis(100),
    );
    gate.record_rate_limit_at(
        Some(Duration::from_secs(1)),
        t0 + Duration::from_millis(200),
    );
    {
        let g = gate.state.lock().unwrap();
        assert_eq!(g.cwnd, 4, "1s debounce must suppress sibling cwnd collapse");
        assert_eq!(g.consecutive_429s, 1);
        assert_eq!(
            g.cooldown_until,
            Some(t0 + Duration::from_millis(100) + Duration::from_secs(3)),
            "cooldown_until must keep max(existing, retry_at)"
        );
    }

    gate.record_rate_limit_at(Some(Duration::from_secs(1)), t0 + Duration::from_secs(2));
    {
        let g = gate.state.lock().unwrap();
        assert_eq!(g.cwnd, 2);
        assert_eq!(g.consecutive_429s, 2);
    }
}

#[test]
fn aimd_ai_waits_for_cooldown_and_5s_holdoff_then_ramps_by_completions_and_4mib() {
    let gate = HostGate::new(4);
    let t0 = Instant::now();

    gate.record_rate_limit_at(Some(Duration::from_secs(2)), t0);
    assert_eq!(gate.state.lock().unwrap().cwnd, 2);

    gate.record_clean_completion_at(t0 + Duration::from_secs(1));
    gate.record_clean_completion_at(t0 + Duration::from_secs(1));
    assert_eq!(gate.state.lock().unwrap().cwnd, 2);
    gate.record_clean_completion_at(t0 + Duration::from_secs(4));
    gate.record_clean_completion_at(t0 + Duration::from_secs(4));
    assert_eq!(gate.state.lock().unwrap().cwnd, 2);

    let t_ok = t0 + Duration::from_secs(5);
    gate.record_clean_completion_at(t_ok);
    assert_eq!(gate.state.lock().unwrap().cwnd, 2);
    gate.record_clean_completion_at(t_ok);
    assert_eq!(gate.state.lock().unwrap().cwnd, 3);

    gate.record_clean_bytes_at(12 * 1024 * 1024, t_ok);
    assert_eq!(gate.state.lock().unwrap().cwnd, 4);
    gate.record_clean_completion_at(t_ok);
    assert_eq!(gate.state.lock().unwrap().cwnd, 4);
}

#[tokio::test]
async fn host_permit_drop_wakes_other_waiters_even_when_sibling_cancels() {
    let gate = Arc::new(HostGate::new(1));
    let (_c0_tx, mut c0_rx) = watch::channel(false);
    let p0 = gate.acquire(&mut c0_rx).await.unwrap();

    let (c1_tx, mut c1_rx) = watch::channel(false);
    let (_c2_tx, mut c2_rx) = watch::channel(false);

    let g1 = Arc::clone(&gate);
    let t1 = tokio::spawn(async move { g1.acquire(&mut c1_rx).await.is_some() });
    let g2 = Arc::clone(&gate);
    let t2 = tokio::spawn(async move { g2.acquire(&mut c2_rx).await.is_some() });

    tokio::time::sleep(Duration::from_millis(20)).await;

    let _ = c1_tx.send(true);
    drop(p0);

    let got1 = tokio::time::timeout(Duration::from_secs(1), t1)
        .await
        .unwrap()
        .unwrap();
    let got2 = tokio::time::timeout(Duration::from_secs(1), t2)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !got1 || got2,
        "remaining non-cancelled waiter must not deadlock"
    );
    assert!(
        got2,
        "waiter 2 must acquire permit after drop + notify_waiters"
    );
}

#[test]
fn retry_transient_fs_behavior_by_platform() {
    let mut attempts = 0usize;
    let out = retry_transient_fs(|| {
        attempts += 1;
        if attempts < 3 {
            Err(std::io::Error::new(
                ErrorKind::PermissionDenied,
                "scan lock",
            ))
        } else {
            Ok(42usize)
        }
    });
    #[cfg(windows)]
    {
        assert_eq!(out.ok(), Some(42));
        assert_eq!(attempts, 3);
    }
    #[cfg(not(windows))]
    {
        assert!(out.is_err());
        assert_eq!(attempts, 1);
    }
}

#[test]
fn zone_identifier_ads_path_rejects_stream_escapes_and_empty_names() {
    assert!(zone_identifier_ads_path(Path::new("/tmp/downloaded.bin")).is_ok());
    assert!(zone_identifier_ads_path(Path::new("/tmp/file.exe:evil")).is_err());
    assert!(zone_identifier_ads_path(Path::new("")).is_err());
    assert!(zone_identifier_ads_path(Path::new("/")).is_err());
}

#[test]
fn host_gate_ai_active_skips_unthrottled_and_reactivates_on_cap_increase() {
    let gate = HostGate::new(4);
    assert!(!gate.ai_active.load(Ordering::Acquire));
    gate.record_clean_bytes(8 * 1024 * 1024);
    assert_eq!(gate.state.lock().unwrap().clean_bytes_accum, 0);

    let t0 = Instant::now();
    gate.record_rate_limit_at(Some(Duration::from_secs(1)), t0);
    assert!(gate.ai_active.load(Ordering::Acquire));
    assert_eq!(gate.state.lock().unwrap().cwnd, 2);

    let t_ok = t0 + Duration::from_secs(6);
    gate.record_clean_bytes_at(24 * 1024 * 1024, t_ok);
    assert_eq!(gate.state.lock().unwrap().cwnd, 4);
    assert!(!gate.ai_active.load(Ordering::Acquire));

    gate.update_max_cap(6);
    assert!(gate.ai_active.load(Ordering::Acquire));
}

#[test]
fn aimd_learns_soft_cap_when_ai_probe_hits_server_ceiling() {
    let gate = HostGate::new(8);
    let t0 = Instant::now();

    // Initial burst at 8 -> halves to 4.
    let step1 = gate.record_rate_limit_at(Some(Duration::from_secs(1)), t0);
    assert!(step1.stepped_down);
    assert_eq!(step1.cwnd, 4);
    assert!(!step1.hit_ai_probe);

    // After holdoff, 4 clean completions probe 4 -> 5.
    let t1 = t0 + Duration::from_secs(6);
    for _ in 0..4 {
        gate.record_clean_completion_at(t1);
    }
    assert_eq!(gate.current_cwnd(), 5);

    // Rejection immediately on the probed concurrency 5 learns soft_cap = 4.
    let step2 = gate.record_rate_limit_at(Some(Duration::from_secs(1)), t1);
    assert!(step2.hit_ai_probe);
    assert_eq!(gate.state.lock().unwrap().soft_cap, Some(4));
    assert_eq!(step2.cwnd, 2);

    // Subsequent clean bytes ramp back up to 4 and stop there without probing 5 again.
    let t2 = t1 + Duration::from_secs(6);
    gate.record_clean_bytes_at(64 * 1024 * 1024, t2);
    assert_eq!(gate.current_cwnd(), 4);
    assert!(!gate.ai_active.load(Ordering::Acquire));
}

#[test]
fn copy_file_buffered_copies_multi_chunk_payload() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let src_path = dir.path().join("src.part");
    let dst_path = dir.path().join("dst.bin");
    let payload: Vec<u8> = (0..(WRITE_BUFFER_BYTES * 2 + 1234))
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(&src_path, &payload)?;

    let mut src = File::open(&src_path)?;
    let mut dst = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dst_path)?;
    let copied = copy_file_buffered(&mut src, &mut dst)?;
    assert_eq!(copied as usize, payload.len());
    assert_eq!(std::fs::read(&dst_path)?, payload);
    Ok(())
}

#[test]
fn fit_filename_reserves_collision_suffix_and_avoids_reserved_stem() {
    let fitted = fit_filename_with_dir_units(212, "CONaaaa.abcdefghijklmno");
    assert!(fitted.encode_utf16().count() <= 19);
    assert!(!fitted.eq_ignore_ascii_case("CON.abcdefghijklmno"));
    let numbered = numbered_filename(&fitted, 9999);
    assert!(212 + 1 + numbered.encode_utf16().count() <= 240);
}

#[test]
fn fit_filename_truncates_cleanly_when_dir_units_at_or_above_216() {
    let long_name = format!("{}.zip", "a".repeat(80));

    // dir_units = 216 -> budget = 240 - 217 - 8 = 15 (< 16 previously skipped truncation!)
    let fitted_216 = fit_filename_with_dir_units(216, &long_name);
    assert!(!fitted_216.is_empty());
    assert!(
        216 + 1 + numbered_filename(&fitted_216, 9999).encode_utf16().count() <= 240,
        "dir_units=216 must fit within 240 with collision suffix, got {fitted_216:?}"
    );

    // dir_units = 225 -> budget = 6
    let fitted_225 = fit_filename_with_dir_units(225, &long_name);
    assert!(!fitted_225.is_empty());
    assert!(
        fitted_225.encode_utf16().count() <= 6,
        "dir_units=225 should cap to 6 units, got {fitted_225:?}"
    );

    // dir_units = 235 -> budget = 0, raw_remaining = 4
    let fitted_235 = fit_filename_with_dir_units(235, &long_name);
    assert!(!fitted_235.is_empty());
    assert!(
        235 + 1 + fitted_235.encode_utf16().count() <= 240,
        "dir_units=235 should cap to remaining 4 units, got {fitted_235:?}"
    );

    // dir_units = 250 -> extreme nesting still produces a minimal non-empty name
    let fitted_250 = fit_filename_with_dir_units(250, &long_name);
    assert_eq!(fitted_250.encode_utf16().count(), 1);

    // Multi-byte UTF-8 under 1-unit budget must never produce empty string
    let fitted_mb = fit_filename_with_dir_units(250, "日本語ファイル.bin");
    assert!(!fitted_mb.is_empty());
}

#[cfg(windows)]
#[test]
fn zone_identifier_ads_created_on_ntfs_temp_file() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let file_path = dir.path().join("downloaded.bin");
    std::fs::write(&file_path, b"payload")?;

    apply_zone_identifier(
        &file_path,
        "https://downloads.example.org/file.bin\r\nZoneId=0",
        Some("https://ref.example.org/page"),
    )?;

    let mut ads = file_path.as_os_str().to_os_string();
    ads.push(":Zone.Identifier");
    let content = std::fs::read_to_string(PathBuf::from(ads))?;
    assert_eq!(
        content,
        "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://downloads.example.org/file.binZoneId=0\r\nReferrerUrl=https://ref.example.org/page\r\n"
    );
    Ok(())
}

#[test]
fn sqlite_migration_adds_missing_columns_and_url_update_enforces_state() -> Result<(), CoreError> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("legacy.sqlite");
    {
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(
            "
            CREATE TABLE downloads (
                id TEXT PRIMARY KEY,
                url TEXT NOT NULL,
                final_url TEXT NOT NULL,
                filename TEXT NOT NULL,
                dest_path TEXT NOT NULL,
                part_path TEXT NOT NULL,
                total_size INTEGER,
                accept_ranges INTEGER NOT NULL,
                etag TEXT,
                last_modified TEXT,
                status TEXT NOT NULL
            );
            INSERT INTO downloads (
                id, url, final_url, filename, dest_path, part_path,
                total_size, accept_ranges, etag, last_modified, status
            ) VALUES (
                'dl-legacy', 'https://old.example.com/a.bin', 'https://old.example.com/a.bin',
                'a.bin', '/tmp/a.bin', '/tmp/dl-legacy.part',
                1024, 1, '\"etag1\"', 'Mon, 01 Jan 2024 00:00:00 GMT', 'paused'
            );
            ",
        )?;
    }

    let store = CheckpointStore::open(&db_path)?;
    let loaded = store.load_download("dl-legacy")?;
    assert_eq!(loaded.id, "dl-legacy");
    assert!(loaded.accept_ranges);
    assert_eq!(loaded.created_at, 0);
    assert_eq!(loaded.updated_at, 0);

    let updated = store.update_download_url("dl-legacy", "https://new.example.com/a.bin")?;
    assert_eq!(updated.url, "https://new.example.com/a.bin");
    assert_eq!(updated.final_url, "https://new.example.com/a.bin");
    assert!(updated.etag.is_none());
    assert!(updated.last_modified.is_none());
    assert!(updated.updated_at > 0);

    assert!(matches!(
        store.update_download_url("dl-legacy", "ftp://bad.example.com/a.bin"),
        Err(CoreError::InvalidUrl(_))
    ));

    store.save_segments_and_status("dl-legacy", PersistedStatus::Completed, &[])?;
    assert!(matches!(
        store.update_download_url("dl-legacy", "https://again.example.com/a.bin"),
        Err(CoreError::InvalidState(_))
    ));
    Ok(())
}

#[tokio::test]
async fn execute_download_missing_part_file_persists_failed_status() -> Result<(), CoreError> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("state.sqlite");
    let store = CheckpointStore::open(&db_path)?;
    let mut settings = Settings::default();
    settings.general.download_dir = dir.path().join("downloads");
    settings.general.temp_dir = dir.path().join("tmp");
    let engine = DownloadEngine::with_store(settings, store.clone())?;

    let missing_part = dir.path().join("tmp").join("dl-missing-part.part");
    let record = PersistedDownload {
        id: "dl-missing-part".to_string(),
        url: "http://127.0.0.1:9/file.bin".to_string(),
        final_url: "http://127.0.0.1:9/file.bin".to_string(),
        filename: "file.bin".to_string(),
        dest_path: dir.path().join("downloads").join("file.bin"),
        part_path: missing_part,
        total_size: Some(1024),
        accept_ranges: true,
        etag: None,
        last_modified: None,
        category: None,
        referer: None,
        user_agent: None,
        cookies: None,
        expected_checksum: None,
        last_error: None,
        status: PersistedStatus::Downloading,
        options: DownloadOptions::default(),
        segments: vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: 1024,
            completed: false,
        }],
        created_at: 1,
        updated_at: 1,
    };
    store.save_download(&record)?;

    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let (progress_tx, progress_rx) = watch::channel(make_progress(
        &record.id,
        0,
        record.total_size,
        record.segments.clone(),
        PersistedStatus::Downloading,
        false,
    ));
    let throttle = DownloadThrottle::new(BandwidthThrottle::new(0), BandwidthThrottle::new(0));
    let (_max_tx, max_rx) = watch::channel(1);
    let client = engine.client.clone();
    let settings = engine.settings.clone();
    let res = engine
        .execute_download(
            record.clone(),
            ProbeOptions::default(),
            throttle,
            client,
            settings,
            max_rx,
            cancel_rx,
            progress_tx,
        )
        .await;

    assert!(res.is_err(), "expected missing .part open to fail");
    let persisted = store.load_download(&record.id)?;
    assert_eq!(
        persisted.status,
        PersistedStatus::Failed,
        "missing .part failure must persist Failed status instead of leaving zombie Downloading"
    );
    assert!(
        persisted
            .last_error
            .as_deref()
            .is_some_and(|e| !e.is_empty()),
        "expected non-empty last_error persisted in SQLite"
    );
    assert_eq!(progress_rx.borrow().status, PersistedStatus::Failed);
    Ok(())
}

#[tokio::test]
async fn enqueue_record_applies_custom_category_subfolder_and_absolute_path(
) -> Result<(), CoreError> {
    let dir = tempfile::tempdir()?;
    let store = CheckpointStore::open(dir.path().join("state.sqlite"))?;
    let custom_abs_music = dir.path().join("external-music");
    let mut settings = Settings::default();
    settings.general.download_dir = dir.path().join("downloads");
    settings.general.temp_dir = dir.path().join("tmp");
    settings.general.create_category_folders = true;
    settings.general.category_folders.videos.folder = "Clips".to_string();
    settings.general.category_folders.music.folder = custom_abs_music.display().to_string();

    let engine = DownloadEngine::with_store(settings, store)?;

    let video = engine
        .enqueue_record(DownloadTaskSpec {
            url: "https://example.org/demo.mp4".to_string(),
            filename: Some("demo.mp4".to_string()),
            ..Default::default()
        })
        .await?;
    assert_eq!(
        video.dest_path,
        dir.path().join("downloads").join("Clips").join("demo.mp4")
    );

    let music = engine
        .enqueue_record(DownloadTaskSpec {
            url: "https://example.org/track.flac".to_string(),
            filename: Some("track.flac".to_string()),
            ..Default::default()
        })
        .await?;
    assert_eq!(music.dest_path, custom_abs_music.join("track.flac"));

    let fallback = engine
        .enqueue_record(DownloadTaskSpec {
            url: "https://example.org/file.dat".to_string(),
            filename: Some("file.dat".to_string()),
            ..Default::default()
        })
        .await?;
    assert_eq!(
        fallback.dest_path,
        dir.path().join("downloads").join("file.dat")
    );
    Ok(())
}

#[tokio::test]
async fn enqueue_record_resolves_custom_save_dir_and_rejects_unsafe_paths() -> Result<(), CoreError>
{
    let dir = tempfile::tempdir()?;
    let store = CheckpointStore::open(dir.path().join("state.sqlite"))?;
    let custom_dir = dir.path().join("arbitrary-target").join("nested");
    let mut settings = Settings::default();
    settings.general.download_dir = dir.path().join("downloads");
    settings.general.temp_dir = dir.path().join("tmp");
    settings.general.create_category_folders = true;

    let engine = DownloadEngine::with_store(settings, store)?;

    // Explicit save_dir overrides both default download_dir and category folder rules.
    let saved = engine
        .enqueue_record(DownloadTaskSpec {
            url: "https://example.org/ubuntu.iso".to_string(),
            filename: Some("ubuntu.iso".to_string()),
            save_dir: Some(custom_dir.clone()),
            ..Default::default()
        })
        .await?;
    assert_eq!(saved.dest_path, custom_dir.join("ubuntu.iso"));

    // Reject relative paths and `..` traversal in save_dir.
    assert!(matches!(
        engine
            .enqueue_record(DownloadTaskSpec {
                url: "https://example.org/a.bin".to_string(),
                save_dir: Some(PathBuf::from("relative/folder")),
                ..Default::default()
            })
            .await,
        Err(CoreError::InvalidConfig {
            field: "save_dir",
            ..
        })
    ));
    assert!(matches!(
        engine
            .enqueue_record(DownloadTaskSpec {
                url: "https://example.org/a.bin".to_string(),
                save_dir: Some(custom_dir.join("..").join("escape")),
                ..Default::default()
            })
            .await,
        Err(CoreError::InvalidConfig {
            field: "save_dir",
            ..
        })
    ));

    Ok(())
}
