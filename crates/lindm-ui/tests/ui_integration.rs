use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use lindm_client::format_table_status;
use lindm_core::{PersistedStatus, ProxyAuth, ProxyMode, SegmentSnapshot, Settings, SpawnMode};
use lindm_daemon::{start_server, ServerConfig};
use lindm_ui::{
    segment_fraction, DaemonClient, DaemonEndpoint, DaemonEvent, DownloadItem, DownloadTableModel,
    PairingQueue, PairingRequest, ProgressFrame,
};
use tempfile::TempDir;

fn test_server_config(dir: &TempDir, port: u16) -> ServerConfig {
    ServerConfig {
        port,
        config_dir: dir.path().to_path_buf(),
        autostart_path: Some(dir.path().join("lindm-daemon.desktop")),
        exec_path: Some("/usr/bin/lindm-daemon".to_string()),
        ..ServerConfig::default()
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
        last_error: None,
        file_missing: false,
        options: lindm_core::DownloadOptions::default(),
        adaptive_concurrency_cap: None,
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
        last_error: None,
        file_missing: false,
        options: lindm_core::DownloadOptions::default(),
        adaptive_concurrency_cap: None,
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
        last_error: None,
        file_missing: false,
        adaptive_concurrency_cap: None,
    });
    assert!(!needs_refresh);
    assert!(completed.is_none());
    let view = model.get("dl-2").cloned();
    assert!(view.is_some());
    if let Some(v) = view {
        assert_eq!(v.active_connections(), 1);
        assert_eq!(format_table_status(&v), "Downloading (75.0%)");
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
        last_error: None,
        file_missing: false,
        adaptive_concurrency_cap: None,
    });
    assert_eq!(
        model.get("dl-2").map(format_table_status).as_deref(),
        Some("Verifying...")
    );

    let (_, completed) = model.apply_progress(&ProgressFrame {
        download_id: "dl-2".to_string(),
        status: "completed".to_string(),
        downloaded_bytes: 2000,
        total_bytes: Some(2000),
        total_speed_bps: 0,
        eta_seconds: Some(0),
        segments: vec![],
        last_error: None,
        file_missing: false,
        adaptive_concurrency_cap: None,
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
        last_error: None,
        file_missing: false,
        options: lindm_core::DownloadOptions::default(),
        adaptive_concurrency_cap: None,
    });
    if let Some(q) = model.get("q-1") {
        assert_eq!(format_table_status(q), "Queued");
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
        last_error: None,
        file_missing: false,
        adaptive_concurrency_cap: None,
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
        last_error: Some("checksum mismatch".to_string()),
        file_missing: false,
        adaptive_concurrency_cap: None,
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
        last_error: None,
        file_missing: false,
        adaptive_concurrency_cap: None,
    });
    assert!(model.get("done-1").is_none());
    assert_eq!(model.len(), 2);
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
    let client1 = DaemonClient::connect_or_spawn(endpoint.clone()).await?;
    assert_eq!(client1.token(), token1);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let loop_task = tokio::spawn(async move {
        DaemonClient::run_events_loop_from_endpoint(endpoint, Some(client1), true, tx).await;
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
fn completion_notification_args_separates_untrusted_payload_with_double_dash() {
    let args = lindm_ui::tray::completion_notification_args(
        "-t 0 --icon=evil.bin",
        std::path::Path::new("/tmp/-t 0 --icon=evil.bin"),
    );
    assert_eq!(args[2], "--");
    assert_eq!(args[3], "Download Complete");
}

fn run_on_gtk_thread<F>(f: F) -> anyhow::Result<()>
where
    F: FnOnce() -> anyhow::Result<()> + Send + 'static,
{
    use std::sync::{mpsc, OnceLock};

    type Job = Box<dyn FnOnce(Result<bool, String>) + Send + 'static>;
    static GTK_TX: OnceLock<Result<mpsc::Sender<Job>, String>> = OnceLock::new();

    let tx = GTK_TX
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            std::thread::Builder::new()
                .name("gtk-test-main".to_string())
                .spawn(move || {
                    // Initialize GTK exactly once on this thread; calling gtk_init_check()
                    // repeatedly after a headless failure can crash inside libgtk.
                    let has_display = std::env::var_os("DISPLAY").is_some()
                        || std::env::var_os("WAYLAND_DISPLAY").is_some();
                    let gtk_ready: Result<bool, String> = match gtk4::init() {
                        Ok(()) => Ok(true),
                        Err(err) if has_display => Err(format!(
                            "gtk4::init() failed despite display being available: {err}"
                        )),
                        Err(_) => Ok(false),
                    };
                    while let Ok(job) = rx.recv() {
                        job(gtk_ready.clone());
                    }
                })
                .map(|_| tx)
                .map_err(|err| err.to_string())
        })
        .as_ref()
        .map_err(|err| anyhow::anyhow!("failed to spawn gtk test thread: {err}"))?;

    let (done_tx, done_rx) = mpsc::channel();
    tx.send(Box::new(move |gtk_ready| {
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match gtk_ready {
            Ok(true) => f(),
            Ok(false) => Ok(()),
            Err(msg) => Err(anyhow::anyhow!(msg)),
        }));
        let res = match caught {
            Ok(inner) => inner,
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("unknown panic");
                Err(anyhow::anyhow!("GTK test panicked: {msg}"))
            }
        };
        let _ = done_tx.send(res);
    }))
    .map_err(|_| anyhow::anyhow!("gtk test thread terminated unexpectedly"))?;
    done_rx
        .recv()
        .map_err(|_| anyhow::anyhow!("gtk test thread dropped response"))?
}

#[test]
fn progress_window_group_isolation_and_open_close_lifecycle() -> anyhow::Result<()> {
    use gtk4::prelude::WindowGroupExt;
    let _helper: fn(&gtk4::Window) -> gtk4::WindowGroup = lindm_ui::window::isolate_window_in_group;
    let dir = TempDir::new()?;
    let endpoint = DaemonEndpoint {
        port: 1,
        config_dir: dir.path().to_path_buf(),
        daemon_bin: None,
    };
    run_on_gtk_thread(move || {
        let modal = gtk4::Window::builder().modal(true).build();
        let progress = gtk4::Window::builder().build();
        let group = lindm_ui::window::isolate_window_in_group(&progress);
        assert!(group.list_windows().contains(&progress));
        assert!(!group.list_windows().contains(&modal));

        lindm_ui::window::exercise_progress_window_open_and_close(endpoint)?;
        Ok(())
    })
}

#[test]
fn gtk_css_loads_without_parse_warnings_or_libadwaita_tokens() -> anyhow::Result<()> {
    use std::cell::RefCell;
    use std::rc::Rc;

    run_on_gtk_thread(|| {
        let css = lindm_ui::window::app_css();
        assert!(
            !css.contains("@accent_bg_color"),
            "COMPACT_CSS must not reference libadwaita-only @accent_bg_color"
        );
        for required_class in [
            ".lindm-rail",
            ".lindm-nav-indicator",
            ".lindm-transfer-list",
            ".lindm-status-complete",
            ".lindm-status-downloading",
            ".lindm-status-warning",
            ".lindm-status-error",
            ".lindm-plain-list",
            ".lindm-pref-group",
            ".lindm-segmented",
            ".lindm-switch",
            ".lindm-about-hero",
            ".lindm-version-pill",
            ".lindm-link-row",
            ".lindm-inline-progress",
            ".lindm-header-throughput",
            ".lindm-conn-bar",
            ".lindm-toast-bar",
            ".lindm-status-dot",
            ".lindm-dot-connecting",
            ".lindm-dot-error",
            ".lindm-empty-title",
            ".lindm-kbd",
            ".lindm-tab-btn",
            ".lindm-reduced-motion",
            ".lindm-danger-subtle",
            ".lindm-progress-header",
            "headerbar.lindm-progress-titlebar",
            ".lindm-progress-title",
            ".lindm-status-pill",
            ".lindm-progress-divider",
            ".lindm-progress-opt-row",
            ".lindm-progress-main",
            ".lindm-adaptive-notice",
            ".lindm-conn-table",
            ".lindm-conn-header",
            ".lindm-conn-row",
            ".lindm-conn-progress",
            ".lindm-progress-footer",
            ".lindm-dialog-callout",
            ".lindm-dialog-notice",
            "#0B0E13",
            "#0F131A",
            "#141923",
            "#EDF1F7",
            "#111621",
            "#F1892D",
            "#B54D04",
        ] {
            assert!(
                css.contains(required_class),
                "COMPACT_CSS missing required class or palette token {required_class}"
            );
        }
        for forbidden_token in [
            "#1D4ED8",
            "#2558A8",
            "#3670BE",
            "#6EB4FF",
            ".lindm-status-bar",
            ".lindm-dot-ready",
            ".lindm-details-toggle",
            ".lindm-details-body",
            ".lindm-link {",
            ".lindm-dialog-footer",
            ".lindm-url-row",
            ".lindm-progress-card",
            ".lindm-segments-card",
        ] {
            assert!(
                !css.contains(forbidden_token),
                "COMPACT_CSS must drop legacy token/class {forbidden_token}"
            );
        }
        assert!(
            !css.contains('\u{2014}'),
            "COMPACT_CSS must not contain em dashes"
        );

        let warnings: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let warnings_cb = warnings.clone();
        let provider = gtk4::CssProvider::new();
        provider.connect_parsing_error(move |_, section, err| {
            warnings_cb
                .borrow_mut()
                .push(format!("{}: {err}", section.to_str()));
        });
        provider.load_from_data(css);

        let captured = warnings.borrow();
        assert!(
            captured.is_empty(),
            "GTK CSS provider emitted parse errors/warnings:\n{}",
            captured.join("\n")
        );
        Ok(())
    })
}

#[test]
fn transfer_list_split_rail_filters_sort_and_inline_settings() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let endpoint = DaemonEndpoint {
        port: 1,
        config_dir: dir.path().to_path_buf(),
        daemon_bin: None,
    };
    run_on_gtk_thread(move || {
        lindm_ui::window::exercise_transfer_list_and_redesign_lifecycle(endpoint)
    })
}

#[test]
fn column_width_bounds_match_shared_clamping_parity() -> anyhow::Result<()> {
    use lindm_client::{
        clamp_metric_column_width, drag_divider_from_anchor, load_ui_layout, load_ui_layout_opt,
        save_ui_layout, TableColumnLayout, UiLayoutPrefs, DEFAULT_METRIC_COLUMN_WIDTHS,
        FILE_NAME_MIN_WIDTH, METRIC_COLUMN_COUNT, METRIC_COLUMN_SANITY_MAX,
        MIN_METRIC_COLUMN_WIDTHS, UI_LAYOUT_FILENAME, UI_LAYOUT_VERSION,
    };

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
    }

    // Cascading drag parity across all 4 boundary scenarios at 980px.
    let viewport = 980.0_f32;
    let d0_left = drag_divider_from_anchor(DEFAULT_METRIC_COLUMN_WIDTHS, 0, -300.0, viewport)
        .expect("divider 0 left -300px");
    assert_eq!(d0_left[0], DEFAULT_METRIC_COLUMN_WIDTHS[0] + 300.0);
    assert!((TableColumnLayout::compute(viewport, d0_left).total_width() - viewport).abs() < 0.01);

    let d1_right = drag_divider_from_anchor(DEFAULT_METRIC_COLUMN_WIDTHS, 1, 200.0, viewport)
        .expect("divider 1 right +200px");
    assert_eq!(d1_right, [296.0, 56.0, 48.0, 56.0, 124.0]);
    assert!((TableColumnLayout::compute(viewport, d1_right).total_width() - viewport).abs() < 0.01);

    let d4_left = drag_divider_from_anchor(DEFAULT_METRIC_COLUMN_WIDTHS, 4, -250.0, viewport)
        .expect("divider 4 left -250px");
    assert_eq!(d4_left, [48.0, 56.0, 48.0, 56.0, 398.0]);
    let d4_layout = TableColumnLayout::compute(viewport, d4_left);
    assert!((d4_layout.total_width() - viewport).abs() < 0.01);
    assert!((d4_layout.columns[0].width - 374.0).abs() < 0.01);

    for div_idx in 0..METRIC_COLUMN_COUNT {
        for delta in [10_000.0_f32, -10_000.0] {
            let next =
                drag_divider_from_anchor(DEFAULT_METRIC_COLUMN_WIDTHS, div_idx, delta, viewport)
                    .expect("extreme drag");
            let layout = TableColumnLayout::compute(viewport, next);
            assert!((layout.total_width() - viewport).abs() < 0.01);
            assert!(layout.columns[0].width >= FILE_NAME_MIN_WIDTH - 0.01);
            for m_idx in 0..METRIC_COLUMN_COUNT {
                assert!(layout.columns[m_idx + 1].width >= MIN_METRIC_COLUMN_WIDTHS[m_idx] - 0.01);
            }
        }
    }

    // 1) All 6 columns fit inside the default unmaximized window without clipping.
    let metric_defaults_sum: f32 = DEFAULT_METRIC_COLUMN_WIDTHS.iter().sum();
    let default_window_w = lindm_ui::window::MAIN_WINDOW_DEFAULT_WIDTH as f32;
    assert_eq!(metric_defaults_sum, 580.0);
    assert!(
        metric_defaults_sum + FILE_NAME_MIN_WIDTH <= default_window_w,
        "metric defaults ({metric_defaults_sum}) + File Name min ({FILE_NAME_MIN_WIDTH}) exceed default window width ({default_window_w})"
    );

    // 2) Last Try default width fits timestamp + sort arrow without truncation.
    const {
        assert!(DEFAULT_METRIC_COLUMN_WIDTHS[4] >= 140.0);
    }

    // 3) Legacy v1 ui-layout.json resets cleanly to v2 defaults; saving v2 only persists 5 metrics.
    let dir = TempDir::new()?;
    let layout_path = dir.path().join(UI_LAYOUT_FILENAME);
    std::fs::write(
        &layout_path,
        r#"{"column_widths":[280.0,92.0,112.0,104.0,124.0,220.0],"sort_column":"last_try","sort_direction":"desc"}"#,
    )?;
    assert_eq!(load_ui_layout_opt(dir.path()), None);
    assert_eq!(load_ui_layout(dir.path()), UiLayoutPrefs::default());

    let prefs = UiLayoutPrefs::default();
    save_ui_layout(dir.path(), &prefs)?;
    let raw = std::fs::read_to_string(&layout_path)?;
    assert!(raw.contains(&format!("\"version\": {UI_LAYOUT_VERSION}")));
    assert!(raw.contains("\"metric_widths\""));
    assert!(!raw.contains("column_widths"));
    Ok(())
}

#[test]
fn linux_icon_chain_and_desktop_metadata_parity() -> anyhow::Result<()> {
    use gtk4::gdk;
    use gtk4::glib;
    use gtk4::prelude::*;
    use std::io::Cursor;
    use std::path::Path;

    assert_eq!(lindm_ui::window::APP_ID, "io.github.lindm.ui");

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let desktop_raw = std::fs::read_to_string(repo_root.join("packaging/desktop/lindm.desktop"))?;
    assert!(
        desktop_raw.lines().any(|line| line == "Icon=lindm"),
        "lindm.desktop must declare Icon=lindm"
    );
    assert!(
        desktop_raw
            .lines()
            .any(|line| line == "StartupWMClass=io.github.lindm.ui"),
        "lindm.desktop must declare StartupWMClass=io.github.lindm.ui"
    );

    for size in [16u32, 24, 32, 48, 64, 128, 256] {
        let png_path = repo_root.join(format!(
            "packaging/icons/hicolor/{size}x{size}/apps/lindm.png"
        ));
        let bytes = std::fs::read(&png_path)?;
        let decoder = png::Decoder::new(Cursor::new(bytes.as_slice()));
        let mut reader = decoder.read_info()?;
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf)?;
        assert_eq!(info.width, size, "{}", png_path.display());
        assert_eq!(info.height, size, "{}", png_path.display());
        assert_eq!(
            info.color_type,
            png::ColorType::Rgba,
            "{}",
            png_path.display()
        );
        assert_eq!(
            info.buffer_size(),
            (size as usize) * (size as usize) * 4,
            "{}",
            png_path.display()
        );
    }

    let ico_bytes = std::fs::read(repo_root.join("packaging/windows/lindm.ico"))?;
    anyhow::ensure!(ico_bytes.len() >= 6, "lindm.ico truncated");
    let reserved = u16::from_le_bytes([ico_bytes[0], ico_bytes[1]]);
    let ico_type = u16::from_le_bytes([ico_bytes[2], ico_bytes[3]]);
    let count = usize::from(u16::from_le_bytes([ico_bytes[4], ico_bytes[5]]));
    assert_eq!(reserved, 0);
    assert_eq!(ico_type, 1);
    assert_eq!(count, 6);

    let mut ico_sizes = Vec::with_capacity(count);
    for idx in 0..count {
        let off = 6 + idx * 16;
        let entry = ico_bytes
            .get(off..off + 16)
            .ok_or_else(|| anyhow::anyhow!("lindm.ico directory entry {idx} out of bounds"))?;
        let w = if entry[0] == 0 {
            256u32
        } else {
            u32::from(entry[0])
        };
        let h = if entry[1] == 0 {
            256u32
        } else {
            u32::from(entry[1])
        };
        assert_eq!(w, h);
        let payload_len = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let payload_off = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let payload_end = payload_off
            .checked_add(payload_len)
            .ok_or_else(|| anyhow::anyhow!("lindm.ico entry {idx} offset overflow"))?;
        let payload = ico_bytes
            .get(payload_off..payload_end)
            .ok_or_else(|| anyhow::anyhow!("lindm.ico entry {idx} payload out of bounds"))?;
        if w == 256 {
            let decoder = png::Decoder::new(Cursor::new(payload));
            let mut reader = decoder.read_info()?;
            let mut buf = vec![0u8; reader.output_buffer_size()];
            let info = reader.next_frame(&mut buf)?;
            assert_eq!((info.width, info.height), (256, 256));
        } else {
            anyhow::ensure!(payload.len() >= 40, "lindm.ico DIB header too short");
            let header_size = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
            let dib_w = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
            let dib_h = u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
            let bpp = u16::from_le_bytes([payload[14], payload[15]]);
            assert_eq!(header_size, 40);
            assert_eq!(dib_w, w);
            assert_eq!(dib_h, h * 2);
            assert_eq!(bpp, 32);
        }
        ico_sizes.push(w);
    }
    ico_sizes.sort_unstable();
    assert_eq!(ico_sizes, vec![16, 24, 32, 48, 64, 256]);

    run_on_gtk_thread(|| {
        lindm_ui::window::configure_app_icon();
        assert_eq!(gtk4::Window::default_icon_name().as_deref(), Some("lindm"));

        let display = gdk::Display::default()
            .ok_or_else(|| anyhow::anyhow!("gdk::Display::default() returned None"))?;
        let theme = gtk4::IconTheme::for_display(&display);
        assert!(
            theme.has_icon("lindm"),
            "IconTheme must resolve 'lindm' via system theme or dev fallback"
        );

        let probe_title = format!("lindm-icon-probe-{}", std::process::id());
        let probe_win = gtk4::Window::builder()
            .title(&probe_title)
            .default_width(200)
            .default_height(120)
            .build();
        probe_win.present();

        let ctx = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_millis(120);
        while Instant::now() < deadline {
            while ctx.iteration(false) {}
            std::thread::sleep(Duration::from_millis(10));
        }

        if display.backend().is_x11() {
            match Command::new("xprop")
                .args(["-name", &probe_title, "_NET_WM_ICON"])
                .output()
            {
                Ok(out) => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    assert!(
                        out.status.success(),
                        "xprop failed for '{probe_title}': stdout={stdout} stderr={stderr}"
                    );
                    assert!(
                        stdout.contains("_NET_WM_ICON(CARDINAL) ="),
                        "expected populated _NET_WM_ICON on X11, got: {stdout}"
                    );
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }

        probe_win.close();
        while ctx.iteration(false) {}
        Ok(())
    })
}

#[test]
fn dark_theme_contrast_and_settings_cancel_revert() -> anyhow::Result<()> {
    use gtk4::glib;
    use gtk4::prelude::*;
    use lindm_client::{load_ui_theme, save_ui_theme, SettingsTab, UiTheme};
    use std::sync::Arc;

    // 1) Verify COMPACT_CSS includes the WCAG dark contrast rules for the Obsidian Slate & Signal Tangerine palette.
    let css = lindm_ui::window::app_css();
    assert!(
        css.contains("window.lindm-dark:not(.lindm-hc) button.destructive-action.flat"),
        "COMPACT_CSS must style dark flat destructive buttons for WCAG AA contrast"
    );
    assert!(
        css.contains("#F87171"),
        "COMPACT_CSS must use readable #F87171 for dark flat destructive buttons"
    );
    assert!(
        css.contains("window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn"),
        "COMPACT_CSS must pair Signal Tangerine button fill with #0B0E13 obsidian ink text"
    );

    let dir = TempDir::new()?;
    let config_dir = dir.path().to_path_buf();
    save_ui_theme(&config_dir, UiTheme::Light)?;
    let endpoint = DaemonEndpoint {
        port: 1,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };

    run_on_gtk_thread(move || {
        fn collect_descendants(root: &gtk4::Widget, out: &mut Vec<gtk4::Widget>) {
            out.push(root.clone());
            let mut child = root.first_child();
            while let Some(w) = child {
                collect_descendants(&w, out);
                child = w.next_sibling();
            }
        }

        let gtk_settings = gtk4::Settings::default()
            .ok_or_else(|| anyhow::anyhow!("gtk4::Settings::default() returned None"))?;

        // 2) Verify standalone -dark/-Dark desktop theme falls back cleanly on Light and resets on System.
        gtk_settings.set_gtk_theme_name(Some("Kali-Dark"));
        lindm_ui::window::apply_gtk_theme(UiTheme::Light);
        assert!(
            !lindm_ui::window::is_gtk_dark_requested(&gtk_settings),
            "Light theme must not request dark color scheme"
        );
        let light_name = gtk_settings
            .gtk_theme_name()
            .map(|s| s.to_string())
            .unwrap_or_default();
        assert!(
            !light_name.to_ascii_lowercase().ends_with("-dark"),
            "Light theme must fall back away from standalone -dark theme, got '{light_name}'"
        );

        // Start from persisted Light theme.
        lindm_ui::window::apply_gtk_theme(UiTheme::Light);
        assert!(!lindm_ui::window::is_gtk_dark_requested(&gtk_settings));

        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let client = DaemonClient::with_token(endpoint.clone(), "test-token".to_string())?;
        let parent = gtk4::Window::builder().build();
        let settings_view = lindm_ui::settings_dialog::build_inline_settings_view(
            &parent,
            client,
            rt,
            Settings::default(),
            SettingsTab::General,
            |_| {},
            || {},
            |_, _| {},
        );
        parent.set_child(Some(&settings_view.root));
        parent.present();

        let ctx = glib::MainContext::default();
        while ctx.iteration(false) {}

        let mut widgets = Vec::new();
        collect_descendants(
            settings_view.root.upcast_ref::<gtk4::Widget>(),
            &mut widgets,
        );
        assert!(
            !widgets.iter().any(|w| w.is::<gtk4::Notebook>()),
            "inline Settings must not use a GtkNotebook outer frame"
        );

        let save_btn = settings_view.save_button().clone();
        let footer_rev = settings_view.footer_revealer().clone();
        assert!(
            !save_btn.is_sensitive(),
            "Save button must start insensitive when clean"
        );
        assert!(
            !footer_rev.reveals_child(),
            "Conditional unsaved-changes footer must stay hidden when clean"
        );

        // Verify modern GtkSwitch toggles and zero raw LinkButtons on About tab.
        assert!(
            widgets.iter().any(|w| w.is::<gtk4::Switch>()),
            "Settings General tab must use native GtkSwitch toggles"
        );
        assert!(
            !widgets.iter().any(|w| w.is::<gtk4::LinkButton>()),
            "About page must use clickable link rows instead of raw underlined LinkButtons"
        );
        assert!(
            widgets.iter().any(|w| w.has_css_class("lindm-link-row")),
            "About page must expose full-width .lindm-link-row buttons"
        );
        assert!(
            widgets
                .iter()
                .any(|w| w.has_css_class("lindm-version-pill")),
            "About page must expose a version badge pill"
        );

        // About tab while clean keeps footer hidden.
        settings_view.set_tab(SettingsTab::About);
        while ctx.iteration(false) {}
        assert!(
            !footer_rev.reveals_child(),
            "About tab must keep unsaved-changes footer hidden when clean"
        );
        settings_view.set_tab(SettingsTab::General);
        while ctx.iteration(false) {}

        // Find the segmented Theme control (System | Light | Dark) and select Dark.
        let seg_buttons: Vec<gtk4::ToggleButton> = widgets
            .iter()
            .filter_map(|w| w.downcast_ref::<gtk4::ToggleButton>())
            .filter(|b| b.has_css_class("lindm-seg-btn"))
            .cloned()
            .collect();
        let seg_labels: Vec<Option<String>> = seg_buttons
            .iter()
            .map(|b| b.label().map(|s| s.to_string()))
            .collect();
        assert_eq!(
            seg_labels,
            vec![
                Some("System".to_string()),
                Some("Light".to_string()),
                Some("Dark".to_string()),
            ],
            "Theme segmented control must present System | Light | Dark"
        );
        seg_buttons[2].set_active(true);
        while ctx.iteration(false) {}

        assert!(
            save_btn.is_sensitive(),
            "changing Theme segmented control must mark Settings dirty and enable Save"
        );
        assert!(
            footer_rev.reveals_child(),
            "unsaved-changes footer must reveal once Settings is dirty"
        );
        assert!(
            lindm_ui::window::is_gtk_dark_requested(&gtk_settings),
            "changing Theme segmented control to Dark must live-preview dark theme"
        );
        assert_eq!(
            load_ui_theme(&config_dir),
            UiTheme::Light,
            "Theme change must not persist to ui-theme.txt before Save"
        );

        // Switching to About tab while dirty must keep Save/Cancel footer revealed.
        settings_view.set_tab(SettingsTab::About);
        while ctx.iteration(false) {}
        assert!(
            footer_rev.reveals_child(),
            "About tab must keep unsaved-changes footer visible when Settings has unsaved changes"
        );

        // Reduced motion toggle disables Settings transitions cleanly.
        settings_view.sync_animations(false);
        assert_eq!(footer_rev.transition_duration(), 0);
        settings_view.sync_animations(true);
        assert!(footer_rev.transition_duration() > 0);

        // Reverting inline Settings without Save must revert dark color scheme and keep ui-theme.txt Light.
        settings_view.revert_preview_theme();
        while ctx.iteration(false) {}
        assert!(
            !lindm_ui::window::is_gtk_dark_requested(&gtk_settings),
            "closing Settings without Save must revert dark color scheme"
        );
        assert!(
            parent.has_css_class("lindm-light") && !parent.has_css_class("lindm-dark"),
            "reverting to Light must synchronize root window CSS classes immediately"
        );
        assert_eq!(
            load_ui_theme(&config_dir),
            UiTheme::Light,
            "closing Settings without Save must not modify ui-theme.txt"
        );

        // Dark -> Light live preview under Kali-Dark must strip .lindm-dark and apply .lindm-light immediately.
        gtk_settings.set_gtk_theme_name(Some("Kali-Dark"));
        lindm_ui::window::apply_gtk_theme(UiTheme::Dark);
        while ctx.iteration(false) {}
        assert!(
            parent.has_css_class("lindm-dark") && !parent.has_css_class("lindm-light"),
            "Dark theme must apply .lindm-dark on toplevel window"
        );
        lindm_ui::window::apply_gtk_theme(UiTheme::Light);
        while ctx.iteration(false) {}
        assert!(
            parent.has_css_class("lindm-light") && !parent.has_css_class("lindm-dark"),
            "Dark -> Light live preview must remove .lindm-dark and apply .lindm-light"
        );

        // Restore System property cleanly before leaving the shared GTK thread.
        lindm_ui::window::apply_gtk_theme(UiTheme::System);
        parent.destroy();
        while ctx.iteration(false) {}
        Ok(())
    })
}

#[test]
fn settings_reset_to_defaults_stages_defaults_preserves_tokens_and_supports_cancel_and_save(
) -> anyhow::Result<()> {
    use gtk4::glib;
    use gtk4::prelude::*;
    use lindm_client::{
        compute_progress_window_size, load_ui_theme, save_ui_theme, SettingsTab, UiTheme,
        EXTENSION_TOKEN_FILENAME,
    };
    use lindm_ui::window::strip_maximize_from_decoration_layout;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    // Verify screen-aware sizing and maximize-stripping helpers are exported cleanly.
    assert_eq!(compute_progress_window_size(Some((1366, 768))), (600, 420));
    assert_eq!(compute_progress_window_size(Some((1920, 1080))), (691, 443));
    assert_eq!(compute_progress_window_size(Some((2560, 1440))), (720, 480));
    assert_eq!(compute_progress_window_size(None), (660, 444));
    assert_eq!(
        strip_maximize_from_decoration_layout(Some("menu:minimize,maximize,close")),
        "menu:minimize,close"
    );

    let dir = TempDir::new()?;
    let config_dir = dir.path().to_path_buf();
    let ext_token_path = config_dir.join(EXTENSION_TOKEN_FILENAME);
    let original_ext_token = "paired-browser-extension-secret-token-123456\n";
    std::fs::write(&ext_token_path, original_ext_token)?;
    save_ui_theme(&config_dir, UiTheme::Dark)?;

    let rt_daemon = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let daemon = rt_daemon.block_on(start_server(test_server_config(&dir, 0)))?;
    let port = daemon.addr.port();
    let auth_token_path = daemon.token_path.clone();
    let original_auth_token = std::fs::read_to_string(&auth_token_path)?;

    let mut custom = Settings::default();
    custom.general.max_connections = 16;
    custom.general.max_concurrent_downloads = 7;
    custom.general.spawn_mode = SpawnMode::OneByOne;
    custom.general.bandwidth_limit_kbps = 1024;
    custom.general.show_progress_window = false;
    custom.general.autostart = false;
    custom.proxy.mode = ProxyMode::Socks5;
    custom.proxy.host = "127.0.0.1".to_string();
    custom.proxy.port = 1080;
    custom.proxy.auth = Some(ProxyAuth {
        username: "proxyuser".to_string(),
        password: "proxypass".to_string(),
    });
    custom
        .passwords
        .upsert("downloads.example.com", "alice", "kept-secret");

    let endpoint = DaemonEndpoint {
        port,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    rt_daemon.block_on(async {
        let client = DaemonClient::connect_or_spawn(endpoint.clone()).await?;
        client.update_settings(&custom).await?;
        anyhow::Ok(())
    })?;

    let saved_slot = Arc::new(std::sync::Mutex::new(None::<Settings>));
    let saved_slot_gtk = Arc::clone(&saved_slot);
    let custom_gtk = custom.clone();
    let endpoint_gtk = endpoint.clone();
    let ext_token_path_gtk = ext_token_path.clone();

    let gtk_res = run_on_gtk_thread(move || {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()?,
        );
        let client = rt.block_on(DaemonClient::connect_or_spawn(endpoint_gtk.clone()))?;
        let gtk_settings =
            gtk4::Settings::default().ok_or_else(|| anyhow::anyhow!("expected gtk4::Settings"))?;

        lindm_ui::window::apply_gtk_theme(UiTheme::Dark);
        let parent = gtk4::Window::builder().build();
        let saved_ref = Rc::new(RefCell::new(None::<Settings>));
        let saved_cb = saved_ref.clone();
        let view = lindm_ui::settings_dialog::build_inline_settings_view(
            &parent,
            client.clone(),
            rt.clone(),
            custom_gtk.clone(),
            SettingsTab::Proxy,
            move |saved| {
                *saved_cb.borrow_mut() = Some(saved);
            },
            || {},
            |_, _| {},
        );
        parent.set_child(Some(&view.root));
        parent.present();

        let ctx = glib::MainContext::default();
        for _ in 0..20 {
            while ctx.iteration(false) {}
            std::thread::sleep(Duration::from_millis(5));
        }

        let reset_btn = view.reset_defaults_button().clone();
        let save_btn = view.save_button().clone();
        let footer_rev = view.footer_revealer().clone();

        assert!(
            reset_btn.is_sensitive(),
            "Reset to Defaults must be enabled when preferences differ from defaults"
        );
        assert!(!save_btn.is_sensitive());

        // Trigger Reset to Defaults from Proxy / Socks tab.
        reset_btn.emit_clicked();
        while ctx.iteration(false) {}

        assert!(
            view.is_dirty(),
            "Reset to Defaults must stage unsaved changes"
        );
        assert!(save_btn.is_sensitive(), "Save must enable after reset");
        assert!(
            footer_rev.reveals_child(),
            "Cancel/Save footer must reveal after reset"
        );
        assert!(
            !reset_btn.is_sensitive(),
            "Reset to Defaults must disable once staged preferences equal defaults"
        );
        assert!(
            !lindm_ui::window::is_gtk_dark_requested(&gtk_settings),
            "Reset to Defaults must live-preview default Light theme"
        );
        assert_eq!(
            std::fs::read_to_string(&ext_token_path_gtk)?,
            original_ext_token,
            "Reset to Defaults must never modify extension.token"
        );

        // Cancel / revert must restore Dark preview without persisting defaults.
        view.revert_preview_theme();
        while ctx.iteration(false) {}
        assert!(
            lindm_ui::window::is_gtk_dark_requested(&gtk_settings),
            "Reverting after Reset to Defaults must restore committed Dark theme"
        );
        assert_eq!(load_ui_theme(&endpoint_gtk.config_dir), UiTheme::Dark);

        // Re-apply Reset to Defaults and click Save to commit defaults to daemon.
        let view2 = lindm_ui::settings_dialog::build_inline_settings_view(
            &parent,
            client,
            rt,
            custom_gtk,
            SettingsTab::General,
            move |saved| {
                if let Ok(mut guard) = saved_slot_gtk.lock() {
                    *guard = Some(saved);
                }
            },
            || {},
            |_, _| {},
        );
        parent.set_child(Some(&view2.root));
        for _ in 0..20 {
            while ctx.iteration(false) {}
            std::thread::sleep(Duration::from_millis(5));
        }

        view2.reset_defaults_button().emit_clicked();
        while ctx.iteration(false) {}
        view2.save_button().emit_clicked();
        for _ in 0..60 {
            while ctx.iteration(false) {}
            if saved_ref.borrow().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        lindm_ui::window::apply_gtk_theme(UiTheme::System);
        parent.destroy();
        while ctx.iteration(false) {}
        Ok(())
    });

    let reloaded = rt_daemon.block_on(async {
        let client = DaemonClient::connect_or_spawn(endpoint).await?;
        client.get_settings().await
    })?;
    rt_daemon.block_on(daemon.shutdown())?;
    gtk_res?;

    let defaults = Settings::default();
    assert_eq!(
        reloaded.general.max_connections,
        defaults.general.max_connections
    );
    assert_eq!(
        reloaded.general.max_concurrent_downloads,
        defaults.general.max_concurrent_downloads
    );
    assert_eq!(reloaded.general.spawn_mode, defaults.general.spawn_mode);
    assert_eq!(
        reloaded.general.bandwidth_limit_kbps,
        defaults.general.bandwidth_limit_kbps
    );
    assert_eq!(
        reloaded.general.show_progress_window,
        defaults.general.show_progress_window
    );
    assert_eq!(reloaded.proxy, defaults.proxy);
    assert_eq!(
        reloaded.passwords.entries.len(),
        1,
        "Reset to Defaults must preserve saved site logins"
    );
    assert_eq!(
        reloaded.passwords.entries[0].domain,
        "downloads.example.com"
    );
    assert_eq!(load_ui_theme(&config_dir), UiTheme::Light);
    assert_eq!(
        std::fs::read_to_string(&ext_token_path)?,
        original_ext_token,
        "Saving reset defaults must preserve paired browser extension token"
    );
    assert_eq!(
        std::fs::read_to_string(&auth_token_path)?,
        original_auth_token,
        "Saving reset defaults must preserve daemon auth token"
    );
    Ok(())
}
