use std::time::{Duration, Instant};

use lindm_client::{
    apply_never_show_completion_dialog, default_config_dir, format_bytes, format_eta, format_speed,
    persist_disable_completion_dialog, DaemonClient, DaemonEndpoint, DaemonEvent,
    DownloadTableModel, PairingQueue, PairingRequest, ProgressFrame,
};
use lindm_core::Settings;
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
    assert_eq!(format_bytes(1024), "1.0 KB");
    assert_eq!(format_speed(0), "—");
    assert_eq!(format_eta(Some(65)), "01:05");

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
        last_error: None,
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
    let saved = client.update_settings(&settings).await?;
    assert!(!saved.general.close_to_tray);

    let mut local = Settings::default();
    assert!(apply_never_show_completion_dialog(&mut local, true));
    let updated = persist_disable_completion_dialog(&client, local).await?;
    assert!(!updated.general.show_completion_dialog);
    assert!(!updated.general.close_to_tray);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ws_client = client.clone();
    let loop_task = tokio::spawn(async move {
        ws_client.run_events_loop(tx).await;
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
        assert!(client.cancel_download(bad_id).await.is_err());
        assert!(client.approve_pairing(bad_id).await.is_err());
        assert!(client.deny_pairing(bad_id).await.is_err());
    }

    daemon.shutdown().await?;
    Ok(())
}
