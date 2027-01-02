use std::path::Path;
use std::time::{Duration, Instant};

use rustdownload_client::{
    apply_never_show_completion_dialog, default_config_dir, format_bytes, is_safe_open_path,
    persist_disable_completion_dialog, DaemonClient, DaemonEndpoint, DaemonEvent,
    DownloadTableModel, PairingQueue, PairingRequest, ProgressFrame,
};
use rustdownload_core::{ProxyMode, Settings};
use rustdownload_daemon::{start_server, ServerConfig};
use tempfile::TempDir;

fn test_server_config(dir: &TempDir, port: u16) -> ServerConfig {
    ServerConfig {
        port,
        config_dir: dir.path().to_path_buf(),
        autostart_path: Some(dir.path().join("autostart-test")),
        exec_path: Some("rustdownload-daemon".to_string()),
        ..ServerConfig::default()
    }
}

#[test]
fn default_config_dir_matches_core_and_formatters_work() -> anyhow::Result<()> {
    assert_eq!(
        default_config_dir()?,
        rustdownload_core::default_config_dir()
    );
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1024), "1.0 KB");
    assert_eq!(format_bytes(2048), "2.0 KB");
    assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");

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
        last_error: None,
        file_missing: false,
        adaptive_concurrency_cap: None,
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

    let updated = persist_disable_completion_dialog(&client).await?;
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
        DaemonClient::run_events_loop_from_endpoint(ws_endpoint, Some(ws_client), true, tx).await;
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
fn client_formatters_and_view_serialization_work() -> anyhow::Result<()> {
    use rustdownload_client::{
        format_eta_verbose, format_exact_bytes, format_progress_window_title, format_speed_precise,
        format_timestamp_utc, DownloadItem, DownloadView,
    };
    use rustdownload_core::PersistedStatus;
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
        last_error: None,
        file_missing: false,
        options: rustdownload_client::DownloadOptions::default(),
        adaptive_concurrency_cap: None,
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

    let mut queue = rustdownload_client::PairingQueue::default();
    let req = rustdownload_client::PairingRequest {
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

#[test]
fn shared_ui_selection_filtering_formatting_and_config_helpers_work() -> anyhow::Result<()> {
    use std::collections::HashSet;
    use std::path::PathBuf;

    use rustdownload_client::{
        clipboard_download_url, completion_dialog_subtitle, count_label, detect_newly_started_ids,
        filter_view_ids, format_batch_status, format_pairing_banner_label,
        format_progress_downloaded, format_progress_file_size, format_progress_status,
        format_properties_file_size, format_properties_status, format_speed, format_table_status,
        is_pausable_status, is_resumable_status, matches_search, non_empty_trimmed, parent_folder,
        redownload_request, segment_bar_slices, should_delete_file_for, snapshot_completed_ids,
        DownloadItem, DownloadView, EndpointArgs, RemoveMode, SelectionSummary, SettingsTab,
        ABOUT_LINKS, PAIRING_APPROVE_DELAY, PAIRING_BANNER_TTL,
    };
    use rustdownload_core::{PersistedStatus, SegmentSnapshot};

    let make_item = |id: &str, status: PersistedStatus| DownloadItem {
        id: id.to_string(),
        url: format!("https://cdn.example.com/{id}.bin"),
        filename: format!("{id}.bin"),
        dest_path: PathBuf::from(format!("/tmp/{id}.bin")),
        category: Some("archives".to_string()),
        referer: Some("https://cdn.example.com/downloads".to_string()),
        resumable: true,
        temp_path: None,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_060,
        status,
        downloaded_bytes: 0,
        total_bytes: Some(1024),
        speed_bps: 0,
        active_workers: 0,
        segments: vec![],
        last_error: None,
        file_missing: false,
        options: rustdownload_client::DownloadOptions::default(),
        adaptive_concurrency_cap: None,
    };
    let make_view =
        |id: &str, status: PersistedStatus| DownloadView::from_item(make_item(id, status));

    let empty = SelectionSummary::from_views(&[]);
    assert_eq!(empty, SelectionSummary::default());
    assert!(!empty.single_openable);

    let done = make_view("d1", PersistedStatus::Completed);
    let single_done = SelectionSummary::from_views(&[&done]);
    assert_eq!(single_done.total, 1);
    assert_eq!(single_done.completed, 1);
    assert!(single_done.single_openable);

    let mut active = make_view("a1", PersistedStatus::Downloading);
    active.item.filename = "archive.tar.gz".to_string();
    active.item.url = "https://cdn.example.com/archive.tar.gz".to_string();
    active.item.downloaded_bytes = 1024;
    active.item.total_bytes = Some(4096);
    active.item.active_workers = 2;
    active.item.segments = vec![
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
    ];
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
        filter_view_ids(
            [&done, &active, &queued, &paused, &failed],
            is_pausable_status
        ),
        vec!["a1".to_string(), "q1".to_string()]
    );
    assert_eq!(
        filter_view_ids(
            [&done, &active, &queued, &paused, &failed],
            is_resumable_status
        ),
        vec!["p1".to_string(), "f1".to_string()]
    );

    let snap = snapshot_completed_ids(&[&done, &active]);
    assert!(should_delete_file_for("d1", true, &snap));
    assert!(!should_delete_file_for("a1", true, &snap));
    assert!(!should_delete_file_for("d1", false, &snap));

    let mut missing_done = make_view("d_missing", PersistedStatus::Completed);
    missing_done.item.file_missing = true;
    assert_eq!(format_table_status(&missing_done), "File missing");
    let missing_summary = SelectionSummary::from_views(&[&missing_done]);
    assert_eq!(missing_summary.completed, 1);
    assert_eq!(missing_summary.completed_present, 0);
    assert!(!missing_summary.single_openable);
    assert!(missing_summary.single_redownloadable);
    let missing_snap = snapshot_completed_ids(&[&missing_done]);
    assert!(missing_snap.is_empty());
    assert!(!should_delete_file_for("d_missing", true, &missing_snap));

    let incoming = vec![
        make_item("old-active", PersistedStatus::Downloading),
        make_item("fresh-active", PersistedStatus::Downloading),
        make_item("fresh-queued", PersistedStatus::Queued),
        make_item("fresh-paused", PersistedStatus::Paused),
        make_item("fresh-completed", PersistedStatus::Completed),
    ];
    let prev: HashSet<String> = ["old-active".to_string()].into_iter().collect();
    assert!(detect_newly_started_ids(false, &prev, &incoming).is_empty());
    assert_eq!(
        detect_newly_started_ids(true, &prev, &incoming),
        vec!["fresh-active".to_string(), "fresh-queued".to_string()]
    );

    assert!(matches_search(&active, "archive"));
    assert!(matches_search(&active, "cdn.example.com"));
    assert!(!matches_search(&active, "missing"));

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

    let chrome_banner = format_pairing_banner_label(&PairingRequest {
        request_id: "r1".to_string(),
        code: "123456".to_string(),
        client_name: "Chrome Extension".to_string(),
        origin: "chrome-extension://abcdefghijklmnop".to_string(),
    });
    assert!(chrome_banner.contains("Chrome Extension"));
    assert!(chrome_banner.contains("chrome-extension://abcdefghijklmnop"));
    assert!(!chrome_banner.contains('\u{2014}'));

    let ff_banner = format_pairing_banner_label(&PairingRequest {
        request_id: "r2".to_string(),
        code: "654321".to_string(),
        client_name: "Firefox".to_string(),
        origin: "moz-extension://abc".to_string(),
    });
    assert!(!ff_banner.contains('\u{2014}'));
    assert!(ff_banner.contains("Firefox"));

    let no_origin_banner = format_pairing_banner_label(&PairingRequest {
        request_id: "r3".to_string(),
        code: "111111".to_string(),
        client_name: "Browser".to_string(),
        origin: String::new(),
    });
    assert_eq!(no_origin_banner, "Connect Browser | Code:");

    assert_eq!(format_speed(0), "-");
    assert_eq!(format_speed(2048), "2.0 KB/s");
    assert_eq!(count_label("Pause", 2, 3), "Pause (2)");
    assert_eq!(count_label("Pause", 1, 1), "Pause");
    assert_eq!(
        format_batch_status("Removed", 2, 0, " (and deleted files)"),
        "Removed 2 downloads (and deleted files)"
    );
    assert_eq!(
        format_batch_status("Paused", 0, 2, ""),
        "Paused failed (2 failed)"
    );
    assert_eq!(
        format_batch_status("Resumed", 1, 1, ""),
        "Resumed 1 download (1 failed)"
    );

    let mut completed_item = make_item("dl-1", PersistedStatus::Completed);
    completed_item.filename = "a.zip".to_string();
    completed_item.dest_path = PathBuf::from("/tmp/a.zip");
    completed_item.downloaded_bytes = 2048;
    completed_item.total_bytes = Some(2048);
    let subtitle = completion_dialog_subtitle(&completed_item);
    assert!(subtitle.contains("2.0 KB"));
    assert!(subtitle.contains("a.zip"));

    assert_eq!(format_progress_status(&active), "Downloading...");
    assert_eq!(format_progress_file_size(Some(4096)), "4.00 KB");
    assert_eq!(format_progress_file_size(None), "Unknown");
    assert_eq!(format_progress_downloaded(&active), "1.00 KB (25.00%)");
    assert_eq!(
        format_properties_file_size(&completed_item),
        "2,048 bytes (2.00 KB)"
    );
    assert_eq!(format_properties_status(&missing_done.item), "File missing");

    let slices = segment_bar_slices(&active.item.segments, active.item.total_bytes);
    assert_eq!(slices.len(), 2);
    assert!((slices[0].start_frac - 0.0).abs() < f64::EPSILON);
    assert!((slices[0].fill_frac - 0.25).abs() < f64::EPSILON);
    assert!(!slices[0].completed);
    assert!((slices[1].start_frac - 0.5).abs() < f64::EPSILON);
    assert!((slices[1].fill_frac - 0.5).abs() < f64::EPSILON);
    assert!(slices[1].completed);

    assert_eq!(SettingsTab::General.page_index(), 0);
    assert_eq!(SettingsTab::About.page_index(), 3);
    assert_eq!(RemoveMode::RemoveFromList.warning_text(), "");
    assert!(!RemoveMode::DeleteFileKeepHistory.warning_text().is_empty());
    assert_eq!(
        RemoveMode::RemoveAndDeleteFile.confirm_label(),
        "Remove & delete file"
    );
    assert_eq!(non_empty_trimmed("  abc  "), Some("abc".to_string()));
    assert_eq!(non_empty_trimmed("   "), None);
    assert_eq!(parent_folder(Path::new("/tmp/a.zip")), Path::new("/tmp"));

    let redl = redownload_request(&completed_item);
    assert_eq!(redl.url, completed_item.url);
    assert_eq!(redl.filename.as_deref(), Some("a.zip"));
    assert_eq!(redl.referer, completed_item.referer);
    assert_eq!(redl.category, completed_item.category);

    assert_eq!(PAIRING_APPROVE_DELAY, Duration::from_millis(500));
    assert_eq!(PAIRING_BANNER_TTL, Duration::from_secs(120));
    assert_eq!(ABOUT_LINKS.len(), 4);

    let mut ep_args = EndpointArgs {
        port: 47291,
        config_dir: None,
        custom_target: false,
    };
    let mut iter = vec![
        "-p".to_string(),
        "49999".to_string(),
        "--config-dir".to_string(),
        "/tmp/rustdownload-cfg".to_string(),
        "--check".to_string(),
    ]
    .into_iter();
    let arg1 = iter.next().ok_or_else(|| anyhow::anyhow!("missing arg1"))?;
    assert!(ep_args.try_consume(&arg1, &mut iter)?);
    let arg2 = iter.next().ok_or_else(|| anyhow::anyhow!("missing arg2"))?;
    assert!(ep_args.try_consume(&arg2, &mut iter)?);
    let arg3 = iter.next().ok_or_else(|| anyhow::anyhow!("missing arg3"))?;
    assert!(!ep_args.try_consume(&arg3, &mut iter)?);
    let (ep, custom) = ep_args.resolve()?;
    assert!(custom);
    assert_eq!(ep.port, 49999);
    assert_eq!(ep.config_dir, PathBuf::from("/tmp/rustdownload-cfg"));
    Ok(())
}

#[test]
fn ndm_table_formatters_sorting_and_ui_theme_persistence_work() -> anyhow::Result<()> {
    use std::path::PathBuf;

    use rustdownload_client::{
        format_bandwidth, format_last_try, format_last_try_with_offset, format_remaining_time,
        format_table_size, format_table_status, last_try_timestamp, load_ui_theme, save_ui_theme,
        DownloadItem, DownloadTableModel, DownloadView, UiTheme,
    };
    use rustdownload_core::PersistedStatus;

    let make = |id: &str,
                status: PersistedStatus,
                downloaded: u64,
                total: Option<u64>,
                speed: u64,
                eta: Option<u64>,
                created: i64,
                updated: i64| {
        let mut view = DownloadView::from_item(DownloadItem {
            id: id.to_string(),
            url: format!("https://example.com/{id}.iso"),
            filename: format!("{id}.iso"),
            dest_path: PathBuf::from(format!("/tmp/{id}.iso")),
            category: None,
            referer: None,
            resumable: true,
            temp_path: None,
            created_at: created,
            updated_at: updated,
            status,
            downloaded_bytes: downloaded,
            total_bytes: total,
            speed_bps: speed,
            active_workers: usize::from(status == PersistedStatus::Downloading),
            segments: vec![],
            last_error: None,
            file_missing: false,
            options: rustdownload_client::DownloadOptions::default(),
            adaptive_concurrency_cap: None,
        });
        view.eta_seconds = eta;
        view
    };

    let gb = 1024 * 1024 * 1024_u64;
    let mb = 1024 * 1024_u64;

    let complete = make(
        "done",
        PersistedStatus::Completed,
        4 * gb,
        Some(4 * gb),
        0,
        None,
        100,
        200,
    );
    assert_eq!(format_table_size(&complete), "4.00 GB");
    assert_eq!(format_table_status(&complete), "Complete");
    assert_eq!(format_bandwidth(&complete), "");
    assert_eq!(format_remaining_time(&complete), "");

    let mut missing = complete.clone();
    missing.item.file_missing = true;
    assert_eq!(format_table_status(&missing), "File missing");

    let active = make(
        "active",
        PersistedStatus::Downloading,
        268 * mb,
        Some(4 * gb),
        44 * mb,
        Some(85),
        100,
        300,
    );
    assert_eq!(format_table_size(&active), "4.00 GB");
    assert_eq!(format_table_status(&active), "Downloading (6.5%)");
    assert_eq!(format_bandwidth(&active), "44.0 MB/s");
    assert_eq!(format_remaining_time(&active), "01:25");

    let paused_gb = make(
        "paused-gb",
        PersistedStatus::Paused,
        447_000_000,
        Some(3_908_420_239), // ~3.64 GB
        0,
        None,
        100,
        260,
    );
    assert_eq!(format_table_size(&paused_gb), "3.64 GB");
    assert_eq!(format_table_status(&paused_gb), "Paused (11%)");

    let stream = make(
        "stream",
        PersistedStatus::Downloading,
        7_759_462, // ~7.4 MB
        None,
        512 * 1024,
        None,
        100,
        270,
    );
    assert_eq!(format_table_size(&stream), "7.4 MB");

    let active_long = make(
        "active-long",
        PersistedStatus::Downloading,
        100,
        Some(1000),
        1024,
        Some(3665),
        100,
        300,
    );
    assert_eq!(format_remaining_time(&active_long), "01:01:05");

    let paused = make(
        "paused",
        PersistedStatus::Paused,
        690,
        Some(1000),
        0,
        Some(40),
        100,
        250,
    );
    assert_eq!(format_table_status(&paused), "Paused (69%)");
    assert_eq!(format_bandwidth(&paused), "");
    assert_eq!(format_remaining_time(&paused), "");

    let queued = make(
        "queued",
        PersistedStatus::Queued,
        0,
        None,
        0,
        None,
        100,
        100,
    );
    assert_eq!(format_table_size(&queued), "-");
    assert_eq!(format_table_status(&queued), "Queued");

    let failed = make(
        "failed",
        PersistedStatus::Failed,
        0,
        Some(1024),
        0,
        None,
        100,
        150,
    );
    assert_eq!(format_table_size(&failed), "1.0 KB");
    assert_eq!(format_table_status(&failed), "Failed");
    assert_eq!(format_bandwidth(&failed), "");
    assert_eq!(format_remaining_time(&failed), "");

    // Dec 15 2026 11:58:00 UTC -> +08:00 local is Dec 15 19:58:00
    assert_eq!(format_last_try(0), "");
    assert_eq!(
        format_last_try_with_offset(1_797_335_880, 0),
        "Dec 15 11:58:00"
    );
    assert_eq!(
        format_last_try_with_offset(1_797_335_880, 8 * 3600),
        "Dec 15 19:58:00"
    );
    assert!(!format_last_try(1_797_335_880).is_empty());

    // DownloadTableModel sorts newest-first by Last Try timestamp.
    let mut model = DownloadTableModel::default();
    model.sync_downloads(vec![
        complete.item.clone(), // updated 200
        failed.item.clone(),   // updated 150
        active.item.clone(),   // updated 300
        paused.item.clone(),   // updated 250
    ]);
    let ordered: Vec<&str> = model.iter().map(|v| v.item.id.as_str()).collect();
    assert_eq!(ordered, vec!["active", "paused", "done", "failed"]);
    assert_eq!(last_try_timestamp(&active.item), 300);

    // Upserting an older item with a fresh updated_at moves it to the top.
    let mut retried = failed.item.clone();
    retried.updated_at = 500;
    model.upsert_item(retried);
    let reordered: Vec<&str> = model.iter().map(|v| v.item.id.as_str()).collect();
    assert_eq!(reordered, vec!["failed", "active", "paused", "done"]);

    // UI theme defaults to System and persists explicit choices cleanly.
    let dir = TempDir::new()?;
    assert_eq!(load_ui_theme(dir.path()), UiTheme::System);
    save_ui_theme(dir.path(), UiTheme::Dark)?;
    assert_eq!(load_ui_theme(dir.path()), UiTheme::Dark);
    save_ui_theme(dir.path(), UiTheme::Light)?;
    assert_eq!(load_ui_theme(dir.path()), UiTheme::Light);
    save_ui_theme(dir.path(), UiTheme::System)?;
    assert_eq!(load_ui_theme(dir.path()), UiTheme::System);
    Ok(())
}

#[tokio::test]
async fn persist_disable_completion_dialog_never_sends_put_when_get_settings_fails(
) -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let get_count = Arc::new(AtomicUsize::new(0));
    let put_count = Arc::new(AtomicUsize::new(0));
    let get_count_srv = Arc::clone(&get_count);
    let put_count_srv = Arc::clone(&put_count);
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((mut sock, _)) = accepted else { break; };
                    let get_c = Arc::clone(&get_count_srv);
                    let put_c = Arc::clone(&put_count_srv);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = sock.read(&mut buf).await else { return; };
                        let req = String::from_utf8_lossy(&buf[..n]);
                        if req.starts_with("GET /api/v1/settings") {
                            get_c.fetch_add(1, Ordering::SeqCst);
                            let resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail";
                            let _ = sock.write_all(resp.as_bytes()).await;
                        } else if req.starts_with("PUT /api/v1/settings") {
                            put_c.fetch_add(1, Ordering::SeqCst);
                            let body = serde_json::to_string(&Settings::default()).unwrap_or_default();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = sock.write_all(resp.as_bytes()).await;
                        }
                        let _ = sock.shutdown().await;
                    });
                }
            }
        }
    });

    let dir = TempDir::new()?;
    let client = DaemonClient::with_token(
        DaemonEndpoint {
            port,
            config_dir: dir.path().to_path_buf(),
            daemon_bin: None,
        },
        "test-token".to_string(),
    )?;

    let res = persist_disable_completion_dialog(&client).await;
    let _ = stop_tx.send(());

    assert!(
        res.is_err(),
        "expected error when GET /api/v1/settings fails, got {res:?}"
    );
    assert_eq!(get_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        put_count.load(Ordering::SeqCst),
        0,
        "PUT /api/v1/settings must never be issued after GET /api/v1/settings fails"
    );
    Ok(())
}

#[test]
fn legacy_settings_json_without_preserve_server_mtime_defaults_to_false() -> anyhow::Result<()> {
    let mut val = serde_json::to_value(Settings::default())?;
    let general = val
        .get_mut("general")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| anyhow::anyhow!("expected general object in serialized Settings"))?;
    assert!(general.remove("preserve_server_mtime").is_some());

    let parsed: Settings = serde_json::from_value(val)?;
    assert!(!parsed.general.preserve_server_mtime);
    Ok(())
}

#[test]
fn fast_unknown_download_completing_before_sync_still_fires_completion() {
    use rustdownload_client::DownloadItem;
    use rustdownload_core::PersistedStatus;
    use std::path::PathBuf;

    let mut model = DownloadTableModel::default();
    assert!(model.sync_downloads(Vec::new()).is_empty());

    let (needs_refresh, completed) = model.apply_progress(&ProgressFrame {
        download_id: "fast-dl-1".to_string(),
        status: "downloading".to_string(),
        downloaded_bytes: 512,
        total_bytes: Some(1024),
        total_speed_bps: 1024,
        eta_seconds: Some(1),
        segments: Vec::new(),
        last_error: None,
        file_missing: false,
        adaptive_concurrency_cap: None,
    });
    assert!(needs_refresh);
    assert!(completed.is_none());

    let done_item = DownloadItem {
        id: "fast-dl-1".to_string(),
        url: "https://example.com/fast.zip".to_string(),
        filename: "fast.zip".to_string(),
        dest_path: PathBuf::from("/tmp/fast.zip"),
        category: None,
        referer: None,
        resumable: true,
        temp_path: None,
        created_at: 10,
        updated_at: 11,
        status: PersistedStatus::Completed,
        downloaded_bytes: 1024,
        total_bytes: Some(1024),
        speed_bps: 0,
        active_workers: 0,
        segments: Vec::new(),
        last_error: None,
        file_missing: false,
        options: rustdownload_client::DownloadOptions::default(),
        adaptive_concurrency_cap: None,
    };

    let completed_list = model.sync_downloads(vec![done_item.clone()]);
    assert_eq!(
        completed_list.len(),
        1,
        "fast download finishing before list_downloads resolves must still emit completion"
    );
    assert_eq!(completed_list[0].id, "fast-dl-1");

    // Subsequent syncs must not re-fire completion for the already-completed item.
    assert!(model.sync_downloads(vec![done_item]).is_empty());
}

#[tokio::test]
async fn ws_settings_changed_refetches_and_emits_settings_loaded() -> anyhow::Result<()> {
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

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ws_client = client.clone();
    let ws_endpoint = endpoint.clone();
    let loop_task = tokio::spawn(async move {
        DaemonClient::run_events_loop_from_endpoint(ws_endpoint, Some(ws_client), true, tx).await;
    });

    // Wait for initial SettingsLoaded snapshot.
    let initial = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = rx.recv().await {
            if let DaemonEvent::SettingsLoaded(settings) = ev {
                return Some(settings);
            }
        }
        None
    })
    .await?
    .ok_or_else(|| anyhow::anyhow!("expected initial SettingsLoaded event"))?;
    assert!(initial.general.show_progress_window);
    assert!(initial.general.show_completion_dialog);

    // Update settings via HTTP PUT and expect WS settings_changed to emit fresh SettingsLoaded.
    let mut next = initial;
    next.general.show_progress_window = false;
    next.general.show_completion_dialog = false;
    client.update_settings(&next).await?;

    let refreshed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(ev) = rx.recv().await {
            if let DaemonEvent::SettingsLoaded(settings) = ev {
                return Some(settings);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();
    let refreshed = refreshed
        .ok_or_else(|| anyhow::anyhow!("expected SettingsLoaded after PUT /api/v1/settings"))?;
    assert!(!refreshed.general.show_progress_window);
    assert!(!refreshed.general.show_completion_dialog);

    client.shutdown_daemon().await?;
    tokio::time::timeout(Duration::from_secs(5), loop_task).await??;
    tokio::time::timeout(Duration::from_secs(5), daemon.wait()).await??;
    Ok(())
}

#[tokio::test]
async fn events_loop_without_auto_spawn_emits_shutdown_when_daemon_stops() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let daemon = start_server(test_server_config(&dir, 0)).await?;
    let endpoint = DaemonEndpoint {
        port: daemon.addr.port(),
        config_dir: dir.path().to_path_buf(),
        daemon_bin: Some(dir.path().join("nonexistent-rustdownload-daemon")),
    };

    let client = DaemonClient::try_connect_existing(endpoint.clone())
        .await?
        .ok_or_else(|| anyhow::anyhow!("expected running daemon"))?;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let loop_endpoint = endpoint.clone();
    let loop_task = tokio::spawn(async move {
        DaemonClient::run_events_loop_from_endpoint(loop_endpoint, Some(client), false, tx).await;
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

    // Stop daemon abruptly (without WS shutdown frame); auto_spawn = false must emit
    // Shutdown and exit instead of attempting to respawn the daemon.
    daemon.shutdown().await?;

    let got_shutdown = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = rx.recv().await {
            if matches!(ev, DaemonEvent::Shutdown) {
                return true;
            }
        }
        false
    })
    .await?;
    assert!(
        got_shutdown,
        "expected Shutdown event when daemon stops and auto_spawn is false"
    );
    tokio::time::timeout(Duration::from_secs(5), loop_task).await??;
    assert!(
        DaemonClient::try_connect_existing(endpoint)
            .await?
            .is_none(),
        "daemon must not be respawned when auto_spawn is false"
    );
    Ok(())
}

#[test]
fn local_timestamp_and_ui_layout_roundtrip() -> anyhow::Result<()> {
    use std::path::PathBuf;

    use rustdownload_client::{
        clamp_metric_column_width, drag_divider_from_anchor, format_last_try,
        format_last_try_with_offset, format_timestamp_local, load_ui_layout, load_ui_layout_opt,
        save_ui_layout, DownloadItem, SortColumn, SortDirection, TableColumnLayout, UiLayoutPrefs,
        DEFAULT_METRIC_COLUMN_WIDTHS, FILE_NAME_MIN_WIDTH, METRIC_COLUMN_COUNT,
        METRIC_COLUMN_SANITY_MAX, MIN_METRIC_COLUMN_WIDTHS, UI_LAYOUT_FILENAME, UI_LAYOUT_VERSION,
    };
    use rustdownload_core::PersistedStatus;

    // 1. Offset and local timestamp formatting
    assert_eq!(format_last_try_with_offset(0, 8 * 3600), "");
    assert_eq!(format_last_try_with_offset(-5, 8 * 3600), "");
    assert_eq!(
        format_last_try_with_offset(1_797_335_880, 0),
        "Dec 15 11:58:00"
    );
    assert_eq!(
        format_last_try_with_offset(1_797_335_880, 8 * 3600),
        "Dec 15 19:58:00"
    );
    assert_eq!(
        format_last_try_with_offset(1_797_335_880, -5 * 3600),
        "Dec 15 06:58:00"
    );

    assert_eq!(format_timestamp_local(0), "-");
    assert_eq!(format_timestamp_local(-10), "-");
    let local_ts = format_timestamp_local(1_797_335_880);
    assert_eq!(
        local_ts.len(),
        19,
        "expected YYYY-MM-DD HH:MM:SS, got {local_ts}"
    );
    assert!(
        !local_ts.ends_with("UTC"),
        "local timestamp must not append UTC: {local_ts}"
    );
    let local_try = format_last_try(1_797_335_880);
    // Both format_timestamp_local and format_last_try use the same local timezone for the same instant.
    assert_eq!(
        &local_ts[11..19],
        &local_try[7..15],
        "local timestamp '{local_ts}' and last_try '{local_try}' time-of-day must agree"
    );

    // 2. UiLayoutPrefs v2 defaults, roundtrip, legacy v1 reset, malformed fallback, and clamping
    let dir = TempDir::new()?;
    let defaults = load_ui_layout(dir.path());
    assert_eq!(defaults.version, UI_LAYOUT_VERSION);
    assert_eq!(defaults.metric_widths, DEFAULT_METRIC_COLUMN_WIDTHS);
    assert_eq!(
        DEFAULT_METRIC_COLUMN_WIDTHS.iter().sum::<f32>(),
        580.0,
        "default metric column widths must sum to 580px"
    );
    assert_eq!(FILE_NAME_MIN_WIDTH, 80.0);
    assert_eq!(defaults.sort_column, SortColumn::LastTry);
    assert_eq!(defaults.sort_direction, SortDirection::Desc);

    let custom = UiLayoutPrefs {
        version: UI_LAYOUT_VERSION,
        metric_widths: [140.0, 150.0, 110.0, 120.0, 160.0],
        sort_column: SortColumn::FileName,
        sort_direction: SortDirection::Asc,
    };
    save_ui_layout(dir.path(), &custom)?;
    assert_eq!(load_ui_layout(dir.path()), custom);

    let layout_path = dir.path().join(UI_LAYOUT_FILENAME);
    let saved_raw = std::fs::read_to_string(&layout_path)?;
    assert!(
        saved_raw.contains("\"version\": 2"),
        "saved ui-layout.json must write schema version 2"
    );
    assert!(
        saved_raw.contains("\"metric_widths\""),
        "saved ui-layout.json must persist only the 5 metric_widths"
    );
    assert!(
        !saved_raw.contains("column_widths"),
        "saved ui-layout.json must never store File Name width or legacy column_widths"
    );

    // Legacy v1 JSON without version (v0.4.8 / v0.4.9) resets cleanly to v2 defaults.
    std::fs::write(
        &layout_path,
        r#"{"column_widths":[240.0, 150.0, 180.0, 110.0, 120.0, 220.0],"sort_column":"size","sort_direction":"asc"}"#,
    )?;
    assert_eq!(load_ui_layout_opt(dir.path()), None);
    assert_eq!(load_ui_layout(dir.path()), UiLayoutPrefs::default());

    // Legacy JSON with explicit version 1 also resets cleanly to v2 defaults.
    std::fs::write(
        &layout_path,
        r#"{"version":1,"metric_widths":[140.0, 150.0, 110.0, 120.0, 160.0],"sort_column":"size","sort_direction":"asc"}"#,
    )?;
    assert_eq!(load_ui_layout_opt(dir.path()), None);
    assert_eq!(load_ui_layout(dir.path()), UiLayoutPrefs::default());

    // Out-of-range values in v2 JSON are safely clamped to [MIN, SANITY_MAX].
    std::fs::write(
        &layout_path,
        r#"{"version":2,"metric_widths":[10.0, 9999.0, 0.0, 5000.0, 20.0],"sort_column":"size","sort_direction":"asc"}"#,
    )?;
    let clamped = load_ui_layout(dir.path());
    assert_eq!(clamped.version, UI_LAYOUT_VERSION);
    assert_eq!(clamped.metric_widths[0], MIN_METRIC_COLUMN_WIDTHS[0]);
    assert_eq!(clamped.metric_widths[1], METRIC_COLUMN_SANITY_MAX);
    assert_eq!(clamped.metric_widths[2], MIN_METRIC_COLUMN_WIDTHS[2]);
    assert_eq!(clamped.metric_widths[3], METRIC_COLUMN_SANITY_MAX);
    assert_eq!(clamped.metric_widths[4], MIN_METRIC_COLUMN_WIDTHS[4]);
    assert_eq!(clamped.sort_column, SortColumn::Size);
    assert_eq!(clamped.sort_direction, SortDirection::Asc);

    // Every metric column has finite, ordered bounds and clamps extremes cleanly.
    for idx in 0..METRIC_COLUMN_COUNT {
        assert!(MIN_METRIC_COLUMN_WIDTHS[idx] <= DEFAULT_METRIC_COLUMN_WIDTHS[idx]);
        assert!(DEFAULT_METRIC_COLUMN_WIDTHS[idx] <= METRIC_COLUMN_SANITY_MAX);
        assert_eq!(
            clamp_metric_column_width(idx, -10_000.0),
            MIN_METRIC_COLUMN_WIDTHS[idx]
        );
        assert_eq!(
            clamp_metric_column_width(idx, 10_000.0),
            METRIC_COLUMN_SANITY_MAX
        );
        assert_eq!(
            clamp_metric_column_width(idx, f32::NAN),
            DEFAULT_METRIC_COLUMN_WIDTHS[idx]
        );
    }

    // Cascading drag transfers width smoothly across all columns without artificial caps.
    let viewport = 980.0_f32;
    let defaults_m = DEFAULT_METRIC_COLUMN_WIDTHS;

    // 1) Dragging File Name | Size left by -300px freely widens Size by +300px (not capped at 160px).
    let d0_left =
        drag_divider_from_anchor(defaults_m, 0, -300.0, viewport).expect("divider 0 left -300px");
    assert_eq!(d0_left[0], defaults_m[0] + 300.0);
    let d0_layout = TableColumnLayout::compute(viewport, d0_left);
    assert!((d0_layout.total_width() - viewport).abs() < 0.01);
    assert!((d0_layout.columns[0].width - 100.0).abs() < 0.01);

    // 2) Dragging Size | Status right by +200px cascades through Status, Bandwidth, Remaining Time, and Last Try.
    let d1_right =
        drag_divider_from_anchor(defaults_m, 1, 200.0, viewport).expect("divider 1 right +200px");
    assert_eq!(d1_right, [296.0, 56.0, 48.0, 56.0, 124.0]);
    let d1_layout = TableColumnLayout::compute(viewport, d1_right);
    assert!((d1_layout.total_width() - viewport).abs() < 0.01);
    assert!((d1_layout.columns[0].width - 400.0).abs() < 0.01);

    // 3) Dragging Remaining Time | Last Try left by -250px cascades leftward into all left columns including File Name.
    let d4_left =
        drag_divider_from_anchor(defaults_m, 4, -250.0, viewport).expect("divider 4 left -250px");
    assert_eq!(d4_left, [48.0, 56.0, 48.0, 56.0, 398.0]);
    let d4_layout = TableColumnLayout::compute(viewport, d4_left);
    assert!((d4_layout.total_width() - viewport).abs() < 0.01);
    assert!((d4_layout.columns[0].width - 374.0).abs() < 0.01);

    // 4) Extreme drags (+10_000 / -10_000) stop cleanly at viewport/min bounds with zero overflow.
    for div_idx in 0..METRIC_COLUMN_COUNT {
        for delta in [10_000.0_f32, -10_000.0] {
            let next = drag_divider_from_anchor(defaults_m, div_idx, delta, viewport)
                .expect("extreme drag");
            let layout = TableColumnLayout::compute(viewport, next);
            assert!((layout.total_width() - viewport).abs() < 0.01);
            assert!(layout.columns[0].width >= FILE_NAME_MIN_WIDTH - 0.01);
            for idx in 0..METRIC_COLUMN_COUNT {
                assert!(layout.columns[idx + 1].width >= MIN_METRIC_COLUMN_WIDTHS[idx] - 0.01);
            }
        }
    }

    // Malformed JSON falls back cleanly to safe defaults.
    std::fs::write(&layout_path, "{not valid json")?;
    assert_eq!(load_ui_layout(dir.path()), UiLayoutPrefs::default());

    // 3. DownloadTableModel sorting across columns + deterministic ID tie-breaker
    let make_item = |id: &str,
                     filename: &str,
                     status: PersistedStatus,
                     total: Option<u64>,
                     speed: u64,
                     updated: i64| DownloadItem {
        id: id.to_string(),
        url: format!("https://example.com/{filename}"),
        filename: filename.to_string(),
        dest_path: PathBuf::from(format!("/tmp/{filename}")),
        category: None,
        referer: None,
        resumable: true,
        temp_path: None,
        created_at: 100,
        updated_at: updated,
        status,
        downloaded_bytes: total.unwrap_or(0) / 2,
        total_bytes: total,
        speed_bps: speed,
        active_workers: usize::from(status == PersistedStatus::Downloading),
        segments: vec![],
        last_error: None,
        file_missing: false,
        options: rustdownload_client::DownloadOptions::default(),
        adaptive_concurrency_cap: None,
    };

    let mut model = DownloadTableModel::default();
    model.sync_downloads(vec![
        make_item(
            "id-b",
            "Beta.iso",
            PersistedStatus::Completed,
            Some(200),
            0,
            200,
        ),
        make_item(
            "id-a",
            "alpha.iso",
            PersistedStatus::Downloading,
            Some(500),
            5000,
            100,
        ),
        make_item(
            "id-c",
            "gamma.iso",
            PersistedStatus::Paused,
            Some(200),
            0,
            300,
        ),
    ]);
    // Default sort is (LastTry, Desc)
    fn ids(m: &DownloadTableModel) -> Vec<&str> {
        m.iter().map(|v| v.item.id.as_str()).collect()
    }
    assert_eq!(ids(&model), vec!["id-c", "id-b", "id-a"]);

    model.set_sort(SortColumn::FileName, SortDirection::Asc);
    assert_eq!(ids(&model), vec!["id-a", "id-b", "id-c"]);
    model.toggle_sort(SortColumn::FileName);
    assert_eq!(model.sort_direction(), SortDirection::Desc);
    assert_eq!(ids(&model), vec!["id-c", "id-b", "id-a"]);

    // Size Asc: id-b and id-c both have 200 -> deterministic id tie-breaker puts id-b before id-c
    model.set_sort(SortColumn::Size, SortDirection::Asc);
    assert_eq!(ids(&model), vec!["id-b", "id-c", "id-a"]);
    model.set_sort(SortColumn::Size, SortDirection::Desc);
    assert_eq!(ids(&model), vec!["id-a", "id-b", "id-c"]);

    model.set_sort(SortColumn::Bandwidth, SortDirection::Desc);
    assert_eq!(ids(&model)[0], "id-a");

    // Status sort groups Downloading < Paused < Completed in Asc and reverses in Desc.
    model.set_sort(SortColumn::Status, SortDirection::Asc);
    assert_eq!(ids(&model), vec!["id-a", "id-c", "id-b"]);
    model.set_sort(SortColumn::Status, SortDirection::Desc);
    assert_eq!(ids(&model), vec!["id-b", "id-c", "id-a"]);

    // RemainingTime keeps items without an active ETA at the bottom in both Asc and Desc.
    model.apply_progress(&ProgressFrame {
        download_id: "id-a".to_string(),
        status: "downloading".to_string(),
        downloaded_bytes: 250,
        total_bytes: Some(500),
        total_speed_bps: 5000,
        eta_seconds: Some(30),
        segments: vec![],
        last_error: None,
        file_missing: false,
        adaptive_concurrency_cap: None,
    });
    model.set_sort(SortColumn::RemainingTime, SortDirection::Asc);
    assert_eq!(ids(&model)[0], "id-a");
    model.set_sort(SortColumn::RemainingTime, SortDirection::Desc);
    assert_eq!(ids(&model)[0], "id-a");

    // Fast download already Completed on HTTP 201 upsert must emit newly_completed once.
    let fast_done = make_item(
        "fast-1",
        "fast.bin",
        PersistedStatus::Completed,
        Some(1024),
        0,
        400,
    );
    assert_eq!(
        model.upsert_item(fast_done.clone()).map(|i| i.id),
        Some("fast-1".to_string())
    );
    assert_eq!(model.upsert_item(fast_done), None);

    // Unseen pending_refresh_ids survive an unrelated sync_downloads.
    let (needs_refresh, _) = model.apply_progress(&ProgressFrame {
        download_id: "unseen-1".to_string(),
        status: "completed".to_string(),
        downloaded_bytes: 512,
        total_bytes: Some(512),
        total_speed_bps: 0,
        eta_seconds: Some(0),
        segments: vec![],
        last_error: None,
        file_missing: false,
        adaptive_concurrency_cap: None,
    });
    assert!(needs_refresh);
    let _ = model.sync_downloads(vec![]);
    let completed = model.sync_downloads(vec![make_item(
        "unseen-1",
        "unseen.bin",
        PersistedStatus::Completed,
        Some(512),
        0,
        500,
    )]);
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].id, "unseen-1");

    // Blank RUSTDOWNLOAD_PORT / RUSTDOWNLOAD_CONFIG_DIR env vars are ignored.
    let ep = rustdownload_client::EndpointArgs::from_raw_env(Some(""), Some("   "))?;
    assert!(!ep.custom_target);
    assert_eq!(ep.port, rustdownload_client::DEFAULT_DAEMON_PORT);
    assert!(ep.config_dir.is_none());

    Ok(())
}

#[tokio::test]
async fn try_connect_existing_rejects_non_rustdownload_http_200_and_connect_or_spawn_fails_fast(
) -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // 1) A foreign HTTP server answering 200 OK to /health without rustdownload JSON must NOT pass health check.
    let foreign_listener = TcpListener::bind("127.0.0.1:0").await?;
    let foreign_port = foreign_listener.local_addr()?.port();
    let foreign_task = tokio::spawn(async move {
        if let Ok((mut stream, _)) = foreign_listener.accept().await {
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                )
                .await;
        }
    });

    let dir = TempDir::new()?;
    std::fs::write(dir.path().join("auth.token"), "dummy-token\n")?;
    let foreign_ep = DaemonEndpoint {
        port: foreign_port,
        config_dir: dir.path().to_path_buf(),
        daemon_bin: None,
    };
    let connected = DaemonClient::try_connect_existing(foreign_ep).await?;
    assert!(
        connected.is_none(),
        "non-rustdownload HTTP 200 on /health must not be treated as a running rustdownload-daemon"
    );
    let _ = foreign_task.await;

    // 2) connect_or_spawn must fail fast (< 2s) when the spawned daemon exits immediately.
    let unused_listener = TcpListener::bind("127.0.0.1:0").await?;
    let unused_port = unused_listener.local_addr()?.port();
    drop(unused_listener);

    #[cfg(unix)]
    let failing_bin = Path::new("/bin/false").to_path_buf();
    #[cfg(not(unix))]
    let failing_bin = Path::new("cmd.exe").to_path_buf();

    if failing_bin.exists() {
        let ep = DaemonEndpoint {
            port: unused_port,
            config_dir: dir.path().to_path_buf(),
            daemon_bin: Some(failing_bin),
        };
        let started = Instant::now();
        let err = DaemonClient::connect_or_spawn(ep)
            .await
            .expect_err("expected connect_or_spawn to fail when daemon exits immediately");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "connect_or_spawn stalled for {elapsed:?} instead of failing fast: {err}"
        );
    }

    Ok(())
}

#[test]
fn segment_bar_slices_maps_byte_ranges_sorts_stolen_segments_and_never_fabricates_splits() {
    use rustdownload_client::segment_bar_slices;
    use rustdownload_core::SegmentSnapshot;

    // Unknown or zero total size never fabricates multi-segment splits.
    assert!(segment_bar_slices(&[], None).is_empty());
    assert!(segment_bar_slices(&[], Some(0)).is_empty());
    let unknown_stream = vec![SegmentSnapshot {
        segment_id: 0,
        start_byte: 0,
        written_byte: 4096,
        end_byte: 0,
        completed: false,
    }];
    assert!(segment_bar_slices(&unknown_stream, None).is_empty());
    assert!(segment_bar_slices(&unknown_stream, Some(0)).is_empty());

    // Out-of-order work-stolen segments are mapped accurately and sorted by start_frac.
    let segs = vec![
        SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 250,
            end_byte: 500,
            completed: false,
        },
        SegmentSnapshot {
            segment_id: 2,
            start_byte: 750,
            written_byte: 1000,
            end_byte: 1000,
            completed: true,
        },
        SegmentSnapshot {
            segment_id: 1,
            start_byte: 500,
            written_byte: 625,
            end_byte: 750,
            completed: false,
        },
    ];
    let slices = segment_bar_slices(&segs, Some(1000));
    assert_eq!(slices.len(), 3);
    assert!((slices[0].start_frac - 0.0).abs() < 1e-9);
    assert!((slices[0].span_frac - 0.5).abs() < 1e-9);
    assert!((slices[0].fill_frac - 0.25).abs() < 1e-9);
    assert!(!slices[0].completed);

    assert!((slices[1].start_frac - 0.5).abs() < 1e-9);
    assert!((slices[1].span_frac - 0.25).abs() < 1e-9);
    assert!((slices[1].fill_frac - 0.125).abs() < 1e-9);
    assert!(!slices[1].completed);

    assert!((slices[2].start_frac - 0.75).abs() < 1e-9);
    assert!((slices[2].span_frac - 0.25).abs() < 1e-9);
    assert!((slices[2].fill_frac - 0.25).abs() < 1e-9);
    assert!(slices[2].completed);
}
