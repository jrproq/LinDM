use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use lindm_client::{DownloadItem, DownloadView, PairingRequest};
use lindm_core::{PersistedStatus, ProxyMode, SegmentSnapshot, Settings, SpawnMode};
use lindm_daemon::{start_server, ServerConfig};
use lindm_ui_win::cli::{parse_tray_args, parse_ui_args, StartupAction};
use lindm_ui_win::icon::{generate_rgba_icon, ICON_SIZE};
use lindm_ui_win::instance::{
    bind_instance, bind_instance_with_commands, focus_existing_ui, is_instance_running,
    send_ui_command, InstanceCommand, TRAY_INSTANCE_FILE, UI_INSTANCE_FILE,
};
use lindm_ui_win::shell::{ensure_daemon_running, is_safe_open_path, retry_connect_daemon};
use lindm_ui_win::state::{
    completion_dialog_subtitle, count_label, decide_close_action, detect_newly_started_ids,
    format_batch_status, format_conns, format_eta_clean, format_pairing_label_clean,
    format_speed_clean, matches_search, should_delete_file_for, should_tray_spawn_completion,
    should_tray_spawn_progress, snapshot_completed_ids, AtomicFlagGuard, CloseAction, FilterTab,
    RaiseAction, RaisePulse, SelectionState, SelectionSummary, SettingsDraft, TableColumnLayout,
    TABLE_COL_GAP, TABLE_CONNS_W, TABLE_ETA_W, TABLE_NAME_MIN_W, TABLE_PAD_X, TABLE_PROGRESS_W,
    TABLE_SIZE_W, TABLE_SPEED_W,
};
use lindm_ui_win::theme::{ResolvedTheme, ThemePalette, ThemePreference};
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
    assert_eq!(ui.progress_id, None);
    assert_eq!(ui.startup_action, None);
    assert!(!ui.check_only);

    let progress_ui = parse_ui_args(["--progress".to_string(), "dl-456".to_string()])?;
    assert_eq!(progress_ui.progress_id.as_deref(), Some("dl-456"));
    assert!(parse_ui_args(["--progress".to_string(), "   ".to_string()]).is_err());

    let add_ui = parse_ui_args(["--add-url".to_string()])?;
    assert_eq!(add_ui.startup_action, Some(StartupAction::AddUrl));
    let settings_ui = parse_ui_args(["--settings".to_string()])?;
    assert_eq!(settings_ui.startup_action, Some(StartupAction::Settings));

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
    assert!(rgba.chunks_exact(4).any(|px| px == [48, 75, 142, 255]));
    assert!(rgba.chunks_exact(4).any(|px| px == [131, 215, 234, 255]));
    assert!(!rgba.chunks_exact(4).any(|px| px == [13, 110, 110, 255]));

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
        referer: None,
        resumable: true,
        temp_path: None,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_060,
        status: PersistedStatus::Completed,
        downloaded_bytes: 2048,
        total_bytes: Some(2048),
        speed_bps: 0,
        active_workers: 0,
        segments: vec![],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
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

#[test]
fn settings_draft_supports_all_three_tabs_and_credentials() -> anyhow::Result<()> {
    let base = Settings::default();
    let mut draft = SettingsDraft::from_settings(&base);
    draft.download_dir = "C:\\Downloads".to_string();
    draft.temp_dir = "C:\\Temp".to_string();
    draft.create_category_folders = true;
    draft.preserve_server_mtime = false;
    draft.max_concurrent_downloads = 5;
    draft.spawn_mode = SpawnMode::OneByOne;
    draft.default_ua = "LinDM-Win/1.0".to_string();
    draft.force_default_ua = true;
    draft.proxy_mode = ProxyMode::Http;
    draft.proxy_host = "127.0.0.1".to_string();
    draft.proxy_port = 8080;
    draft.proxy_use_auth = true;
    draft.proxy_username = "alice".to_string();
    draft.proxy_password = "secret".to_string();

    draft.new_cred_domain = "files.example.com".to_string();
    draft.new_cred_username = "bob".to_string();
    draft.new_cred_password = "pw".to_string();
    assert!(draft.add_credential());
    assert!(draft.new_cred_domain.is_empty());
    assert_eq!(draft.passwords.entries.len(), 1);

    let updated = draft
        .apply_to(&base)
        .map_err(|err| anyhow::anyhow!("unexpected validation error: {err}"))?;
    assert_eq!(updated.general.temp_dir, PathBuf::from("C:\\Temp"));
    assert!(updated.general.create_category_folders);
    assert!(!updated.general.preserve_server_mtime);
    assert_eq!(updated.general.max_concurrent_downloads, 5);
    assert_eq!(updated.general.spawn_mode, SpawnMode::OneByOne);
    assert_eq!(updated.general.default_ua, "LinDM-Win/1.0");
    assert!(updated.general.force_default_ua);
    assert_eq!(updated.proxy.mode, ProxyMode::Http);
    assert_eq!(updated.proxy.host, "127.0.0.1");
    assert_eq!(updated.proxy.port, 8080);
    assert_eq!(
        updated.proxy.auth.as_ref().map(|a| a.username.as_str()),
        Some("alice")
    );
    assert_eq!(updated.passwords.entries.len(), 1);

    assert!(draft.remove_credential("files.example.com"));
    assert!(draft.passwords.entries.is_empty());
    Ok(())
}

#[test]
fn selection_state_search_and_clean_formatters_work() {
    let order = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let mut sel = SelectionState::default();
    sel.click_row("a", &order, false, false);
    assert_eq!(sel.ids_in_order(&order), vec!["a"]);

    sel.click_row("c", &order, false, true);
    assert_eq!(sel.ids_in_order(&order), vec!["a", "b", "c"]);

    sel.click_row("b", &order, true, false);
    assert_eq!(sel.ids_in_order(&order), vec!["a", "c"]);

    sel.clear();
    assert!(sel.is_empty());
    sel.select_all(&order);
    assert_eq!(sel.len(), 3);

    let item_dl = DownloadItem {
        id: "a".to_string(),
        url: "https://cdn.example.com/archive.tar.gz".to_string(),
        filename: "archive.tar.gz".to_string(),
        dest_path: PathBuf::from("/tmp/archive.tar.gz"),
        category: None,
        referer: Some("https://cdn.example.com/downloads".to_string()),
        resumable: true,
        temp_path: Some(PathBuf::from("/tmp/a.part")),
        created_at: 1_700_000_000,
        updated_at: 1_700_000_010,
        status: PersistedStatus::Downloading,
        downloaded_bytes: 1024,
        total_bytes: Some(4096),
        speed_bps: 2048,
        active_workers: 2,
        segments: vec![
            SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                end_byte: 2048,
                written_byte: 1024,
                completed: false,
            },
            SegmentSnapshot {
                segment_id: 1,
                start_byte: 2048,
                end_byte: 4096,
                written_byte: 4096,
                completed: true,
            },
        ],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    };
    let item_done = DownloadItem {
        id: "b".to_string(),
        status: PersistedStatus::Completed,
        filename: "done.iso".to_string(),
        ..item_dl.clone()
    };
    let v_dl = DownloadView::from_item(item_dl);
    let v_done = DownloadView::from_item(item_done);

    assert!(matches_search(&v_dl, "archive"));
    assert!(matches_search(&v_dl, "cdn.example.com"));
    assert!(!matches_search(&v_dl, "missing"));

    let summary = SelectionSummary::from_views(&[&v_dl, &v_done]);
    assert_eq!(summary.total, 2);
    assert_eq!(summary.pausable, 1);
    assert_eq!(summary.completed, 1);
    assert!(!summary.single_openable);

    let completed = snapshot_completed_ids(&[&v_dl, &v_done]);
    assert!(!should_delete_file_for("a", true, &completed));
    assert!(should_delete_file_for("b", true, &completed));
    assert!(!should_delete_file_for("b", false, &completed));

    let mut v_missing = v_done.clone();
    v_missing.item.id = "c".to_string();
    v_missing.item.file_missing = true;
    let missing_summary = SelectionSummary::from_views(&[&v_missing]);
    assert_eq!(missing_summary.completed, 1);
    assert_eq!(missing_summary.completed_present, 0);
    assert!(!missing_summary.single_openable);
    assert!(missing_summary.single_redownloadable);
    assert!(snapshot_completed_ids(&[&v_missing]).is_empty());

    assert_eq!(format_speed_clean(0), "-");
    assert_eq!(format_eta_clean(None), "-");
    assert_eq!(format_eta_clean(Some(65)), "01:05");
    assert_eq!(format_conns(&v_dl), "1/2");
    assert_eq!(count_label("Pause", 2, 3), "Pause (2)");
    assert_eq!(
        format_batch_status("Removed", 2, 0, " (and deleted files)"),
        "Removed 2 downloads (and deleted files)"
    );

    let req = PairingRequest {
        request_id: "r1".to_string(),
        code: "123456".to_string(),
        client_name: "Firefox".to_string(),
        origin: "moz-extension://abc".to_string(),
    };
    let banner = format_pairing_label_clean(&req);
    assert!(!banner.contains('—'));
    assert!(banner.contains("Firefox"));
}

#[test]
fn theme_preferences_and_ipc_startup_commands_work() -> anyhow::Result<()> {
    assert_eq!(ThemePreference::System.resolve(true), ResolvedTheme::Dark);
    assert_eq!(ThemePreference::System.resolve(false), ResolvedTheme::Light);
    assert_eq!(
        ThemePreference::System.toggle(ResolvedTheme::Dark),
        ThemePreference::Light
    );
    assert_ne!(ThemePalette::DARK.canvas, ThemePalette::LIGHT.canvas);
    assert_ne!(ThemePalette::DARK.accent, ThemePalette::LIGHT.accent);

    let dir = TempDir::new()?;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let _guard = bind_instance_with_commands(dir.path(), UI_INSTANCE_FILE, move |cmd| {
        if let Ok(mut lock) = seen_cb.lock() {
            lock.push(cmd);
        }
    })?;

    assert!(send_ui_command(dir.path(), InstanceCommand::OpenAddUrl));
    assert!(send_ui_command(dir.path(), InstanceCommand::OpenSettings));
    let recorded = seen
        .lock()
        .map_err(|_| anyhow::anyhow!("mutex poisoned"))?
        .clone();
    assert_eq!(
        recorded,
        vec![InstanceCommand::OpenAddUrl, InstanceCommand::OpenSettings]
    );
    Ok(())
}

#[test]
fn settings_draft_and_properties_draft_handle_progress_window_and_url_validation(
) -> anyhow::Result<()> {
    use lindm_ui_win::state::PropertiesDraft;

    let base = Settings::default();
    assert!(base.general.show_progress_window);
    let mut draft = SettingsDraft::from_settings(&base);
    assert!(draft.show_progress_window);
    draft.show_progress_window = false;
    let updated = draft
        .apply_to(&base)
        .map_err(|err| anyhow::anyhow!("unexpected validation error: {err}"))?;
    assert!(!updated.general.show_progress_window);

    let item = DownloadItem {
        id: "dl-prop".to_string(),
        url: "https://example.com/file.iso".to_string(),
        filename: "file.iso".to_string(),
        dest_path: PathBuf::from("/tmp/file.iso"),
        category: None,
        referer: Some("https://example.com/page".to_string()),
        resumable: true,
        temp_path: Some(PathBuf::from("/tmp/dl-prop.part")),
        created_at: 1_700_000_000,
        updated_at: 1_700_000_020,
        status: PersistedStatus::Paused,
        downloaded_bytes: 512,
        total_bytes: Some(1024),
        speed_bps: 0,
        active_workers: 0,
        segments: vec![],
        segment_progress: vec![],
        last_error: None,
        file_missing: false,
    };
    let mut prop = PropertiesDraft::from_item(&item);
    assert!(!prop.is_url_dirty());
    prop.url = "ftp://example.com/file.iso".to_string();
    assert!(prop.is_url_dirty());
    assert!(prop.validate_url().is_err());
    prop.url = "https://mirror.example.com/file.iso".to_string();
    assert!(prop.validate_url().is_ok());
    Ok(())
}

#[test]
fn table_column_layout_fills_width_and_keeps_metric_columns_compact() {
    for window_w in [768.0_f32, 980.0, 1440.0, 1920.0, 2560.0] {
        let inner_w = window_w - TABLE_PAD_X * 2.0;
        let layout = TableColumnLayout::compute(inner_w);

        assert_eq!(layout.filename.x, 0.0);
        assert!(layout.filename.width >= TABLE_NAME_MIN_W);
        assert_eq!(layout.size.width, TABLE_SIZE_W);
        assert_eq!(layout.progress.width, TABLE_PROGRESS_W);
        assert_eq!(layout.speed.width, TABLE_SPEED_W);
        assert_eq!(layout.eta.width, TABLE_ETA_W);
        assert_eq!(layout.conns.width, TABLE_CONNS_W);

        assert_eq!(
            layout.size.x,
            layout.filename.x + layout.filename.width + TABLE_COL_GAP
        );
        assert_eq!(
            layout.progress.x,
            layout.size.x + layout.size.width + TABLE_COL_GAP
        );
        assert_eq!(
            layout.speed.x,
            layout.progress.x + layout.progress.width + TABLE_COL_GAP
        );
        assert_eq!(
            layout.eta.x,
            layout.speed.x + layout.speed.width + TABLE_COL_GAP
        );
        assert_eq!(
            layout.conns.x,
            layout.eta.x + layout.eta.width + TABLE_COL_GAP
        );
        assert!((layout.total_width() - inner_w).abs() < 0.01);
    }

    let wide = TableColumnLayout::compute(1896.0);
    let default = TableColumnLayout::compute(956.0);
    assert!(wide.filename.width > default.filename.width + 900.0);
    assert_eq!(wide.conns.width, default.conns.width);

    let narrow = TableColumnLayout::compute(500.0);
    assert_eq!(narrow.filename.width, TABLE_NAME_MIN_W);
    assert_eq!(narrow.conns.width, TABLE_CONNS_W);
}

#[test]
fn raise_pulse_and_newly_started_detection_avoid_sticky_topmost_and_startup_popups() {
    let mut pulse = RaisePulse::start();
    assert_eq!(pulse.step(), RaiseAction::RaiseTopmost);
    assert_eq!(pulse.step(), RaiseAction::RaiseTopmost);
    assert_eq!(pulse.step(), RaiseAction::RestoreNormal);
    assert_eq!(pulse.step(), RaiseAction::Done);
    assert_eq!(pulse.step(), RaiseAction::Done);

    assert!(should_tray_spawn_progress(true, false));
    assert!(!should_tray_spawn_progress(true, true));
    assert!(!should_tray_spawn_progress(false, false));
    assert!(!should_tray_spawn_progress(false, true));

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

    let incoming = vec![
        make_item("existing-dl", PersistedStatus::Downloading),
        make_item("new-dl", PersistedStatus::Downloading),
        make_item("new-queued", PersistedStatus::Queued),
        make_item("new-paused", PersistedStatus::Paused),
        make_item("new-done", PersistedStatus::Completed),
    ];
    let prev: std::collections::HashSet<String> = ["existing-dl".to_string()].into_iter().collect();

    assert!(detect_newly_started_ids(false, &prev, &incoming).is_empty());
    assert_eq!(
        detect_newly_started_ids(true, &prev, &incoming),
        vec!["new-dl".to_string(), "new-queued".to_string()]
    );
}
