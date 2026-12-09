use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use lindm_client::DownloadItem;
use lindm_core::{PersistedStatus, ProxyMode, Settings};
use lindm_daemon::{start_server, ServerConfig};
use lindm_ui_win::cli::{parse_tray_args, parse_ui_args};
use lindm_ui_win::icon::{generate_rgba_icon, ICON_SIZE};
use lindm_ui_win::instance::{
    bind_instance, focus_existing_ui, is_instance_running, TRAY_INSTANCE_FILE, UI_INSTANCE_FILE,
};
use lindm_ui_win::shell::{ensure_daemon_running, is_safe_open_path, retry_connect_daemon};
use lindm_ui_win::state::{
    completion_dialog_subtitle, decide_close_action, should_tray_spawn_completion, AtomicFlagGuard,
    CloseAction, FilterTab, SettingsDraft,
};
use tempfile::TempDir;

#[test]
fn cli_parsers_handle_completed_and_check_flags() -> anyhow::Result<()> {
    let ui = parse_ui_args([
        "--port".to_string(),
        "49123".to_string(),
        "--config-dir".to_string(),
        "custom-cfg".to_string(),
        "--completed".to_string(),
        "dl-123".to_string(),
    ])?;
    assert_eq!(ui.endpoint.port, 49123);
    assert_eq!(ui.endpoint.config_dir, PathBuf::from("custom-cfg"));
    assert_eq!(ui.completed_id.as_deref(), Some("dl-123"));
    assert!(!ui.check_only);

    assert!(parse_ui_args(["--completed".to_string(), "   ".to_string()]).is_err());
    assert!(parse_ui_args(["--unknown".to_string()]).is_err());

    let tray = parse_tray_args(["-p".to_string(), "49124".to_string(), "--check".to_string()])?;
    assert_eq!(tray.endpoint.port, 49124);
    assert!(tray.check_only);
    Ok(())
}

#[test]
fn close_action_and_tray_completion_decisions_match_lifecycle_rules() {
    assert_eq!(decide_close_action(true, 0), CloseAction::ExitUiOnly);
    assert_eq!(decide_close_action(true, 3), CloseAction::ExitUiOnly);
    assert_eq!(decide_close_action(false, 0), CloseAction::ShutdownAll);
    assert_eq!(
        decide_close_action(false, 2),
        CloseAction::ConfirmActiveDownloads
    );

    assert!(should_tray_spawn_completion(true, false));
    assert!(!should_tray_spawn_completion(true, true));
    assert!(!should_tray_spawn_completion(false, false));
    assert!(!should_tray_spawn_completion(false, true));
}

#[test]
fn settings_draft_updates_fields_and_preserves_unexposed_settings() -> anyhow::Result<()> {
    let mut base = Settings::default();
    base.proxy.mode = ProxyMode::Socks5;
    base.proxy.host = "127.0.0.1".to_string();
    base.proxy.port = 1080;

    let mut draft = SettingsDraft::from_settings(&base);
    draft.download_dir = "C:\\Downloads".to_string();
    draft.max_connections = 12;
    draft.bandwidth_limit_kbps = 512;
    draft.autostart = true;
    draft.close_to_tray = false;
    draft.show_completion_dialog = false;

    let updated = draft
        .apply_to(&base)
        .map_err(|err| anyhow::anyhow!("unexpected validation error: {err}"))?;
    assert_eq!(updated.general.download_dir, PathBuf::from("C:\\Downloads"));
    assert_eq!(updated.general.max_connections, 12);
    assert_eq!(updated.general.bandwidth_limit_kbps, 512);
    assert!(updated.general.autostart);
    assert!(!updated.general.close_to_tray);
    assert!(!updated.general.show_completion_dialog);
    assert_eq!(updated.proxy.mode, ProxyMode::Socks5);
    assert_eq!(updated.proxy.port, 1080);

    draft.download_dir = "   ".to_string();
    assert!(draft.apply_to(&base).is_err());
    Ok(())
}

#[test]
fn filter_tabs_icon_and_safe_path_checks_work() {
    assert!(FilterTab::All.matches(PersistedStatus::Downloading));
    assert!(FilterTab::Active.matches(PersistedStatus::Queued));
    assert!(!FilterTab::Active.matches(PersistedStatus::Paused));
    assert!(FilterTab::Paused.matches(PersistedStatus::Failed));
    assert!(FilterTab::Completed.matches(PersistedStatus::Completed));

    let rgba = generate_rgba_icon();
    assert_eq!(rgba.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
    assert!(rgba.iter().any(|&b| b != 0));

    let temp = TempDir::new().unwrap();
    let existing = temp.path().join("archive.zip");
    std::fs::write(&existing, b"ok").unwrap();
    assert!(is_safe_open_path(&existing));
    assert!(!is_safe_open_path(&temp.path().join("missing.zip")));
    assert!(!is_safe_open_path(Path::new("relative.zip")));
    assert!(!is_safe_open_path(Path::new("https://example.com/")));
    assert!(!is_safe_open_path(Path::new("")));
    assert!(!is_safe_open_path(Path::new("-flag")));
    assert!(!is_safe_open_path(Path::new("/tmp/bad\npath")));
    assert!(!is_safe_open_path(Path::new("/tmp/bad\rpath")));

    let item = DownloadItem {
        id: "dl-1".to_string(),
        url: "https://example.com/a.zip".to_string(),
        filename: "a.zip".to_string(),
        dest_path: PathBuf::from("/tmp/a.zip"),
        category: None,
        status: PersistedStatus::Completed,
        downloaded_bytes: 2048,
        total_bytes: Some(2048),
        speed_bps: 0,
        active_workers: 0,
        segments: vec![],
        last_error: None,
    };
    let subtitle = completion_dialog_subtitle(&item);
    assert!(subtitle.contains("2.0 KB"));
    assert!(subtitle.contains("a.zip"));
}

#[test]
fn instance_guard_detects_running_focuses_and_cleans_up_on_drop() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    assert!(!is_instance_running(dir.path(), UI_INSTANCE_FILE));
    assert!(!focus_existing_ui(dir.path()));

    let focuses = Arc::new(AtomicUsize::new(0));
    let focuses_cb = focuses.clone();
    {
        let _guard = bind_instance(dir.path(), UI_INSTANCE_FILE, move || {
            focuses_cb.fetch_add(1, Ordering::SeqCst);
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(UI_INSTANCE_FILE))?
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let raw = std::fs::read_to_string(dir.path().join(UI_INSTANCE_FILE))?;
        let port: u16 = raw
            .split_whitespace()
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing port in instance file"))?
            .parse()?;
        {
            use std::io::Write;
            let mut bad_conn = std::net::TcpStream::connect(("127.0.0.1", port))?;
            bad_conn.write_all(&vec![b'A'; 4096])?;
            bad_conn.write_all(b"\n")?;
        }
        {
            use std::io::Write;
            let mut wrong_nonce = std::net::TcpStream::connect(("127.0.0.1", port))?;
            wrong_nonce.write_all(b"00000000000000000000000000000000 FOCUS\n")?;
        }
        assert_eq!(focuses.load(Ordering::SeqCst), 0);
        assert!(is_instance_running(dir.path(), UI_INSTANCE_FILE));
        assert!(focus_existing_ui(dir.path()));
        assert_eq!(focuses.load(Ordering::SeqCst), 1);

        let _tray_guard = bind_instance(dir.path(), TRAY_INSTANCE_FILE, || {})?;
        assert!(is_instance_running(dir.path(), TRAY_INSTANCE_FILE));
    }

    assert!(!is_instance_running(dir.path(), UI_INSTANCE_FILE));
    assert!(!dir.path().join(UI_INSTANCE_FILE).exists());
    assert!(!dir.path().join(TRAY_INSTANCE_FILE).exists());
    Ok(())
}

#[tokio::test]
async fn win_binaries_check_mode_connects_to_running_daemon() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let daemon = start_server(ServerConfig {
        port: 0,
        config_dir: dir.path().to_path_buf(),
        autostart_path: Some(dir.path().join("autostart-test")),
        exec_path: Some("lindm-daemon".to_string()),
        initial_settings: None,
    })
    .await?;

    let port = daemon.addr.port().to_string();
    let cfg = dir.path().to_path_buf();

    let (port_ui, cfg_ui) = (port.clone(), cfg.clone());
    let ui_out = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_lindm-ui-win"))
            .arg("--port")
            .arg(&port_ui)
            .arg("--config-dir")
            .arg(&cfg_ui)
            .arg("--check")
            .output()
    })
    .await??;

    let tray_out = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_lindm-tray"))
            .arg("--port")
            .arg(&port)
            .arg("--config-dir")
            .arg(&cfg)
            .arg("--check")
            .output()
    })
    .await??;

    daemon.shutdown().await?;

    assert!(
        ui_out.status.success(),
        "lindm-ui-win --check failed: {}",
        String::from_utf8_lossy(&ui_out.stderr)
    );
    assert!(String::from_utf8(ui_out.stdout)?.contains("lindm-ui-win connected to lindm-daemon"));

    assert!(
        tray_out.status.success(),
        "lindm-tray --check failed: {}",
        String::from_utf8_lossy(&tray_out.stderr)
    );
    assert!(String::from_utf8(tray_out.stdout)?.contains("lindm-tray connected to lindm-daemon"));
    Ok(())
}

#[test]
fn atomic_flag_guard_resets_on_drop_and_panic() {
    let flag = Arc::new(AtomicBool::new(false));
    {
        let guard = AtomicFlagGuard::try_acquire(&flag);
        assert!(guard.is_some());
        assert!(flag.load(Ordering::Acquire));
        assert!(AtomicFlagGuard::try_acquire(&flag).is_none());
    }
    assert!(!flag.load(Ordering::Acquire));

    let panic_flag = Arc::clone(&flag);
    let panicked = std::panic::catch_unwind(move || {
        let _guard = AtomicFlagGuard::try_acquire(&panic_flag);
        assert!(panic_flag.load(Ordering::Acquire));
        panic!("simulated task panic");
    });
    assert!(panicked.is_err());
    assert!(!flag.load(Ordering::Acquire));
}

#[tokio::test]
async fn ensure_daemon_running_connects_and_retries_transient_failures() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let daemon = start_server(ServerConfig {
        port: 0,
        config_dir: dir.path().to_path_buf(),
        autostart_path: Some(dir.path().join("autostart-test")),
        exec_path: Some("lindm-daemon".to_string()),
        initial_settings: None,
    })
    .await?;

    let endpoint = lindm_client::DaemonEndpoint {
        port: daemon.addr.port(),
        config_dir: dir.path().to_path_buf(),
        daemon_bin: None,
    };

    let client = ensure_daemon_running(&endpoint)
        .await
        .ok_or_else(|| anyhow::anyhow!("expected ensure_daemon_running to connect"))?;
    assert_eq!(client.health().await?.status, "ok");

    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_cb = Arc::clone(&attempts);
    let ep_retry = endpoint.clone();
    let retried = retry_connect_daemon(3, std::time::Duration::from_millis(5), move || {
        let n = attempts_cb.fetch_add(1, Ordering::SeqCst);
        let ep = ep_retry.clone();
        async move {
            if n == 0 {
                anyhow::bail!("transient startup error")
            }
            lindm_client::DaemonClient::connect_or_spawn(ep).await
        }
    })
    .await;
    assert!(retried.is_some());
    assert_eq!(attempts.load(Ordering::SeqCst), 2);

    daemon.shutdown().await?;
    Ok(())
}
