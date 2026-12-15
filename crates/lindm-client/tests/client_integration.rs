use std::path::Path;
use std::time::{Duration, Instant};

use lindm_client::{
    apply_never_show_completion_dialog, default_config_dir, format_bytes, format_eta,
    is_safe_open_path, persist_disable_completion_dialog, DaemonClient, DaemonEndpoint,
    DaemonEvent, DownloadTableModel, PairingQueue, PairingRequest, ProgressFrame,
};
use lindm_core::{ProxyMode, Settings};
use lindm_daemon::{start_server, ServerConfig};
use tempfile::TempDir;

fn test_server_config(dir: &TempDir, port: u16) -> ServerConfig {
    ServerConfig {
        port,
        config_dir: dir.path().to_path_buf(),
        autostart_path: Some(dir.path().join("autostart-test")),
        exec_path: Some("lindm-daemon".to_string()),
        initial_settings: None,
    }
}

#[test]
fn default_config_dir_matches_core_and_formatters_work() -> anyhow::Result<()> {
    assert_eq!(default_config_dir()?, lindm_core::default_config_dir());
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1024), "1.0 KB");
    assert_eq!(format_bytes(2048), "2.0 KB");
    assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
    assert_eq!(format_eta(None), "—");
    assert_eq!(format_eta(Some(42)), "42s");
    assert_eq!(format_eta(Some(65)), "01:05");
    assert_eq!(format_eta(Some(125)), "02:05");
    assert_eq!(format_eta(Some(3661)), "01:01:01");

    let safe_dir = TempDir::new()?;
    let existing = safe_dir.path().join("archive.zip");
    std::fs::write(&existing, b"ok")?;
    assert!(is_safe_open_path(&existing));
    assert!(!is_safe_open_path(&safe_dir.path().join("missing.zip")));
    assert!(!is_safe_open_path(Path::new("relative.zip")));
    assert!(!is_safe_open_path(Path::new("https://example.com/")));
    assert!(!is_safe_open_path(Path::new("")));
    assert!(!is_safe_open_path(Path::new("-flag")));
    assert!(!is_safe_open_path(Path::new("/tmp/bad\npath")));
    assert!(!is_safe_open_path(Path::new("/tmp/bad\rpath")));

    let mut queue = PairingQueue::default();
    let t0 = Instant::now();
    let req = PairingRequest {
        request_id: "r1".to_string(),
        code: "123456".to_string(),
        client_name: "Browser".to_string(),
        origin: "chrome-extension://abc".to_string(),
    };
    assert!(queue.enqueue(req, t0).is_some());
    assert_eq!(queue.active_id(), Some("r1"));
    assert!(queue
        .finish_active_and_next(t0 + Duration::from_secs(1), Duration::from_secs(120))
        .is_none());

    let mut model = DownloadTableModel::default();
    let (needs_refresh, completed) = model.apply_progress(&ProgressFrame {
        download_id: "missing".to_string(),
        status: "downloading".to_string(),
        downloaded_bytes: 0,
        total_bytes: None,
        total_speed_bps: 0,
        eta_seconds: None,
        segments: vec![],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    });
    assert!(needs_refresh);
    assert!(completed.is_none());
    Ok(())
}

#[tokio::test]
async fn client_settings_close_to_tray_disable_dialog_and_shutdown_event() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let daemon = start_server(test_server_config(&dir, 0)).await?;
    let endpoint = DaemonEndpoint {
        port: daemon.addr.port(),
        config_dir: dir.path().to_path_buf(),
        daemon_bin: None,
    };

    let client = DaemonClient::try_connect_existing(endpoint.clone())
        .await?
        .ok_or_else(|| anyhow::anyhow!("expected running daemon"))?;
    let mut settings = client.get_settings().await?;
    assert!(settings.general.close_to_tray);
    settings.general.close_to_tray = false;
    settings.general.max_connections = 14;
    settings.general.bandwidth_limit_kbps = 4096;
    settings.general.show_completion_dialog = true;
    settings.proxy.mode = ProxyMode::Http;
    settings.proxy.host = "127.0.0.1".to_string();
    settings.proxy.port = 8080;
    let saved = client.update_settings(&settings).await?;
    assert!(!saved.general.close_to_tray);

    let mut local = Settings::default();
    local.general.max_connections = 10;
    assert!(local.general.show_completion_dialog);
    assert!(!apply_never_show_completion_dialog(&mut local, false));
    assert!(local.general.show_completion_dialog);
    assert!(apply_never_show_completion_dialog(&mut local, true));
    assert!(!local.general.show_completion_dialog);
    assert_eq!(local.general.max_connections, 10);
    assert!(!apply_never_show_completion_dialog(&mut local, true));

    let updated = persist_disable_completion_dialog(&client, local).await?;
    assert!(!updated.general.show_completion_dialog);
    assert!(!updated.general.close_to_tray);
    assert_eq!(updated.general.max_connections, 14);
    assert_eq!(updated.general.bandwidth_limit_kbps, 4096);
    assert_eq!(updated.proxy.mode, ProxyMode::Http);
    assert_eq!(updated.proxy.port, 8080);

    let reloaded = client.get_settings().await?;
    assert!(!reloaded.general.show_completion_dialog);
    assert_eq!(reloaded.general.max_connections, 14);
    assert_eq!(reloaded.proxy.port, 8080);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ws_client = client.clone();
    let ws_endpoint = endpoint.clone();
    let loop_task = tokio::spawn(async move {
        DaemonClient::run_events_loop_from_endpoint(ws_endpoint, Some(ws_client), tx).await;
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
    assert!(connected);

    client.shutdown_daemon().await?;

    let got_shutdown = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = rx.recv().await {
            if matches!(ev, DaemonEvent::Shutdown) {
                return true;
            }
        }
        false
    })
    .await?;
    assert!(got_shutdown);

    tokio::time::timeout(Duration::from_secs(5), loop_task).await??;
    tokio::time::timeout(Duration::from_secs(5), daemon.wait()).await??;
    Ok(())
}

#[tokio::test]
async fn client_redacts_token_in_debug_reads_extension_token_and_validates_ids(
) -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let daemon = start_server(test_server_config(&dir, 0)).await?;
    let endpoint = DaemonEndpoint {
        port: daemon.addr.port(),
        config_dir: dir.path().to_path_buf(),
        daemon_bin: None,
    };

    let client = DaemonClient::try_connect_existing(endpoint.clone())
        .await?
        .ok_or_else(|| anyhow::anyhow!("expected running daemon"))?;

    let debug_text = format!("{client:?}");
    assert!(!debug_text.contains(&daemon.token));
    assert!(debug_text.contains("[REDACTED]"));

    let ext_token = endpoint.read_extension_token()?;
    assert_eq!(ext_token, daemon.extension_token);
    assert_ne!(ext_token, daemon.token);

    for bad_id in [
        "",
        ".",
        "..",
        "../shutdown",
        "a/b",
        "a?x=1",
        "a#frag",
        "a%2fb",
    ] {
        assert!(client.pause_download(bad_id).await.is_err());
        assert!(client.resume_download(bad_id).await.is_err());
        assert!(client
            .cancel_download_with_options(bad_id, false)
            .await
            .is_err());
        assert!(client
            .update_download_url(bad_id, "https://example.com/ok.bin")
            .await
            .is_err());
        assert!(client.approve_pairing(bad_id).await.is_err());
        assert!(client.deny_pairing(bad_id).await.is_err());
    }

    daemon.shutdown().await?;
    Ok(())
}

#[test]
fn client_formatters_and_segment_progress_serialization_work() -> anyhow::Result<()> {
    use lindm_client::{
        format_eta_verbose, format_exact_bytes, format_progress_window_title, format_speed_precise,
        format_timestamp_utc, DownloadItem, DownloadView, SegmentProgress, SegmentState,
    };
    use lindm_core::{PersistedStatus, SegmentSnapshot};
    use std::path::PathBuf;

    assert_eq!(format_exact_bytes(132_819), "132,819 bytes (129.71 KB)");
    assert_eq!(format_speed_precise(0), "-");
    assert_eq!(format_eta_verbose(None), "-");
    assert_eq!(format_eta_verbose(Some(184)), "3 min 4 sec");
    assert_eq!(format_eta_verbose(Some(3660)), "1 hr 1 min");
    assert_eq!(format_timestamp_utc(0), "-");
    assert_eq!(
        format_timestamp_utc(1_700_000_000),
        "2023-11-14 22:13:20 UTC"
    );

    let snap = SegmentSnapshot {
        segment_id: 2,
        start_byte: 1000,
        written_byte: 1500,
        end_byte: 2000,
        completed: false,
    };
    let seg_prog = SegmentProgress::from_snapshot(&snap, PersistedStatus::Downloading);
    assert_eq!(seg_prog.index, 2);
    assert_eq!(seg_prog.start_byte, 1000);
    assert_eq!(seg_prog.end_byte, 2000);
    assert_eq!(seg_prog.downloaded_bytes, 500);
    assert_eq!(seg_prog.state, SegmentState::Active);

    let json = serde_json::to_string(&seg_prog)?;
    assert!(json.contains("\"index\":2"));
    assert!(json.contains("\"downloaded_bytes\":500"));
    assert!(json.contains("\"state\":\"active\""));
    let decoded: SegmentProgress = serde_json::from_str(&json)?;
    assert_eq!(decoded, seg_prog);

    let view = DownloadView::from_item(DownloadItem {
        id: "dl-t".to_string(),
        url: "https://example.com/os.iso".to_string(),
        filename: "Zorin-OS-18.1-Core-64-bit.iso".to_string(),
        dest_path: PathBuf::from("/tmp/os.iso"),
        category: None,
        referer: None,
        resumable: true,
        temp_path: None,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_001,
        status: PersistedStatus::Downloading,
        downloaded_bytes: 12,
        total_bytes: Some(100),
        speed_bps: 0,
        active_workers: 1,
        segments: vec![],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    });
    assert_eq!(
        format_progress_window_title(&view),
        "12% Zorin-OS-18.1-Core-64-bit.iso"
    );

    let defaults = Settings::default();
    assert!(defaults.general.show_progress_window);
    let mut json = serde_json::to_value(&defaults)?;
    if let Some(gen_obj) = json.get_mut("general").and_then(|v| v.as_object_mut()) {
        gen_obj.remove("show_progress_window");
    }
    let decoded: Settings = serde_json::from_value(json)?;
    assert!(decoded.general.show_progress_window);

    let mut queue = lindm_client::PairingQueue::default();
    let req = lindm_client::PairingRequest {
        request_id: "req-dup".to_string(),
        code: "123456".to_string(),
        client_name: "Chrome".to_string(),
        origin: "chrome-extension://abc".to_string(),
    };
    let now = std::time::Instant::now();
    assert!(queue.enqueue(req.clone(), now).is_some());
    assert!(queue.enqueue(req.clone(), now).is_none());
    assert_eq!(queue.queued_len(), 0);
    Ok(())
}
