use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use lindm_core::{PersistedStatus, ProxyAuth, ProxyMode, SegmentSnapshot, Settings, SpawnMode};
use lindm_daemon::{start_server, ServerConfig};
use lindm_ui::{
    format_bytes, format_eta, format_speed, format_status_label, segment_fraction, DaemonClient,
    DaemonEndpoint, DaemonEvent, DownloadItem, DownloadTableModel, PairingQueue, PairingRequest,
    ProgressFrame,
};
use tempfile::TempDir;

fn test_server_config(dir: &TempDir, port: u16) -> ServerConfig {
    ServerConfig {
        port,
        config_dir: dir.path().to_path_buf(),
        autostart_path: Some(dir.path().join("lindm-daemon.desktop")),
        exec_path: Some("/usr/bin/lindm-daemon".to_string()),
        initial_settings: None,
    }
}

#[test]
fn table_model_tracks_segments_completion_and_cancel() {
    let mut model = DownloadTableModel::default();

    let already_done = DownloadItem {
        id: "done-1".to_string(),
        url: "https://example.com/old.iso".to_string(),
        filename: "old.iso".to_string(),
        dest_path: PathBuf::from("/tmp/old.iso"),
        category: None,
        referer: None,
        resumable: true,
        temp_path: None,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_100,
        status: PersistedStatus::Completed,
        downloaded_bytes: 1024,
        total_bytes: Some(1024),
        speed_bps: 0,
        active_workers: 0,
        segments: vec![],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    };
    let active = DownloadItem {
        id: "dl-2".to_string(),
        url: "https://example.com/new.bin".to_string(),
        filename: "new.bin".to_string(),
        dest_path: PathBuf::from("/tmp/new.bin"),
        category: None,
        referer: Some("https://example.com/page".to_string()),
        resumable: true,
        temp_path: Some(PathBuf::from("/tmp/dl-2.part")),
        created_at: 1_700_000_000,
        updated_at: 1_700_000_050,
        status: PersistedStatus::Downloading,
        downloaded_bytes: 0,
        total_bytes: Some(2000),
        speed_bps: 1234,
        active_workers: 2,
        segments: vec![
            SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                written_byte: 0,
                end_byte: 1000,
                completed: false,
            },
            SegmentSnapshot {
                segment_id: 1,
                start_byte: 1000,
                written_byte: 1000,
                end_byte: 2000,
                completed: false,
            },
        ],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    };

    let initial_completed = model.sync_downloads(vec![already_done, active]);
    assert!(initial_completed.is_empty());
    assert_eq!(model.active_count(), 1);
    assert_eq!(model.get("dl-2").map(|v| v.speed_bps), Some(1234));

    let (needs_refresh, completed) = model.apply_progress(&ProgressFrame {
        download_id: "dl-2".to_string(),
        status: "downloading".to_string(),
        downloaded_bytes: 1500,
        total_bytes: Some(2000),
        total_speed_bps: 500,
        eta_seconds: Some(1),
        segments: vec![
            SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                written_byte: 1000,
                end_byte: 1000,
                completed: true,
            },
            SegmentSnapshot {
                segment_id: 1,
                start_byte: 1000,
                written_byte: 1500,
                end_byte: 2000,
                completed: false,
            },
        ],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    });
    assert!(!needs_refresh);
    assert!(completed.is_none());
    let view = model.get("dl-2").cloned();
    assert!(view.is_some());
    if let Some(v) = view {
        assert_eq!(v.active_connections(), 1);
        assert_eq!(format_status_label(&v), "75.0%");
        assert!((segment_fraction(&v.item.segments[0]) - 1.0).abs() < f64::EPSILON);
        assert!((segment_fraction(&v.item.segments[1]) - 0.5).abs() < f64::EPSILON);
    }

    let _ = model.apply_progress(&ProgressFrame {
        download_id: "dl-2".to_string(),
        status: "verifying".to_string(),
        downloaded_bytes: 2000,
        total_bytes: Some(2000),
        total_speed_bps: 0,
        eta_seconds: None,
        segments: vec![],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    });
    assert_eq!(
        model.get("dl-2").map(format_status_label).as_deref(),
        Some("Verifying…")
    );

    let (_, completed) = model.apply_progress(&ProgressFrame {
        download_id: "dl-2".to_string(),
        status: "completed".to_string(),
        downloaded_bytes: 2000,
        total_bytes: Some(2000),
        total_speed_bps: 0,
        eta_seconds: Some(0),
        segments: vec![],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    });
    assert_eq!(completed.map(|c| c.id).as_deref(), Some("dl-2"));
    assert_eq!(model.active_count(), 0);

    model.upsert_item(DownloadItem {
        id: "q-1".to_string(),
        url: "https://example.com/queued.bin".to_string(),
        filename: "queued.bin".to_string(),
        dest_path: PathBuf::from("/tmp/queued.bin"),
        category: None,
        referer: None,
        resumable: false,
        temp_path: None,
        created_at: 0,
        updated_at: 0,
        status: PersistedStatus::Queued,
        downloaded_bytes: 0,
        total_bytes: None,
        speed_bps: 0,
        active_workers: 0,
        segments: vec![],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    });
    if let Some(q) = model.get("q-1") {
        assert_eq!(format_status_label(q), "Queued");
        assert_eq!(q.active_connections(), 0);
    }
    let _ = model.apply_progress(&ProgressFrame {
        download_id: "q-1".to_string(),
        status: "queued".to_string(),
        downloaded_bytes: 0,
        total_bytes: None,
        total_speed_bps: 999,
        eta_seconds: Some(10),
        segments: vec![],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    });
    assert_eq!(
        model
            .get("q-1")
            .map(|v| (v.item.status, v.speed_bps, v.eta_seconds)),
        Some((PersistedStatus::Queued, 0, None))
    );

    let _ = model.apply_progress(&ProgressFrame {
        download_id: "q-1".to_string(),
        status: "failed".to_string(),
        downloaded_bytes: 0,
        total_bytes: None,
        total_speed_bps: 0,
        eta_seconds: None,
        segments: vec![],
        segment_progress: vec![],
        last_error: Some("checksum mismatch".to_string()),
        file_missing: false,
    });
    assert_eq!(
        model.get("q-1").and_then(|v| v.item.last_error.as_deref()),
        Some("checksum mismatch")
    );

    let (_, _) = model.apply_progress(&ProgressFrame {
        download_id: "done-1".to_string(),
        status: "cancelled".to_string(),
        downloaded_bytes: 1024,
        total_bytes: Some(1024),
        total_speed_bps: 0,
        eta_seconds: None,
        segments: vec![],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    });
    assert!(model.get("done-1").is_none());
    assert_eq!(model.len(), 2);
}

#[test]
fn formatters_render_compact_values() {
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(2048), "2.0 KB");
    assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
    assert_eq!(format_speed(0), "—");
    assert_eq!(format_speed(1024 * 1024), "1.0 MB/s");
    assert_eq!(format_eta(None), "—");
    assert_eq!(format_eta(Some(42)), "42s");
    assert_eq!(format_eta(Some(125)), "02:05");
    assert_eq!(format_eta(Some(3661)), "01:01:01");
}

#[tokio::test]
async fn daemon_client_connects_and_round_trips_three_tab_settings() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let daemon = start_server(test_server_config(&dir, 0)).await?;

    let endpoint = DaemonEndpoint {
        port: daemon.addr.port(),
        config_dir: dir.path().to_path_buf(),
        daemon_bin: None,
    };

    let client = DaemonClient::connect_or_spawn(endpoint).await?;
    let health = client.health().await?;
    assert_eq!(health.status, "ok");

    let downloads = client.list_downloads().await?;
    assert!(downloads.is_empty());

    let mut settings: Settings = client.get_settings().await?;
    settings.general.max_connections = 12;
    settings.general.max_concurrent_downloads = 5;
    settings.general.spawn_mode = SpawnMode::OneByOne;
    settings.general.bandwidth_limit_kbps = 2048;
    settings.general.show_completion_dialog = false;
    settings.proxy.mode = ProxyMode::Socks5;
    settings.proxy.host = "127.0.0.1".to_string();
    settings.proxy.port = 1080;
    settings.proxy.auth = Some(ProxyAuth {
        username: "proxyuser".to_string(),
        password: "secret".to_string(),
    });
    settings
        .passwords
        .upsert("downloads.example.com", "alice", "hunter2");

    let saved = client.update_settings(&settings).await?;
    assert_eq!(saved, settings);

    let reloaded = client.get_settings().await?;
    assert_eq!(reloaded.general.max_connections, 12);
    assert_eq!(reloaded.general.max_concurrent_downloads, 5);
    assert_eq!(reloaded.general.spawn_mode, SpawnMode::OneByOne);
    assert_eq!(reloaded.proxy.mode, ProxyMode::Socks5);
    assert_eq!(reloaded.proxy.port, 1080);
    assert_eq!(reloaded.passwords.entries.len(), 1);
    assert_eq!(
        reloaded.passwords.entries[0].domain,
        "downloads.example.com"
    );

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn ui_binary_check_connects_to_running_daemon() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let daemon = start_server(test_server_config(&dir, 0)).await?;

    let port = daemon.addr.port();
    let cfg_dir = dir.path().to_path_buf();
    let output = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_lindm-ui"))
            .arg("--port")
            .arg(port.to_string())
            .arg("--config-dir")
            .arg(&cfg_dir)
            .arg("--check")
            .output()
    })
    .await??;

    daemon.shutdown().await?;

    assert!(
        output.status.success(),
        "lindm-ui --check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("lindm-ui connected to lindm-daemon"));
    Ok(())
}

#[test]
fn pairing_queue_preserves_fifo_order_and_skips_expired() {
    let mut queue = PairingQueue::default();
    let t0 = Instant::now();
    let ttl = Duration::from_secs(120);

    let req_a = PairingRequest {
        request_id: "req-a".to_string(),
        code: "111111".to_string(),
        client_name: "Chrome Extension".to_string(),
        origin: "chrome-extension://aaaaaaaaaaaaaaaa".to_string(),
    };
    let req_b = PairingRequest {
        request_id: "req-b".to_string(),
        code: "222222".to_string(),
        client_name: "Firefox Extension".to_string(),
        origin: "moz-extension://bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb".to_string(),
    };
    let req_c = PairingRequest {
        request_id: "req-c".to_string(),
        code: "333333".to_string(),
        client_name: "Brave Extension".to_string(),
        origin: "chrome-extension://cccccccccccccccc".to_string(),
    };

    assert_eq!(
        queue.enqueue(req_a, t0).map(|r| r.request_id).as_deref(),
        Some("req-a")
    );
    assert!(queue.enqueue(req_b, t0 + Duration::from_secs(1)).is_none());
    assert!(queue.enqueue(req_c, t0 + Duration::from_secs(50)).is_none());
    assert_eq!(queue.active_id(), Some("req-a"));
    assert_eq!(queue.queued_len(), 2);

    assert!(queue
        .expire_active_and_next("req-b", t0 + Duration::from_secs(10), ttl)
        .is_none());
    assert_eq!(queue.active_id(), Some("req-a"));

    let next = queue.finish_active_and_next(t0 + Duration::from_secs(125), ttl);
    let Some((promoted, remaining)) = next else {
        panic!("expected req-c to be promoted");
    };
    assert_eq!(promoted.request_id, "req-c");
    assert_eq!(remaining, Duration::from_secs(45));
    assert_eq!(queue.active_id(), Some("req-c"));
    assert_eq!(queue.queued_len(), 0);

    let after_expire = queue.expire_active_and_next("req-c", t0 + Duration::from_secs(180), ttl);
    assert_eq!(after_expire, Some(None));
    assert_eq!(queue.active_id(), None);
}

#[tokio::test]
async fn events_loop_emits_client_updated_on_reconnect_with_rotated_token() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let daemon1 = start_server(test_server_config(&dir, 0)).await?;

    let port = daemon1.addr.port();
    let token1 = daemon1.token.clone();
    let token_path = daemon1.token_path.clone();

    let endpoint = DaemonEndpoint {
        port,
        config_dir: dir.path().to_path_buf(),
        daemon_bin: None,
    };
    let client1 = DaemonClient::connect_or_spawn(endpoint).await?;
    assert_eq!(client1.token(), token1);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let loop_task = tokio::spawn(async move {
        client1.run_events_loop(tx).await;
    });

    let connected = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = rx.recv().await {
            if matches!(ev, DaemonEvent::Connected) {
                return true;
            }
        }
        false
    })
    .await?;
    assert!(connected, "expected initial Connected event");

    daemon1.shutdown().await?;
    std::fs::remove_file(&token_path)?;
    let daemon2 = start_server(test_server_config(&dir, port)).await?;
    let token2 = daemon2.token.clone();
    assert_ne!(token1, token2, "expected rotated daemon token");

    let mut refreshed_token = None;
    let mut reconnected_ws = false;
    let _ = tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(ev) = rx.recv().await {
            match ev {
                DaemonEvent::ClientUpdated(new_client) => {
                    refreshed_token = Some(new_client.token().to_string());
                }
                DaemonEvent::Connected if refreshed_token.is_some() => {
                    reconnected_ws = true;
                    break;
                }
                _ => {}
            }
        }
    })
    .await;

    drop(rx);
    loop_task.abort();
    daemon2.shutdown().await?;

    assert_eq!(refreshed_token.as_deref(), Some(token2.as_str()));
    assert!(reconnected_ws, "expected WS reconnect after token rotation");
    Ok(())
}

#[test]
fn selection_summary_and_clipboard_url_validation() {
    use lindm_ui::window::{clipboard_download_url, SelectionSummary};
    use lindm_ui::DownloadView;

    let make_view = |id: &str, status: PersistedStatus| {
        DownloadView::from_item(DownloadItem {
            id: id.to_string(),
            url: format!("https://example.com/{id}.bin"),
            filename: format!("{id}.bin"),
            dest_path: PathBuf::from(format!("/tmp/{id}.bin")),
            category: None,
            referer: None,
            resumable: false,
            temp_path: None,
            created_at: 0,
            updated_at: 0,
            status,
            downloaded_bytes: 0,
            total_bytes: Some(100),
            speed_bps: 0,
            active_workers: 0,
            segments: vec![],
            segment_progress: vec![],
            last_error: None,
            file_missing: false,
        })
    };

    let empty = SelectionSummary::from_views(&[]);
    assert_eq!(empty, SelectionSummary::default());
    assert!(!empty.single_openable);

    let done = make_view("d1", PersistedStatus::Completed);
    let single_done = SelectionSummary::from_views(&[&done]);
    assert_eq!(single_done.total, 1);
    assert_eq!(single_done.completed, 1);
    assert!(single_done.single_openable);

    let active = make_view("a1", PersistedStatus::Downloading);
    let single_active = SelectionSummary::from_views(&[&active]);
    assert_eq!(single_active.pausable, 1);
    assert!(!single_active.single_openable);

    let queued = make_view("q1", PersistedStatus::Queued);
    let paused = make_view("p1", PersistedStatus::Paused);
    let failed = make_view("f1", PersistedStatus::Failed);
    let multi = SelectionSummary::from_views(&[&done, &active, &queued, &paused, &failed]);
    assert_eq!(multi.total, 5);
    assert_eq!(multi.pausable, 2);
    assert_eq!(multi.resumable, 2);
    assert_eq!(multi.completed, 1);
    assert!(!multi.single_openable);

    let done2 = make_view("d2", PersistedStatus::Completed);
    assert!(!SelectionSummary::from_views(&[&done, &done2]).single_openable);

    assert_eq!(
        clipboard_download_url("  https://example.com/archive.tar.gz\n"),
        Some("https://example.com/archive.tar.gz".to_string())
    );
    assert_eq!(
        clipboard_download_url("http://files.example.org/a.iso"),
        Some("http://files.example.org/a.iso".to_string())
    );
    assert_eq!(clipboard_download_url("ftp://example.com/a.iso"), None);
    assert_eq!(clipboard_download_url("not a url at all"), None);
    assert_eq!(clipboard_download_url("   "), None);

    let banner = lindm_ui::window::format_pairing_banner_label(&PairingRequest {
        request_id: "r1".to_string(),
        code: "123456".to_string(),
        client_name: "Chrome Extension".to_string(),
        origin: "chrome-extension://abcdefghijklmnop".to_string(),
    });
    assert!(banner.contains("Chrome Extension"));
    assert!(banner.contains("chrome-extension://abcdefghijklmnop"));

    let args = lindm_ui::tray::completion_notification_args(
        "-t 0 --icon=evil.bin",
        std::path::Path::new("/tmp/-t 0 --icon=evil.bin"),
    );
    assert_eq!(args[2], "--");
    assert_eq!(args[3], "Download Complete");

    let safe_dir = TempDir::new().unwrap();
    let safe_file = safe_dir.path().join("ok.bin");
    std::fs::write(&safe_file, b"ok").unwrap();
    assert!(lindm_ui::tray::is_safe_open_path(&safe_file));
    assert!(!lindm_ui::tray::is_safe_open_path(
        &safe_dir.path().join("missing.bin")
    ));
    assert!(!lindm_ui::tray::is_safe_open_path(std::path::Path::new(
        "https://example.com/"
    )));
    assert!(!lindm_ui::tray::is_safe_open_path(std::path::Path::new(
        "relative.bin"
    )));

    let snap = lindm_ui::window::snapshot_completed_ids(&[&done, &active]);
    assert!(lindm_ui::window::should_delete_file_for("d1", true, &snap));
    assert!(!lindm_ui::window::should_delete_file_for("a1", true, &snap));
    assert!(!lindm_ui::window::should_delete_file_for(
        "d1", false, &snap
    ));

    let mut missing_done = make_view("d_missing", PersistedStatus::Completed);
    missing_done.item.file_missing = true;
    assert_eq!(format_status_label(&missing_done), "File missing");
    let missing_summary = SelectionSummary::from_views(&[&missing_done]);
    assert_eq!(missing_summary.completed, 1);
    assert_eq!(missing_summary.completed_present, 0);
    assert!(!missing_summary.single_openable);
    assert!(missing_summary.single_redownloadable);
    let missing_snap = lindm_ui::window::snapshot_completed_ids(&[&missing_done]);
    assert!(!lindm_ui::window::should_delete_file_for(
        "d_missing",
        true,
        &missing_snap
    ));
}

#[test]
fn progress_window_group_isolation_helper_separates_modal_groups() {
    use gtk4::prelude::WindowGroupExt;
    let _helper: fn(&gtk4::Window) -> gtk4::WindowGroup = lindm_ui::window::isolate_window_in_group;
    if gtk4::init().is_ok() {
        let modal = gtk4::Window::builder().modal(true).build();
        let progress = gtk4::Window::builder().build();
        let group = lindm_ui::window::isolate_window_in_group(&progress);
        assert!(group.list_windows().contains(&progress));
        assert!(!group.list_windows().contains(&modal));
    }
}

#[tokio::test]
async fn never_show_completion_dialog_updates_local_and_daemon_settings() -> anyhow::Result<()> {
    use lindm_ui::window::{apply_never_show_completion_dialog, persist_disable_completion_dialog};

    let mut local = Settings::default();
    local.general.max_connections = 10;
    assert!(local.general.show_completion_dialog);
    assert!(!apply_never_show_completion_dialog(&mut local, false));
    assert!(local.general.show_completion_dialog);
    assert!(apply_never_show_completion_dialog(&mut local, true));
    assert!(!local.general.show_completion_dialog);
    assert_eq!(local.general.max_connections, 10);
    assert!(!apply_never_show_completion_dialog(&mut local, true));

    let dir = TempDir::new()?;
    let daemon = start_server(test_server_config(&dir, 0)).await?;
    let endpoint = DaemonEndpoint {
        port: daemon.addr.port(),
        config_dir: dir.path().to_path_buf(),
        daemon_bin: None,
    };
    let client = DaemonClient::connect_or_spawn(endpoint).await?;

    let mut initial = client.get_settings().await?;
    initial.general.max_connections = 14;
    initial.general.bandwidth_limit_kbps = 4096;
    initial.general.show_completion_dialog = true;
    initial.proxy.mode = ProxyMode::Http;
    initial.proxy.host = "127.0.0.1".to_string();
    initial.proxy.port = 8080;
    client.update_settings(&initial).await?;

    let saved = persist_disable_completion_dialog(&client, Settings::default()).await?;
    assert!(!saved.general.show_completion_dialog);
    assert_eq!(saved.general.max_connections, 14);
    assert_eq!(saved.general.bandwidth_limit_kbps, 4096);
    assert_eq!(saved.proxy.mode, ProxyMode::Http);
    assert_eq!(saved.proxy.port, 8080);

    let reloaded = client.get_settings().await?;
    assert!(!reloaded.general.show_completion_dialog);
    assert_eq!(reloaded.general.max_connections, 14);
    assert_eq!(reloaded.proxy.port, 8080);

    daemon.shutdown().await?;
    Ok(())
}

#[test]
fn detect_newly_started_ids_ignores_startup_and_existing_downloads() {
    use std::collections::HashSet;

    let make_item = |id: &str, status: PersistedStatus| DownloadItem {
        id: id.to_string(),
        url: format!("https://example.com/{id}.bin"),
        filename: format!("{id}.bin"),
        dest_path: PathBuf::from(format!("/tmp/{id}.bin")),
        category: None,
        referer: None,
        resumable: true,
        temp_path: None,
        created_at: 0,
        updated_at: 0,
        status,
        downloaded_bytes: 0,
        total_bytes: Some(1024),
        speed_bps: 0,
        active_workers: 0,
        segments: vec![],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    };

    let items = vec![
        make_item("old-active", PersistedStatus::Downloading),
        make_item("fresh-active", PersistedStatus::Downloading),
        make_item("fresh-queued", PersistedStatus::Queued),
        make_item("fresh-paused", PersistedStatus::Paused),
        make_item("fresh-completed", PersistedStatus::Completed),
    ];
    let prev: HashSet<String> = ["old-active".to_string()].into_iter().collect();

    assert!(lindm_ui::window::detect_newly_started_ids(false, &prev, &items).is_empty());
    assert_eq!(
        lindm_ui::window::detect_newly_started_ids(true, &prev, &items),
        vec!["fresh-active".to_string(), "fresh-queued".to_string()]
    );
}
