use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    px, size, AppContext, Bounds, Entity, KeyBinding, ScrollStrategy, TestAppContext, WindowBounds,
    WindowOptions,
};
use rustdownload_client::{
    load_ui_theme, save_ui_theme, DaemonEndpoint, DaemonEvent, DownloadItem, DownloadView,
    PairingRequest, UiTheme,
};
use rustdownload_core::{
    CategoryFolders, DownloadOptions, PairingOverviewResponse, PendingPairingItem, PersistedStatus,
    ProgressFrame, SegmentSnapshot, Settings, AUTH_TOKEN_FILENAME, EXTENSION_TOKEN_FILENAME,
    UI_SCALE_AUTO,
};
use tokio::sync::mpsc;

use crate::bridge::{BridgeEvent, DaemonBridge};
use crate::completion_window::CompletionWindowView;
use crate::downloads::download_row_height;
use crate::progress_window::ProgressWindowView;
use crate::theme::{apply_rustdownload_theme, scaled_rem_size};
use crate::tray::{SystemTray, TrayCommand};
use crate::{AppCore, AppShell, EscapeAction, StartupUiPrefs};

fn isolated_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "rustdownload-ui-{tag}-{}-{nanos}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn spawn_test_core(
    endpoint: DaemonEndpoint,
    cx: &mut TestAppContext,
) -> (Entity<AppCore>, mpsc::UnboundedSender<TrayCommand>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let core = cx.update(|cx| {
        let (bridge, bridge_rx) = DaemonBridge::new_inert();
        cx.new(|cx| {
            AppCore::new(
                endpoint,
                bridge,
                bridge_rx,
                cmd_rx,
                StartupUiPrefs {
                    theme: UiTheme::Dark,
                    scale_percent: UI_SCALE_AUTO,
                    auto_scale: 1.0,
                    linux_system_theme: None,
                },
                None,
                cx,
            )
        })
    });
    (core, cmd_tx)
}

async fn open_test_main_window(
    core: Entity<AppCore>,
    cx: &mut TestAppContext,
) -> (gpui_kit::AnyWindowHandle, Entity<AppShell>) {
    let core_for_win = core.clone();
    let (handle, shell) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(1120.0), px(680.0)),
                    ))),
                    ..Default::default()
                },
                cx,
                move |window, cx| cx.new(|cx| AppShell::new(core_for_win, window, cx)),
            )
        })
        .await
        .expect("open main window");
    cx.update(|cx| {
        core.update(cx, |c, _| {
            c.register_main_window_for_test(handle, &shell);
        });
    });
    (handle, shell)
}

fn sample_download(id: &str, filename: &str, status: PersistedStatus) -> DownloadItem {
    DownloadItem {
        id: id.to_string(),
        url: format!("https://cdn.example.org/releases/{filename}"),
        filename: filename.to_string(),
        dest_path: PathBuf::from(format!("/tmp/Archives/{filename}")),
        category: Some("Archives".to_string()),
        referer: None,
        resumable: true,
        temp_path: None,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_010,
        status,
        downloaded_bytes: if status == PersistedStatus::Completed {
            1_000_000
        } else {
            500_000
        },
        total_bytes: Some(1_000_000),
        speed_bps: if status == PersistedStatus::Downloading {
            125_000
        } else {
            0
        },
        active_workers: if status == PersistedStatus::Downloading {
            4
        } else {
            0
        },
        segments: vec![
            SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                written_byte: 250_000,
                end_byte: 250_000,
                completed: true,
            },
            SegmentSnapshot {
                segment_id: 1,
                start_byte: 250_000,
                written_byte: 400_000,
                end_byte: 500_000,
                completed: false,
            },
            SegmentSnapshot {
                segment_id: 2,
                start_byte: 500_000,
                written_byte: 550_000,
                end_byte: 750_000,
                completed: false,
            },
            SegmentSnapshot {
                segment_id: 3,
                start_byte: 750_000,
                written_byte: 800_000,
                end_byte: 1_000_000,
                completed: false,
            },
        ],
        last_error: None,
        file_missing: false,
        options: DownloadOptions::default(),
        adaptive_concurrency_cap: None,
    }
}

#[gpui_kit::test]
async fn settings_reset_restores_defaults_and_preserves_extension_auth_token(
    cx: &mut TestAppContext,
) {
    let config_dir = isolated_test_dir("reset-token");
    let auth_path = config_dir.join(AUTH_TOKEN_FILENAME);
    let ext_path = config_dir.join(EXTENSION_TOKEN_FILENAME);
    fs::write(&auth_path, "master-daemon-token-12345").expect("write auth token");
    fs::write(&ext_path, "paired-extension-token-98765").expect("write extension token");

    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);
    let (handle, shell) = open_test_main_window(core.clone(), cx).await;

    // Mutate settings away from defaults before testing Reset to Defaults.
    cx.update(|cx| {
        core.update(cx, |c, cx| {
            let mut custom = Settings::default();
            custom.general.max_connections = 16;
            custom.general.create_category_folders = true;
            custom.general.category_folders.videos.folder = "CustomMovies".to_string();
            c.state.settings = Some(custom);
            cx.notify();
        });
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("titlebar-settings", cx);
        window.render_frame(cx);
        window.click("settings-reset-defaults", cx);
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        window.click("reset-confirm", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("drive settings reset");

    cx.update(|cx| {
        let reset = shell.read(cx).effective_settings(cx);
        assert_eq!(reset, Settings::default());
        assert_eq!(
            shell.read(cx).ui_theme(cx),
            UiTheme::System,
            "Reset to Defaults must restore System appearance"
        );
        assert_eq!(
            fs::read_to_string(&auth_path).expect("read auth token"),
            "master-daemon-token-12345"
        );
        assert_eq!(
            fs::read_to_string(&ext_path).expect("read extension token"),
            "paired-extension-token-98765"
        );
    });

    let _ = fs::remove_dir_all(&config_dir);
}
#[gpui_kit::test]
async fn category_folders_dialog_edits_and_resets_rules(cx: &mut TestAppContext) {
    let config_dir = isolated_test_dir("cat-folders");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);
    let (handle, shell) = open_test_main_window(core, cx).await;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("titlebar-settings", cx);
        window.render_frame(cx);
        window.click("configure-category-folders", cx);
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));

        // Append custom suffix to Videos folder and save.
        window.click("cat-folder-0", cx);
        window.input("HD", cx);
        window.click("cat-save", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("edit category folders");

    cx.update(|cx| {
        let cats = &shell
            .read(cx)
            .effective_settings(cx)
            .general
            .category_folders;
        assert!(cats.videos.folder.contains("HD"));
    });

    // Reopen and use Reset categories -> Save.
    cx.update_window(handle, |_, window, cx| {
        window.click("configure-category-folders", cx);
        window.render_frame(cx);
        window.click("cat-reset", cx);
        window.click("cat-save", cx);
        window.render_frame(cx);
    })
    .expect("reset category folders");

    cx.update(|cx| {
        assert_eq!(
            *shell
                .read(cx)
                .effective_settings(cx)
                .general
                .category_folders,
            CategoryFolders::default()
        );
    });

    let _ = fs::remove_dir_all(&config_dir);
}
#[gpui_kit::test]
async fn add_url_dialog_validates_url_before_closing(cx: &mut TestAppContext) {
    let config_dir = isolated_test_dir("add-url");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);
    let (handle, _shell) = open_test_main_window(core, cx).await;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("header-add-url", cx);
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));

        // Invalid URL keeps the dialog open with inline validation error.
        window.click("add-url-input", cx);
        window.input("ftp://not-http.example/file.zip", cx);
        window.click("add-dialog-submit", cx);
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));

        // Replace with valid HTTPS URL -> dialog closes.
        window.click("add-url-input", cx);
        window.press("secondary-a", cx);
        window.press("backspace", cx);
        window.input("https://example.org/file.zip", cx);
        window.click("add-dialog-submit", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("drive add url dialog");

    let _ = fs::remove_dir_all(&config_dir);
}
#[gpui_kit::test]
async fn progress_window_renders_three_tabs_and_fits_footer_at_minimum_size(
    cx: &mut TestAppContext,
) {
    let config_dir = isolated_test_dir("progress-win");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);

    let item = sample_download(
        "dl-test-1",
        "rustdownload-linux-x86_64.tar.gz",
        PersistedStatus::Downloading,
    );
    let mut view = DownloadView::from_item(item.clone());
    view.eta_seconds = Some(42);
    cx.update(|cx| {
        core.update(cx, |c, _| {
            c.state.apply_event(BridgeEvent::ItemUpserted(item));
        });
    });

    let core_weak = core.downgrade();
    let (pw_handle, _pw_view) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(560.0), px(380.0)),
                    ))),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| ProgressWindowView::new(view, 8, core_weak, window, cx))
                },
            )
        })
        .await
        .expect("open progress window");

    cx.update_window(pw_handle, |_, window, cx| {
        window.render_frame(cx);
        let cancel_btn = window.find("pw-cancel-download");
        let close_btn = window.find("pw-close-window");
        let pause_btn = window.find("pw-primary-toggle");
        assert!(cancel_btn.visible());
        assert!(close_btn.visible());
        assert!(pause_btn.visible());
        assert!(cancel_btn.bounds().bottom() <= px(380.0));
        assert!(pause_btn.bounds().right() <= px(560.0));
        assert!(window.try_find("win-btn-maximize").is_none());
        assert!(window.try_find("win-btn-minimize").is_some());
        assert!(window.try_find("win-btn-close").is_some());
    })
    .expect("inspect progress window layout");

    let _ = fs::remove_dir_all(&config_dir);
}
#[gpui_kit::test]
async fn sidebar_speed_limit_chip_opens_speed_and_queue_dialog(cx: &mut TestAppContext) {
    let config_dir = isolated_test_dir("sidebar-speed-limit");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);
    let (handle, _shell) = open_test_main_window(core, cx).await;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let daemon_status = window.find("sidebar-daemon-status");
        assert!(daemon_status.visible());
        assert!(
            daemon_status.bounds().size.height <= px(24.0),
            "daemon status label should fit on a single line without wrapping"
        );
        assert!(!window.has_active_dialog(cx));
        window.click("sidebar-speed-limit", cx);
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        window.click("sq-cancel", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("drive sidebar speed limit dialog");

    let _ = fs::remove_dir_all(&config_dir);
}
#[gpui_kit::test]
async fn download_lifecycle_opens_progress_then_replaces_with_completion_without_main_window(
    cx: &mut TestAppContext,
) {
    let config_dir = isolated_test_dir("lifecycle-windows");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);

    // Intentionally do NOT open a main window (simulates main window hidden/closed to tray).
    cx.update(|cx| {
        assert!(!core.read(cx).has_main_window());
        core.update(cx, |c, cx| {
            c.handle_bridge_event(
                BridgeEvent::Daemon(DaemonEvent::DownloadsLoaded(vec![])),
                cx,
            );
            c.handle_bridge_event(
                BridgeEvent::ItemCreated(sample_download(
                    "dl-auto-1",
                    "ubuntu-24.04.iso",
                    PersistedStatus::Downloading,
                )),
                cx,
            );
        });
    });
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(core.read(cx).progress_window_count(), 1);
        assert_eq!(core.read(cx).completion_window_count(), 0);
    });

    // Transition download to Completed -> closes Progress Window and opens standalone Completion Window.
    cx.update(|cx| {
        core.update(cx, |c, cx| {
            c.handle_bridge_event(
                BridgeEvent::Daemon(DaemonEvent::Progress(ProgressFrame {
                    download_id: "dl-auto-1".to_string(),
                    status: "completed".to_string(),
                    downloaded_bytes: 1_000_000,
                    total_bytes: Some(1_000_000),
                    total_speed_bps: 0,
                    eta_seconds: None,
                    segments: Vec::new(),
                    last_error: None,
                    file_missing: false,
                    adaptive_concurrency_cap: None,
                })),
                cx,
            );
        });
    });
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(
            core.read(cx).progress_window_count(),
            0,
            "completed download must auto-close its Progress Window"
        );
        assert_eq!(
            core.read(cx).completion_window_count(),
            1,
            "completed download must open a standalone Completion Window even with no main window"
        );
    });

    let _ = fs::remove_dir_all(&config_dir);
}
#[gpui_kit::test]
async fn completion_window_renders_actions_without_maximize_and_closes_on_escape(
    cx: &mut TestAppContext,
) {
    let config_dir = isolated_test_dir("completion-win");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
        cx.bind_keys([KeyBinding::new(
            "escape",
            EscapeAction,
            Some("RustdownloadApp"),
        )]);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);
    let core_weak = core.downgrade();

    let item = sample_download(
        "dl-done-1",
        "rustdownload-1.0.2-linux-x64.tar.gz",
        PersistedStatus::Completed,
    );
    let (cw_handle, _cw_view) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(460.0), px(240.0)),
                    ))),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| CompletionWindowView::new(item, core_weak, window, cx))
                },
            )
        })
        .await
        .expect("open completion window");

    cx.update_window(cw_handle, |_, window, cx| {
        window.render_frame(cx);
        let close_btn = window.find("cw-close");
        let open_folder = window.find("cw-open-folder");
        let open_file = window.find("cw-open-file");
        assert!(close_btn.visible());
        assert!(open_folder.visible());
        assert!(open_file.visible());
        assert!(close_btn.bounds().bottom() <= px(240.0));
        assert!(open_file.bounds().right() <= px(460.0));
        assert!(window.try_find("win-btn-maximize").is_none());
        assert!(window.try_find("win-btn-minimize").is_some());
        assert!(window.try_find("win-btn-close").is_some());

        // Pressing Escape dismisses the Completion Window.
        window.press("escape", cx);
    })
    .expect("inspect completion window");

    cx.run_until_parked();
    assert!(
        cx.update_window(cw_handle, |_, _, _| {}).is_err(),
        "Completion Window must close when Escape is pressed"
    );

    let _ = fs::remove_dir_all(&config_dir);
}
#[gpui_kit::test]
async fn tray_commands_dispatch_show_add_url_pause_all_resume_all_and_quit(
    cx: &mut TestAppContext,
) {
    let config_dir = isolated_test_dir("tray-dispatch");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);

    cx.update(|cx| {
        core.update(cx, |c, cx| {
            c.handle_bridge_event(
                BridgeEvent::Daemon(DaemonEvent::DownloadsLoaded(vec![
                    sample_download("dl-active", "a.bin", PersistedStatus::Downloading),
                    sample_download("dl-paused", "b.bin", PersistedStatus::Paused),
                    sample_download("dl-done", "c.bin", PersistedStatus::Completed),
                ])),
                cx,
            );
        });
    });

    // Show reopens main window when hidden/absent.
    cx.update(|cx| {
        core.update(cx, |c, cx| {
            c.handle_tray_command(TrayCommand::Show, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            core.read(cx).last_dispatched_tray_command,
            Some(TrayCommand::Show)
        );
        assert!(core.read(cx).has_main_window());
    });

    // AddUrl opens the Add URL dialog on the main window.
    cx.update(|cx| {
        core.update(cx, |c, cx| {
            c.handle_tray_command(TrayCommand::AddUrl, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            core.read(cx).last_dispatched_tray_command,
            Some(TrayCommand::AddUrl)
        );
    });

    // PauseAll targets active/queued downloads only; ResumeAll targets paused/failed downloads only.
    cx.update(|cx| {
        core.update(cx, |c, cx| {
            c.handle_tray_command(TrayCommand::PauseAll, cx);
            assert_eq!(c.last_bulk_pause_ids, vec!["dl-active".to_string()]);
            c.handle_tray_command(TrayCommand::ResumeAll, cx);
            assert_eq!(c.last_bulk_resume_ids, vec!["dl-paused".to_string()]);
            c.handle_tray_command(TrayCommand::Quit, cx);
            assert_eq!(c.last_dispatched_tray_command, Some(TrayCommand::Quit));
            assert!(!c.has_main_window());
        });
    });

    let _ = fs::remove_dir_all(&config_dir);
}
#[gpui_kit::test]
async fn pairing_request_opens_approval_modal_even_with_existing_token_on_disk(
    cx: &mut TestAppContext,
) {
    let config_dir = isolated_test_dir("pairing-modal");
    // Simulate a pre-existing extension.token written on daemon startup before any browser paired.
    fs::write(
        config_dir.join(EXTENSION_TOKEN_FILENAME),
        "preexisting-extension-token-on-disk",
    )
    .expect("write existing extension token");

    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);
    let (handle, _shell) = open_test_main_window(core.clone(), cx).await;

    // Even with extension.token on disk, browser is NOT connected until authenticated.
    cx.update(|cx| {
        assert!(!core.read(cx).state.extension_connected);
        assert!(core.read(cx).state.active_pairing().is_none());
    });

    // Deliver a pairing request event (like code 844211) from the daemon.
    cx.update(|cx| {
        core.update(cx, |c, cx| {
            c.handle_bridge_event(
                BridgeEvent::Daemon(DaemonEvent::PairingRequested(PairingRequest {
                    request_id: "req-844211".to_string(),
                    code: "844211".to_string(),
                    client_name: "Firefox Extension".to_string(),
                    origin: "moz-extension://test-uuid".to_string(),
                })),
                cx,
            );
        });
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.has_active_dialog(cx),
            "pairing request must open the approval modal in the main window"
        );
        assert!(window.find("pairing-code-display").visible());
        assert!(window.find("pairing-approve-btn").visible());
        assert!(window.find("pairing-deny-btn").visible());

        // Clicking Approve dismisses the modal cleanly.
        window.click("pairing-approve-btn", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("drive pairing modal");

    // Simulate PairingOverviewLoaded from daemon showing another pending request while on Settings.
    cx.update_window(handle, |_, window, cx| {
        window.click("titlebar-settings", cx);
        window.render_frame(cx);
    })
    .expect("open settings");

    cx.update(|cx| {
        core.update(cx, |c, cx| {
            c.handle_bridge_event(
                BridgeEvent::Daemon(DaemonEvent::PairingOverviewLoaded(
                    PairingOverviewResponse {
                        connected: false,
                        pending: vec![PendingPairingItem {
                            request_id: "req-settings-2".to_string(),
                            code: "551199".to_string(),
                            client_name: "Chrome Extension".to_string(),
                            origin: "chrome-extension://abcdef".to_string(),
                        }],
                    },
                )),
                cx,
            );
        });
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.has_active_dialog(cx),
            "pending pairing discovered on overview sync must also open approval modal"
        );
        window.click("pairing-deny-btn", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("approve/deny overview pairing");

    // Resolving clears it from queue and Settings -> Browser reflects Connected once overview updates.
    cx.update(|cx| {
        core.update(cx, |c, cx| {
            c.handle_bridge_event(
                BridgeEvent::Daemon(DaemonEvent::PairingOverviewLoaded(
                    PairingOverviewResponse {
                        connected: true,
                        pending: vec![],
                    },
                )),
                cx,
            );
        });
        assert!(core.read(cx).state.extension_connected);
        assert!(core.read(cx).state.active_pairing().is_none());
    });

    let _ = fs::remove_dir_all(&config_dir);
}
#[gpui_kit::test]
async fn zoom_shortcuts_clamp_to_90_140_noop_at_bounds_and_ignore_stale_echoes(
    cx: &mut TestAppContext,
) {
    let config_dir = isolated_test_dir("zoom-bounds");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);
    let (_handle, _shell) = open_test_main_window(core.clone(), cx).await;

    // Starting at Auto (effective 100%): step up to 110 -> 125 -> 140, then verify 140 is a no-op.
    cx.update(|cx| {
        core.update(cx, |c, cx| {
            assert_eq!(c.ui_scale_percent, UI_SCALE_AUTO);
            c.zoom_step(true, cx);
            assert_eq!(c.ui_scale_percent, 110);
            c.zoom_step(true, cx);
            assert_eq!(c.ui_scale_percent, 125);
            c.zoom_step(true, cx);
            assert_eq!(c.ui_scale_percent, 140);
            let rev_at_max = c.settings_revision();
            // Spamming ZoomIn at 140% must be an immediate no-op.
            c.zoom_step(true, cx);
            c.zoom_step(true, cx);
            assert_eq!(c.ui_scale_percent, 140);
            assert_eq!(c.settings_revision(), rev_at_max);
            // Debounced save has not fired synchronously yet.
            assert_eq!(c.scale_save_dispatches, 0);

            // A stale WS SettingsLoaded echo (e.g. 110%) while debouncing must NOT revert 140%.
            let mut stale = Settings::default();
            stale.general.ui_scale_percent = 110;
            c.handle_bridge_event(BridgeEvent::Daemon(DaemonEvent::SettingsLoaded(stale)), cx);
            assert_eq!(c.ui_scale_percent, 140);

            // A stale SettingsSaved response from an older revision must NOT revert 140%.
            let mut older_saved = Settings::default();
            older_saved.general.ui_scale_percent = 110;
            c.handle_bridge_event(
                BridgeEvent::SettingsSaved {
                    revision: rev_at_max - 1,
                    settings: older_saved,
                },
                cx,
            );
            assert_eq!(c.ui_scale_percent, 140);

            // Step down all the way to 90%, then verify ZoomOut at 90% is an immediate no-op.
            c.zoom_step(false, cx);
            assert_eq!(c.ui_scale_percent, 125);
            c.zoom_step(false, cx);
            assert_eq!(c.ui_scale_percent, 110);
            c.zoom_step(false, cx);
            assert_eq!(c.ui_scale_percent, 100);
            c.zoom_step(false, cx);
            assert_eq!(c.ui_scale_percent, 90);
            let rev_at_min = c.settings_revision();
            c.zoom_step(false, cx);
            c.zoom_step(false, cx);
            assert_eq!(c.ui_scale_percent, 90);
            assert_eq!(c.settings_revision(), rev_at_min);
        });
    });

    let _ = fs::remove_dir_all(&config_dir);
}
#[test]
fn initial_ui_theme_defaults_to_system_and_preserves_saved_user_choice() {
    let config_dir = isolated_test_dir("initial-theme");
    assert_eq!(load_ui_theme(&config_dir), UiTheme::System);

    save_ui_theme(&config_dir, UiTheme::Dark).expect("save dark");
    assert_eq!(load_ui_theme(&config_dir), UiTheme::Dark);

    save_ui_theme(&config_dir, UiTheme::Light).expect("save light");
    assert_eq!(load_ui_theme(&config_dir), UiTheme::Light);

    save_ui_theme(&config_dir, UiTheme::System).expect("save system");
    assert_eq!(load_ui_theme(&config_dir), UiTheme::System);

    let _ = fs::remove_dir_all(&config_dir);
}
#[gpui_kit::test]
async fn titlebar_search_is_centered_across_scales_speeds_and_hides_hint_on_focus(
    cx: &mut TestAppContext,
) {
    let config_dir = isolated_test_dir("titlebar-search-center");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);
    let (handle, _shell) = open_test_main_window(core.clone(), cx).await;

    let hint_selector = "titlebar-search-hint";

    // Verify mathematical horizontal centering and zero overlap across 90%..140% scales
    // and both Dark and Light themes with 0 B/s and high aggregate speed (125.4 MB/s).
    for (mode, scale) in [
        (gpui_kit::component::ThemeMode::Dark, 0.9),
        (gpui_kit::component::ThemeMode::Dark, 1.0),
        (gpui_kit::component::ThemeMode::Light, 1.25),
        (gpui_kit::component::ThemeMode::Light, 1.4),
    ] {
        cx.update(|cx| {
            apply_rustdownload_theme(mode, scale, cx);
        });

        for speed_bps in [0_u64, 131_491_430_u64] {
            cx.update(|cx| {
                core.update(cx, |c, cx| {
                    let mut item = sample_download(
                        "dl-speed-test",
                        "archive.tar.gz",
                        PersistedStatus::Downloading,
                    );
                    item.speed_bps = speed_bps;
                    c.state.apply_event(BridgeEvent::ItemUpserted(item));
                    cx.notify();
                });
            });

            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let win_w: f32 = window.viewport_size().width.into();
                let brand = window.find("titlebar-brand").bounds();
                let search = window.find("titlebar-search").bounds();
                let right = window.find("titlebar-right-controls").bounds();
                let search_center: f32 = f32::from(search.origin.x) + f32::from(search.size.width) * 0.5;
                let win_center = win_w * 0.5;
                assert!(
                    (search_center - win_center).abs() <= 1.0,
                    "search bar not centered at scale={scale}, speed={speed_bps}: search_center={search_center}, win_center={win_center}, brand={brand:?}, search={search:?}, right={right:?}"
                );
                assert!(
                    brand.right() < search.left(),
                    "brand overlaps search at scale={scale}, speed={speed_bps}: brand={brand:?}, search={search:?}"
                );
                assert!(
                    search.right() < right.left(),
                    "search overlaps right controls at scale={scale}, speed={speed_bps}: search={search:?}, right={right:?}"
                );
            })
            .expect("verify titlebar centering");
        }
    }

    // Verify Ctrl+F hint visibility: shown when empty + unfocused, hidden when focused or non-empty.
    cx.update(|cx| {
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let hint = window
            .try_find(hint_selector)
            .expect("shortcut hint must be visible when search is empty and unfocused");
        let search = window.find("titlebar-search").bounds();
        let hint_bounds = hint.bounds();
        assert!(
            hint_bounds.top() > search.top() && hint_bounds.bottom() < search.bottom(),
            "shortcut hint must have breathing room inside search input: hint={hint_bounds:?}, search={search:?}"
        );
        let hint_mid_y = f32::from(hint_bounds.origin.y) + f32::from(hint_bounds.size.height) * 0.5;
        let search_mid_y = f32::from(search.origin.y) + f32::from(search.size.height) * 0.5;
        assert!(
            (hint_mid_y - search_mid_y).abs() <= 1.5,
            "shortcut hint must be vertically centered in search input: hint_mid_y={hint_mid_y}, search_mid_y={search_mid_y}"
        );

        // Focusing the search input hides the shortcut hint.
        window.click("titlebar-search", cx);
        window.render_frame(cx);
        assert!(
            window.try_find(hint_selector).is_none(),
            "shortcut hint must hide when search input is focused"
        );

        // Typing text keeps shortcut hint hidden even after blurring.
        window.input("ubuntu", cx);
        window.render_frame(cx);
        assert!(window.try_find(hint_selector).is_none());
        window.blur(cx);
        window.render_frame(cx);
        assert!(
            window.try_find(hint_selector).is_none(),
            "shortcut hint must remain hidden while search text is non-empty"
        );

        // Clearing search and blurring restores the shortcut hint.
        window.click("titlebar-search", cx);
        window.press("secondary-a", cx);
        window.press("backspace", cx);
        window.blur(cx);
        window.render_frame(cx);
        assert!(
            window.try_find(hint_selector).is_some(),
            "shortcut hint must reappear when search is empty and unfocused"
        );
    })
    .expect("verify shortcut hint focus/content visibility");

    // Verify narrow window shrinks search gracefully without overlapping brand or right controls.
    for narrow_width in [680.0_f32, 600.0_f32] {
        let core_narrow = core.clone();
        let (narrow_handle, _) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            Default::default(),
                            size(px(narrow_width), px(520.0)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    move |window, cx| cx.new(|cx| AppShell::new(core_narrow, window, cx)),
                )
            })
            .await
            .expect("open narrow main window");

        cx.update_window(narrow_handle, |_, window, cx| {
            window.render_frame(cx);
            let brand = window.find("titlebar-brand").bounds();
            let search = window.find("titlebar-search").bounds();
            let right = window.find("titlebar-right-controls").bounds();
            assert!(
                brand.right() < search.left(),
                "narrow window ({narrow_width}px): brand overlaps search: brand={brand:?}, search={search:?}"
            );
            assert!(
                search.right() < right.left(),
                "narrow window ({narrow_width}px): search overlaps right controls: search={search:?}, right={right:?}"
            );
        })
        .expect("verify narrow titlebar no overlap");
    }

    let _ = fs::remove_dir_all(&config_dir);
}

#[gpui_kit::test]
async fn close_to_tray_persists_core_and_tray_until_disabled_or_explicit_quit(
    cx: &mut TestAppContext,
) {
    let config_dir = isolated_test_dir("close-to-tray");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };

    // Case 1: close_to_tray == true keeps AppCore and SystemTray alive after closing the
    // main window, even when no external Entity<AppCore> handle is held outside AppCoreOwner.
    let tray_online = Arc::new(AtomicBool::new(true));
    let tray_shutdown = Arc::new(AtomicBool::new(false));
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let core_weak = {
        let endpoint = endpoint.clone();
        let tray =
            SystemTray::new_mock_for_test(Arc::clone(&tray_online), Arc::clone(&tray_shutdown));
        let core = cx.update(|cx| {
            let (bridge, bridge_rx) = DaemonBridge::new_inert();
            let core = cx.new(|cx| {
                AppCore::new(
                    endpoint,
                    bridge,
                    bridge_rx,
                    cmd_rx,
                    StartupUiPrefs {
                        theme: UiTheme::Dark,
                        scale_percent: UI_SCALE_AUTO,
                        auto_scale: 1.0,
                        linux_system_theme: None,
                    },
                    Some(tray),
                    cx,
                )
            });
            AppCore::retain_in_app(core.clone(), cx);
            core
        });
        let (handle, shell) = open_test_main_window(core.clone(), cx).await;
        let weak = core.downgrade();
        // Drop the caller's strong handles to mirror main()'s startup closure.
        drop(core);
        drop(shell);

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            #[cfg(not(target_os = "windows"))]
            window.click("win-btn-close", cx);
            #[cfg(target_os = "windows")]
            window.remove_window();
        })
        .expect("close main window");
        weak
    };

    cx.run_until_parked();
    cx.update(|cx| {
        let core = core_weak
            .upgrade()
            .expect("AppCore must stay alive after closing main window with close_to_tray enabled");
        assert!(!core.read(cx).has_main_window());
        assert!(!core.read(cx).is_quitting());
        assert!(core.read(cx).tray_is_online());
        assert!(!tray_shutdown.load(Ordering::Acquire));
    });

    // Clicking the tray icon (or single-instance relaunch) sends TrayCommand::Show and reopens.
    cmd_tx
        .send(TrayCommand::Show)
        .expect("send TrayCommand::Show");
    cx.run_until_parked();
    let reopened_handle = cx.update(|cx| {
        let core = core_weak
            .upgrade()
            .expect("AppCore must remain alive to handle TrayCommand::Show");
        assert!(core.read(cx).has_main_window());
        core.read(cx)
            .main_window_handle_for_test()
            .expect("reopened main window handle")
    });

    // Close again via OS-style window removal (Alt+F4 / xdg_toplevel::Close) -> stays in tray.
    cx.update_window(reopened_handle, |_, window, _| {
        window.remove_window();
    })
    .expect("close reopened window");
    cx.run_until_parked();
    cx.update(|cx| {
        let core = core_weak
            .upgrade()
            .expect("AppCore must remain alive after closing reopened window");
        assert!(!core.read(cx).has_main_window());
        assert!(!tray_shutdown.load(Ordering::Acquire));
    });

    // Case 2: Explicit Quit from tray shuts down the tray cleanly and releases AppCore.
    cmd_tx
        .send(TrayCommand::Quit)
        .expect("send TrayCommand::Quit");
    cx.run_until_parked();
    assert!(
        tray_shutdown.load(Ordering::Acquire),
        "explicit tray Quit must shut down the tray handle"
    );
    assert!(!tray_online.load(Ordering::Acquire));
    cx.update(|_| {
        assert!(
            core_weak.upgrade().is_none(),
            "explicit tray Quit must release AppCoreOwner"
        );
    });

    // Case 3: close_to_tray == false quits and shuts down the tray when the main window closes.
    let tray_online_off = Arc::new(AtomicBool::new(true));
    let tray_shutdown_off = Arc::new(AtomicBool::new(false));
    let (_cmd_tx_off, cmd_rx_off) = mpsc::unbounded_channel();
    let core_off_weak = {
        let tray = SystemTray::new_mock_for_test(
            Arc::clone(&tray_online_off),
            Arc::clone(&tray_shutdown_off),
        );
        let core = cx.update(|cx| {
            let (bridge, bridge_rx) = DaemonBridge::new_inert();
            let core = cx.new(|cx| {
                AppCore::new(
                    endpoint,
                    bridge,
                    bridge_rx,
                    cmd_rx_off,
                    StartupUiPrefs {
                        theme: UiTheme::Dark,
                        scale_percent: UI_SCALE_AUTO,
                        auto_scale: 1.0,
                        linux_system_theme: None,
                    },
                    Some(tray),
                    cx,
                )
            });
            core.update(cx, |c, _| {
                let mut settings = Settings::default();
                settings.general.close_to_tray = false;
                c.state.settings = Some(settings);
            });
            AppCore::retain_in_app(core.clone(), cx);
            core
        });
        let (handle, shell) = open_test_main_window(core.clone(), cx).await;
        let weak = core.downgrade();
        drop(core);
        drop(shell);

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            #[cfg(not(target_os = "windows"))]
            window.click("win-btn-close", cx);
            #[cfg(target_os = "windows")]
            window.remove_window();
        })
        .expect("close main window with close_to_tray disabled");
        weak
    };

    cx.run_until_parked();
    assert!(
        tray_shutdown_off.load(Ordering::Acquire),
        "closing main window with close_to_tray disabled must shut down the tray handle"
    );
    assert!(!tray_online_off.load(Ordering::Acquire));
    cx.update(|_| {
        assert!(
            core_off_weak.upgrade().is_none(),
            "closing main window with close_to_tray disabled must release AppCoreOwner"
        );
    });

    let _ = fs::remove_dir_all(&config_dir);
}

#[gpui_kit::test]
async fn settings_skips_rerenders_on_progress_ticks_and_updates_on_settings_events(
    cx: &mut TestAppContext,
) {
    let config_dir = isolated_test_dir("settings-progress-guard");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);
    let (handle, shell) = open_test_main_window(core.clone(), cx).await;

    cx.update(|cx| {
        core.update(cx, |c, cx| {
            c.handle_bridge_event(
                BridgeEvent::Daemon(DaemonEvent::DownloadsLoaded(vec![sample_download(
                    "dl-live-1",
                    "ubuntu-24.04.iso",
                    PersistedStatus::Downloading,
                )])),
                cx,
            );
        });
    });
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("titlebar-settings", cx);
        window.render_frame(cx);
    })
    .expect("open settings");
    cx.run_until_parked();

    let renders_after_open = cx.update(|cx| {
        assert!(shell.read(cx).settings_open);
        shell.read(cx).render_count()
    });

    // Simulate 2 seconds of 4 Hz ProgressFrame ticks while Settings is open.
    for tick in 1..=8u64 {
        cx.update(|cx| {
            core.update(cx, |c, cx| {
                c.handle_bridge_event(
                    BridgeEvent::Daemon(DaemonEvent::Progress(ProgressFrame {
                        download_id: "dl-live-1".to_string(),
                        status: "downloading".to_string(),
                        downloaded_bytes: 500_000 + tick * 10_000,
                        total_bytes: Some(1_000_000),
                        total_speed_bps: 40_000,
                        eta_seconds: Some(10),
                        segments: Vec::new(),
                        last_error: None,
                        file_missing: false,
                        adaptive_concurrency_cap: None,
                    })),
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }

    let renders_after_ticks = cx.update(|cx| shell.read(cx).render_count());
    assert_eq!(
        renders_after_ticks, renders_after_open,
        "4 Hz ProgressFrame ticks must not re-render Settings while settings_open == true"
    );

    // A non-progress event (SettingsLoaded) interleaved with a ProgressFrame must still re-render Settings.
    cx.update(|cx| {
        core.update(cx, |c, cx| {
            let mut updated = Settings::default();
            updated.general.max_connections = 12;
            c.handle_bridge_event(
                BridgeEvent::Daemon(DaemonEvent::SettingsLoaded(updated)),
                cx,
            );
            c.handle_bridge_event(
                BridgeEvent::Daemon(DaemonEvent::Progress(ProgressFrame {
                    download_id: "dl-live-1".to_string(),
                    status: "downloading".to_string(),
                    downloaded_bytes: 600_000,
                    total_bytes: Some(1_000_000),
                    total_speed_bps: 40_000,
                    eta_seconds: Some(9),
                    segments: Vec::new(),
                    last_error: None,
                    file_missing: false,
                    adaptive_concurrency_cap: None,
                })),
                cx,
            );
        });
    });
    cx.run_until_parked();

    let renders_after_settings_event = cx.update(|cx| shell.read(cx).render_count());
    assert!(
        renders_after_settings_event > renders_after_open,
        "non-progress Settings updates must still re-render Settings even when followed by a ProgressFrame"
    );

    // Closing Settings resumes live ProgressFrame re-renders on the downloads workspace.
    cx.update(|cx| {
        shell.update(cx, |s, cx| s.close_settings(cx));
    });
    cx.run_until_parked();
    let renders_after_close = cx.update(|cx| {
        assert!(!shell.read(cx).settings_open);
        shell.read(cx).render_count()
    });

    cx.update(|cx| {
        core.update(cx, |c, cx| {
            c.handle_bridge_event(
                BridgeEvent::Daemon(DaemonEvent::Progress(ProgressFrame {
                    download_id: "dl-live-1".to_string(),
                    status: "downloading".to_string(),
                    downloaded_bytes: 650_000,
                    total_bytes: Some(1_000_000),
                    total_speed_bps: 50_000,
                    eta_seconds: Some(7),
                    segments: Vec::new(),
                    last_error: None,
                    file_missing: false,
                    adaptive_concurrency_cap: None,
                })),
                cx,
            );
        });
    });
    cx.run_until_parked();

    let renders_after_resume = cx.update(|cx| shell.read(cx).render_count());
    assert!(
        renders_after_resume > renders_after_close,
        "ProgressFrame ticks must resume re-rendering once Settings is closed"
    );

    let _ = fs::remove_dir_all(&config_dir);
}

#[gpui_kit::test]
async fn virtualized_download_list_renders_visible_slice_scrolls_and_syncs_row_heights_with_scale(
    cx: &mut TestAppContext,
) {
    let config_dir = isolated_test_dir("virtual-list-scale");
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_rustdownload_theme(gpui_kit::component::ThemeMode::Dark, 1.0, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };
    let (core, _cmd_tx) = spawn_test_core(endpoint, cx);
    let (handle, shell) = open_test_main_window(core.clone(), cx).await;

    let total_rows = 240usize;
    let items: Vec<DownloadItem> = (0..total_rows)
        .map(|ix| {
            let status = match ix % 3 {
                0 => PersistedStatus::Downloading,
                1 => PersistedStatus::Paused,
                _ => PersistedStatus::Completed,
            };
            let filename = if ix == 0 {
                "very-long-release-archive-name-to-verify-truncation-without-horizontal-overflow-000.tar.zst".to_string()
            } else {
                format!("archive-{ix:03}.tar.zst")
            };
            let mut item = sample_download(&format!("dl-{ix:03}"), &filename, status);
            // Newest-first default sort puts dl-000 at index 0 through dl-239 at index 239.
            item.created_at = 1_700_000_000 + (total_rows - ix) as i64;
            item.updated_at = item.created_at;
            item
        })
        .collect();

    cx.update(|cx| {
        core.update(cx, |c, cx| {
            c.handle_bridge_event(BridgeEvent::Daemon(DaemonEvent::DownloadsLoaded(items)), cx);
        });
    });
    cx.run_until_parked();

    // 1. Initial 100% render only builds visible slice (not all 240 rows), preserves stable IDs,
    //    exact row heights, non-overlapping spacing, row buttons, context menu, and double-click.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);

        let expected_h = download_row_height(window.rem_size());
        let (start, end) = shell
            .read(cx)
            .last_rendered_virtual_range()
            .expect("virtual list should record visible range");
        assert_eq!(start, 0);
        assert!(
            end <= 16,
            "virtualized list should render only visible rows at 100%, got {start}..{end}"
        );

        let row0 = window.find("download-row:dl-000");
        let row1 = window.find("download-row:dl-001");
        assert!(row0.visible());
        assert!(row1.visible());
        assert_eq!(row0.bounds().size.height, expected_h);
        assert_eq!(row1.bounds().size.height, expected_h);
        assert!(
            row0.bounds().bottom() < row1.bounds().top(),
            "adjacent rows must be separated by gap without overlapping"
        );
        assert!(
            row0.bounds().right() <= px(1120.0),
            "long filename row must not overflow window width"
        );
        assert!(
            window.try_find("download-row:dl-200").is_none(),
            "offscreen row 200 must not be mounted before scrolling"
        );

        // Verify row button click opens Remove dialog with stable domain ID.
        window.click("row-remove:dl-000", cx);
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        window.close_dialog(cx);
        window.render_frame(cx);

        // Verify right-click opens context menu without panicking or clipping.
        window.right_click("download-row:dl-000", cx);
        window.render_frame(cx);

        // Verify double-click on downloading row opens its progress window.
        window.double_click("download-row:dl-000", cx);
        window.render_frame(cx);
    })
    .expect("verify initial virtualized render and interactions");
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(
            core.read(cx).progress_window_count(),
            1,
            "double-clicking a virtualized downloading row must open its Progress Window"
        );
    });

    // 2. Scroll to row 200 and verify the virtual window shifts cleanly.
    cx.update_window(handle, |_, window, cx| {
        shell
            .read(cx)
            .downloads_scroll_handle()
            .scroll_to_item(200, ScrollStrategy::Top);
        window.render_frame(cx);
        window.render_frame(cx);

        let (start, end) = shell
            .read(cx)
            .last_rendered_virtual_range()
            .expect("virtual list range after scroll");
        assert!(
            start <= 200 && end > 200,
            "scrolled range must include row 200, got {start}..{end}"
        );
        assert!(
            end - start <= 16,
            "scrolled virtual list must still render only visible rows, got {start}..{end}"
        );
        assert!(window.find("download-row:dl-200").visible());
        assert!(window.try_find("download-row:dl-000").is_none());
    })
    .expect("verify scrolling to row 200");

    // 3. Verify row heights stay strictly synchronized across 90% and 140% UI scales.
    let mut heights_by_scale = Vec::new();
    for scale_pct in [90u16, 100, 140] {
        cx.update(|cx| {
            shell.update(cx, |s, cx| s.set_ui_scale_percent(scale_pct, cx));
        });
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            shell
                .read(cx)
                .downloads_scroll_handle()
                .scroll_to_item(200, ScrollStrategy::Top);
            window.render_frame(cx);
            window.render_frame(cx);

            let expected_rem = scaled_rem_size(f32::from(scale_pct) / 100.0);
            assert_eq!(window.rem_size(), expected_rem);
            let expected_h = download_row_height(expected_rem);

            let r200 = window.find("download-row:dl-200");
            let r201 = window.find("download-row:dl-201");
            assert!(r200.visible());
            assert_eq!(r200.bounds().size.height, expected_h);
            assert_eq!(r201.bounds().size.height, expected_h);
            assert!(
                r200.bounds().bottom() < r201.bounds().top(),
                "rows must not overlap at {scale_pct}% scale"
            );
            heights_by_scale.push(expected_h);
        })
        .expect("verify row height sync at scale");
    }

    assert!(
        heights_by_scale[0] < heights_by_scale[1] && heights_by_scale[1] < heights_by_scale[2],
        "row heights must grow strictly with UI scale 90% < 100% < 140%, got {heights_by_scale:?}"
    );

    let _ = fs::remove_dir_all(&config_dir);
}
