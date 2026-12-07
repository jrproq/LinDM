use std::path::PathBuf;
use std::process::Command;

use lindm_core::{
    DaemonResponse, DownloadConfig, DownloadStatus, PersistedStatus, ProxyAuth, ProxyMode,
    SegmentSnapshot, Settings, SpawnMode, PROTOCOL_VERSION,
};
use lindm_daemon::{start_server, ServerConfig};
use lindm_ui::{
    format_bytes, format_eta, format_speed, format_status_label, segment_fraction, DaemonClient,
    DaemonEndpoint, DownloadItem, DownloadTableModel, ProgressFrame, UiAppState, UiError,
};
use tempfile::TempDir;

#[test]
fn ui_state_tracks_daemon_responses() -> anyhow::Result<()> {
    let mut ui = UiAppState::new(DownloadConfig::default())?;
    assert_eq!(ui.connected_protocol_version(), None);
    assert!(ui.rows().is_empty());

    ui.apply_response(DaemonResponse::Pong {
        version: PROTOCOL_VERSION,
    })?;
    assert_eq!(ui.connected_protocol_version(), Some(PROTOCOL_VERSION));

    ui.apply_response(DaemonResponse::Accepted {
        id: "dl-1".to_string(),
    })?;
    assert_eq!(ui.rows().len(), 1);
    assert_eq!(ui.rows()[0].status, DownloadStatus::Queued);

    ui.apply_response(DaemonResponse::Status {
        id: "dl-1".to_string(),
        status: DownloadStatus::Downloading,
    })?;
    assert_eq!(ui.rows()[0].status, DownloadStatus::Downloading);

    let err = ui.apply_response(DaemonResponse::Error {
        message: "disk full".to_string(),
    });
    assert!(matches!(err, Err(UiError::Daemon(msg)) if msg == "disk full"));

    Ok(())
}

#[test]
fn ui_rejects_invalid_config() {
    let invalid = DownloadConfig {
        segments_per_download: 0,
        ..DownloadConfig::default()
    };
    assert!(UiAppState::new(invalid).is_err());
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
        status: PersistedStatus::Completed,
        downloaded_bytes: 1024,
        total_bytes: Some(1024),
        active_workers: 0,
        segments: vec![],
    };
    let active = DownloadItem {
        id: "dl-2".to_string(),
        url: "https://example.com/new.bin".to_string(),
        filename: "new.bin".to_string(),
        dest_path: PathBuf::from("/tmp/new.bin"),
        category: None,
        status: PersistedStatus::Downloading,
        downloaded_bytes: 0,
        total_bytes: Some(2000),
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
    };

    // Initial sync must not fire completion notifications for historical items.
    let initial_completed = model.sync_downloads(vec![already_done, active]);
    assert!(initial_completed.is_empty());
    assert_eq!(model.active_count(), 1);

    // Mid-transfer progress updates speed, ETA, and per-segment ranges.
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

    // Live transition to completed fires exactly once.
    let (_, completed) = model.apply_progress(&ProgressFrame {
        download_id: "dl-2".to_string(),
        status: "completed".to_string(),
        downloaded_bytes: 2000,
        total_bytes: Some(2000),
        total_speed_bps: 0,
        eta_seconds: Some(0),
        segments: vec![],
    });
    assert_eq!(completed.map(|c| c.id).as_deref(), Some("dl-2"));
    assert_eq!(model.active_count(), 0);

    // Cancelled frame removes the row from the table model.
    let (_, _) = model.apply_progress(&ProgressFrame {
        download_id: "done-1".to_string(),
        status: "cancelled".to_string(),
        downloaded_bytes: 1024,
        total_bytes: Some(1024),
        total_speed_bps: 0,
        eta_seconds: None,
        segments: vec![],
    });
    assert!(model.get("done-1").is_none());
    assert_eq!(model.len(), 1);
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
    let daemon = start_server(ServerConfig {
        port: 0,
        config_dir: dir.path().to_path_buf(),
        autostart_path: Some(dir.path().join("lindm-daemon.desktop")),
        exec_path: Some("/usr/bin/lindm-daemon".to_string()),
        initial_settings: None,
    })
    .await?;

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

    // Exercise all 3 settings sections: General, Proxy/Socks, Passwords.
    let mut settings: Settings = client.get_settings().await?;
    settings.general.max_connections = 12;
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
    assert_eq!(reloaded.general.spawn_mode, SpawnMode::OneByOne);
    assert_eq!(reloaded.proxy.mode, ProxyMode::Socks5);
    assert_eq!(reloaded.proxy.port, 1080);
    assert_eq!(reloaded.passwords.entries.len(), 1);
    assert_eq!(reloaded.passwords.entries[0].domain, "downloads.example.com");

    daemon.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn ui_binary_check_connects_to_running_daemon() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let daemon = start_server(ServerConfig {
        port: 0,
        config_dir: dir.path().to_path_buf(),
        autostart_path: Some(dir.path().join("lindm-daemon.desktop")),
        exec_path: Some("/usr/bin/lindm-daemon".to_string()),
        initial_settings: None,
    })
    .await?;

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
