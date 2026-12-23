use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use lindm_client::{
    load_ui_layout, save_ui_layout, DownloadItem, SortColumn, SortDirection, FILE_NAME_MIN_WIDTH,
    METRIC_COLUMN_COUNT,
};
use lindm_core::{PersistedStatus, ProxyMode, Settings, SpawnMode};
use lindm_daemon::{start_server, ServerConfig};
use lindm_ui_win::cli::{parse_tray_args, parse_ui_args, StartupAction};
use lindm_ui_win::icon::{generate_rgba_icon, ICON_SIZE};
use lindm_ui_win::instance::{
    bind_instance_with_commands, is_instance_running, send_ui_command, InstanceCommand,
    TRAY_INSTANCE_FILE, UI_INSTANCE_FILE,
};
use lindm_ui_win::shell::{ensure_daemon_running, retry_connect_daemon};
use lindm_ui_win::state::{
    decide_close_action, should_standalone_progress_run, should_tray_spawn_popup,
    should_tray_spawn_progress_window, AtomicFlagGuard, CloseAction, ProgressDispatchTracker,
    ProgressWindowLayout, RaiseAction, RaisePulse, SelectionState, SettingsDraft,
    TableColumnLayout, TableViewState, MAIN_WINDOW_DEFAULT_WIDTH, PROGRESS_WINDOW_HEIGHT,
    PROGRESS_WINDOW_MIN_HEIGHT, PROGRESS_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_WIDTH, TABLE_CELL_PAD_X,
    TABLE_HEADER_HEIGHT, TABLE_METRIC_DEFAULTS, TABLE_METRIC_MAXS, TABLE_METRIC_MINS,
    TABLE_ROW_HEIGHT,
};
use lindm_ui_win::theme::{
    contrast_ratio, load_theme_preference, save_theme_preference, windows_font_candidates,
    ResolvedTheme, ThemePalette, ThemePreference,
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

    assert!(should_tray_spawn_popup(true, false));
    assert!(!should_tray_spawn_popup(true, true));
    assert!(!should_tray_spawn_popup(false, false));
    assert!(!should_tray_spawn_popup(false, true));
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
fn icon_and_windows_font_candidates_work() {
    let rgba = generate_rgba_icon();
    assert_eq!(rgba.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
    assert!(rgba.as_chunks::<4>().0.contains(&[48, 75, 142, 255]));
    assert!(rgba.as_chunks::<4>().0.contains(&[131, 215, 234, 255]));
    assert!(!rgba.as_chunks::<4>().0.contains(&[13, 110, 110, 255]));

    let default_paths = windows_font_candidates(None, "segoeui.ttf");
    assert_eq!(default_paths.len(), 1);
    assert!(default_paths[0].to_string_lossy().contains("segoeui.ttf"));

    let custom_paths = windows_font_candidates(Some(r"D:\Windows"), "seguisb.ttf");
    assert_eq!(custom_paths.len(), 2);
    assert!(custom_paths[0].to_string_lossy().contains("seguisb.ttf"));
}

#[test]
fn instance_guard_detects_running_focuses_and_cleans_up_on_drop() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    assert!(!is_instance_running(dir.path(), UI_INSTANCE_FILE));
    assert!(!send_ui_command(dir.path(), InstanceCommand::Focus));

    let focuses = Arc::new(AtomicUsize::new(0));
    let focuses_cb = focuses.clone();
    {
        let _guard = bind_instance_with_commands(dir.path(), UI_INSTANCE_FILE, move |cmd| {
            if cmd == InstanceCommand::Focus {
                focuses_cb.fetch_add(1, Ordering::SeqCst);
            }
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
        assert!(send_ui_command(dir.path(), InstanceCommand::Focus));
        assert_eq!(focuses.load(Ordering::SeqCst), 1);

        let _tray_guard = bind_instance_with_commands(dir.path(), TRAY_INSTANCE_FILE, |_| {})?;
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
        ..ServerConfig::default()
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
        ..ServerConfig::default()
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
    draft.preserve_server_mtime = true;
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
    assert!(updated.general.preserve_server_mtime);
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
fn selection_state_tracks_click_shift_ctrl_and_select_all() {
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
}

#[test]
fn theme_preferences_wcag_contrast_and_ipc_startup_commands_work() -> anyhow::Result<()> {
    assert_eq!(ThemePreference::default(), ThemePreference::Light);
    assert_eq!(ThemePreference::Light.resolve(), ResolvedTheme::Light);
    assert_eq!(ThemePreference::Dark.resolve(), ResolvedTheme::Dark);
    assert_eq!(ThemePreference::Light.label(), "Light");
    assert_eq!(ThemePreference::Dark.label(), "Dark");
    assert_ne!(ThemePalette::DARK.canvas, ThemePalette::LIGHT.canvas);
    assert_ne!(ThemePalette::DARK.accent, ThemePalette::LIGHT.accent);

    for (name, palette) in [("Light", ThemePalette::LIGHT), ("Dark", ThemePalette::DARK)] {
        for (pair, fg, bg) in [
            ("text/canvas", palette.text, palette.canvas),
            ("text/chrome", palette.text, palette.chrome),
            ("text/surface", palette.text, palette.surface),
            ("text/row_selected", palette.text, palette.row_selected),
            ("text/row_hover", palette.text, palette.row_hover),
            ("text_muted/canvas", palette.text_muted, palette.canvas),
            ("text_muted/chrome", palette.text_muted, palette.chrome),
            ("text_muted/surface", palette.text_muted, palette.surface),
            ("text_muted/input_bg", palette.text_muted, palette.input_bg),
            (
                "text_muted/row_selected",
                palette.text_muted,
                palette.row_selected,
            ),
            ("accent_text/accent", palette.accent_text, palette.accent),
            (
                "accent_text/accent_hover",
                palette.accent_text,
                palette.accent_hover,
            ),
            (
                "accent_text/accent_active",
                palette.accent_text,
                palette.accent_active,
            ),
            ("accent_link/canvas", palette.accent_link, palette.canvas),
            ("accent_link/surface", palette.accent_link, palette.surface),
            (
                "accent_link/row_selected",
                palette.accent_link,
                palette.row_selected,
            ),
            ("accent_link/info_bg", palette.accent_link, palette.info_bg),
            ("error/canvas", palette.error, palette.canvas),
            ("error/surface", palette.error, palette.surface),
            ("error/row_selected", palette.error, palette.row_selected),
            ("success/canvas", palette.success, palette.canvas),
            (
                "success/row_selected",
                palette.success,
                palette.row_selected,
            ),
            ("warning_text/canvas", palette.warning_text, palette.canvas),
            (
                "warning_text/row_selected",
                palette.warning_text,
                palette.row_selected,
            ),
            (
                "destructive_text/destructive",
                palette.destructive_text,
                palette.destructive,
            ),
        ] {
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 4.5,
                "{name} {pair} contrast {ratio:.2}:1 fell below WCAG AA 4.5:1"
            );
        }
        for (pair, fg, bg) in [
            ("accent/chrome", palette.accent, palette.chrome),
            ("accent/surface", palette.accent, palette.surface),
            ("accent/canvas", palette.accent, palette.canvas),
            ("border/surface", palette.border, palette.surface),
            ("border/input_bg", palette.border, palette.input_bg),
            ("border/chrome", palette.border, palette.chrome),
            ("border/canvas", palette.border, palette.canvas),
        ] {
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 3.0,
                "{name} {pair} non-text contrast {ratio:.2}:1 fell below WCAG 1.4.11 3.0:1"
            );
        }
    }

    let dir = TempDir::new()?;
    assert_eq!(load_theme_preference(dir.path()), ThemePreference::Light);
    save_theme_preference(dir.path(), ThemePreference::Dark);
    assert_eq!(load_theme_preference(dir.path()), ThemePreference::Dark);
    save_theme_preference(dir.path(), ThemePreference::Light);
    assert_eq!(load_theme_preference(dir.path()), ThemePreference::Light);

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
fn table_column_layout_viewport_locks_and_splits_neighbors() -> anyhow::Result<()> {
    assert_eq!(TABLE_ROW_HEIGHT, 30.0);
    assert_eq!(TABLE_HEADER_HEIGHT, 30.0);
    assert_eq!(TABLE_CELL_PAD_X, 10.0);

    // Default unmaximized window fits all 6 columns with File Name absorbing remaining space.
    let metric_defaults_sum: f32 = TABLE_METRIC_DEFAULTS.iter().sum();
    assert_eq!(metric_defaults_sum, 580.0);
    assert!(
        metric_defaults_sum + FILE_NAME_MIN_WIDTH <= MAIN_WINDOW_DEFAULT_WIDTH,
        "metric defaults ({metric_defaults_sum}) + File Name min ({FILE_NAME_MIN_WIDTH}) exceed default width ({MAIN_WINDOW_DEFAULT_WIDTH})"
    );
    assert!(
        TABLE_METRIC_DEFAULTS[4] >= 140.0,
        "Last Try default width must be >= 140px"
    );

    // Every viewport width (narrow, default, wide, maximized, ultra-wide) yields exact 100% fill.
    for viewport in [
        512.0_f32,
        768.0,
        MAIN_WINDOW_DEFAULT_WIDTH,
        1280.0,
        1920.0,
        2560.0,
    ] {
        let layout = TableColumnLayout::compute(viewport, TABLE_METRIC_DEFAULTS);
        let sum: f32 = layout.columns.iter().map(|c| c.width).sum();
        assert!(
            (sum - viewport).abs() < 0.01,
            "viewport {viewport} sum(widths)={sum} != viewport"
        );
        assert!(
            (layout.total_width() - viewport).abs() < 0.01,
            "viewport {viewport} right edge={} != viewport",
            layout.total_width()
        );
        assert_eq!(layout.columns[0].x, 0.0);
        for idx in 1..6 {
            assert!(
                (layout.columns[idx].x - layout.columns[idx - 1].right()).abs() < 0.01,
                "columns must be contiguous without gaps"
            );
        }
        if viewport >= FILE_NAME_MIN_WIDTH + metric_defaults_sum {
            assert!((layout.columns[0].width - (viewport - metric_defaults_sum)).abs() < 0.01);
            for m_idx in 0..METRIC_COLUMN_COUNT {
                assert_eq!(
                    layout.columns[m_idx + 1].width,
                    TABLE_METRIC_DEFAULTS[m_idx]
                );
            }
        } else if viewport >= FILE_NAME_MIN_WIDTH + TABLE_METRIC_MINS.iter().sum::<f32>() {
            assert!((layout.columns[0].width - FILE_NAME_MIN_WIDTH).abs() < 0.01);
            for m_idx in 0..METRIC_COLUMN_COUNT {
                assert!(layout.columns[m_idx + 1].width >= TABLE_METRIC_MINS[m_idx] - 0.01);
            }
        }
    }

    // Clamping out-of-range metric widths respects per-column mins and maxs.
    let clamped = TableColumnLayout::compute(1400.0, [5.0, 9999.0, -20.0, 1200.0, 0.0]);
    assert_eq!(clamped.columns[1].width, TABLE_METRIC_MINS[0]);
    assert_eq!(clamped.columns[2].width, TABLE_METRIC_MAXS[1]);
    assert_eq!(clamped.columns[3].width, TABLE_METRIC_MINS[2]);
    assert_eq!(clamped.columns[4].width, TABLE_METRIC_MAXS[3]);
    assert_eq!(clamped.columns[5].width, TABLE_METRIC_MINS[4]);
    assert!((clamped.total_width() - 1400.0).abs() < 0.01);

    // Dragging any of the 5 internal dividers keeps sum(widths) == viewport_width invariant
    // and never moves the right edge of Last Try.
    let viewport = 1280.0_f32;
    for div_idx in 0..METRIC_COLUMN_COUNT {
        let mut state = TableViewState::default();
        for delta in [32.0_f32, -48.0, 10_000.0, -10_000.0] {
            let before = state.layout(viewport);
            let _ = state.drag_divider(div_idx, delta, viewport);
            let after = state.layout(viewport);
            let sum: f32 = after.columns.iter().map(|c| c.width).sum();
            assert!(
                (sum - viewport).abs() < 0.01,
                "divider {div_idx} drag {delta} broke sum(widths)={sum}"
            );
            assert!(
                (after.columns[5].right() - viewport).abs() < 0.01,
                "divider {div_idx} drag {delta} moved Last Try right edge to {}",
                after.columns[5].right()
            );
            assert!(
                after.columns[0].width >= FILE_NAME_MIN_WIDTH - 0.01,
                "divider {div_idx} drag {delta} crushed File Name below min"
            );
            if div_idx > 0 {
                // Neighbor split between two metric columns leaves File Name and total metric sum invariant.
                assert!(
                    (after.columns[0].width - before.columns[0].width).abs() < 0.01,
                    "internal metric divider {div_idx} must not alter File Name width"
                );
            }
            for m_idx in 0..METRIC_COLUMN_COUNT {
                assert!(
                    state.metric_widths[m_idx] >= TABLE_METRIC_MINS[m_idx] - 0.01
                        && state.metric_widths[m_idx] <= TABLE_METRIC_MAXS[m_idx] + 0.01
                );
            }
        }
        assert!(state.reset_divider(div_idx));
        if div_idx == 0 {
            assert_eq!(state.metric_widths[0], TABLE_METRIC_DEFAULTS[0]);
        } else {
            assert_eq!(
                state.metric_widths[div_idx - 1],
                TABLE_METRIC_DEFAULTS[div_idx - 1]
            );
            assert_eq!(state.metric_widths[div_idx], TABLE_METRIC_DEFAULTS[div_idx]);
        }
    }

    // Maximizing 980 -> 1920 -> 2560 -> 980 ALWAYS fills 100% EVEN AFTER dragging and reloading ui-layout.json.
    let dir = TempDir::new()?;
    let mut dragged = TableViewState::default();
    assert!(dragged.drag_divider(0, -30.0, MAIN_WINDOW_DEFAULT_WIDTH));
    assert!(dragged.drag_divider(2, 24.0, MAIN_WINDOW_DEFAULT_WIDTH));
    let prefs = dragged.to_prefs(SortColumn::Size, SortDirection::Asc);
    save_ui_layout(dir.path(), &prefs)?;

    let reloaded_prefs = load_ui_layout(dir.path());
    let reloaded = TableViewState::from_prefs(&reloaded_prefs);
    for viewport in [
        MAIN_WINDOW_DEFAULT_WIDTH,
        1920.0_f32,
        2560.0,
        MAIN_WINDOW_DEFAULT_WIDTH,
    ] {
        let layout = reloaded.layout(viewport);
        let sum: f32 = layout.columns.iter().map(|c| c.width).sum();
        assert!(
            (sum - viewport).abs() < 0.01,
            "reloaded layout at {viewport}px left dead space (sum={sum})"
        );
        assert!((layout.columns[5].right() - viewport).abs() < 0.01);
    }
    Ok(())
}

#[test]
fn raise_pulse_avoids_sticky_topmost() {
    let mut pulse = RaisePulse::start();
    assert_eq!(pulse.step(), RaiseAction::RaiseTopmost);
    assert_eq!(pulse.step(), RaiseAction::RaiseTopmost);
    assert_eq!(pulse.step(), RaiseAction::RestoreNormal);
    assert_eq!(pulse.step(), RaiseAction::Done);
    assert_eq!(pulse.step(), RaiseAction::Done);
}

#[test]
fn progress_dispatch_suppresses_tray_when_main_ui_running_and_deduplicates_per_id(
) -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let mut tracker = ProgressDispatchTracker::default();

    // MainWindowApp alive: tray must never spawn --progress and standalone must exit.
    {
        let _main_guard = bind_instance_with_commands(dir.path(), UI_INSTANCE_FILE, |_| {})?;
        assert!(!should_standalone_progress_run(dir.path()));
        assert!(!should_tray_spawn_progress_window(
            &mut tracker,
            dir.path(),
            "dl-1",
            true
        ));
        assert!(!tracker.is_claimed("dl-1"));
    }

    // Tray-only mode: spawns once per download ID and deduplicates repeats.
    assert!(should_standalone_progress_run(dir.path()));
    assert!(!should_tray_spawn_progress_window(
        &mut tracker,
        dir.path(),
        "dl-1",
        false
    ));
    assert!(should_tray_spawn_progress_window(
        &mut tracker,
        dir.path(),
        "dl-1",
        true
    ));
    assert!(!should_tray_spawn_progress_window(
        &mut tracker,
        dir.path(),
        "dl-1",
        true
    ));
    assert!(should_tray_spawn_progress_window(
        &mut tracker,
        dir.path(),
        "dl-2",
        true
    ));

    // Prune completed/cancelled IDs while retaining still-active IDs.
    let active: std::collections::HashSet<String> = ["dl-2".to_string()].into_iter().collect();
    tracker.retain_existing(&active);
    assert!(!tracker.is_claimed("dl-1"));
    assert!(tracker.is_claimed("dl-2"));
    assert!(!should_tray_spawn_progress_window(
        &mut tracker,
        dir.path(),
        "dl-2",
        true
    ));
    assert!(should_tray_spawn_progress_window(
        &mut tracker,
        dir.path(),
        "dl-1",
        true
    ));

    tracker.release("dl-1");
    assert!(!tracker.is_claimed("dl-1"));
    Ok(())
}

#[test]
fn progress_window_layout_fits_segments_bar_and_pinned_footer_without_clipping() {
    const {
        assert!(PROGRESS_WINDOW_WIDTH >= PROGRESS_WINDOW_MIN_WIDTH);
        assert!(PROGRESS_WINDOW_HEIGHT >= PROGRESS_WINDOW_MIN_HEIGHT);
    }

    let min_layout = ProgressWindowLayout::compute(PROGRESS_WINDOW_MIN_HEIGHT);
    assert!(
        min_layout.fits_without_clipping(),
        "minimum height {} clips progress content (required {}, footer_top {})",
        min_layout.viewport_height,
        min_layout.body_required_height,
        min_layout.footer_top
    );

    let default_layout = ProgressWindowLayout::compute(PROGRESS_WINDOW_HEIGHT);
    assert!(
        default_layout.fits_without_clipping(),
        "default height {} clips progress content (required {}, footer_top {})",
        default_layout.viewport_height,
        default_layout.body_required_height,
        default_layout.footer_top
    );
    assert!(
        default_layout.footer_top - default_layout.body_required_height >= 24.0,
        "expected comfortable vertical breathing room above pinned footer"
    );

    // Verify the legacy 320px height would have clipped so the geometry check is non-tautological.
    assert!(!ProgressWindowLayout::compute(320.0).fits_without_clipping());

    // At 100%, 125%, and 150% Windows DPI scaling, logical layout points scale proportionally.
    for dpi_scale in [1.0_f32, 1.25, 1.5] {
        let physical_required = default_layout.body_required_height * dpi_scale;
        let physical_footer_top = default_layout.footer_top * dpi_scale;
        assert!(physical_required < physical_footer_top);
    }
}

#[test]
fn concurrent_bind_instance_with_commands_allows_exactly_one_winner() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let config_dir = dir.path().to_path_buf();
    let threads = 8usize;
    let barrier = Arc::new(std::sync::Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);

    for _ in 0..threads {
        let cfg = config_dir.clone();
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            bind_instance_with_commands(&cfg, UI_INSTANCE_FILE, |_| {})
        }));
    }

    let mut guards = Vec::new();
    for handle in handles {
        let res = handle
            .join()
            .map_err(|_| anyhow::anyhow!("worker thread panicked"))?;
        if let Ok(guard) = res {
            guards.push(guard);
        }
    }

    assert_eq!(
        guards.len(),
        1,
        "expected exactly one winner from concurrent bind_instance_with_commands calls"
    );
    assert!(is_instance_running(dir.path(), UI_INSTANCE_FILE));

    // Dropping the single winning guard must release the lock so a subsequent bind succeeds.
    drop(guards);
    assert!(!is_instance_running(dir.path(), UI_INSTANCE_FILE));
    let _next = bind_instance_with_commands(dir.path(), UI_INSTANCE_FILE, |_| {})?;
    assert!(is_instance_running(dir.path(), UI_INSTANCE_FILE));
    Ok(())
}
