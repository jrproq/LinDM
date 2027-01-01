use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{px, size, AppContext, Bounds, TestAppContext, WindowBounds, WindowOptions};
use lindm_client::{DaemonEndpoint, DownloadItem, DownloadView, UiTheme};
use lindm_core::{
    CategoryFolders, DownloadOptions, PersistedStatus, SegmentSnapshot, Settings,
    AUTH_TOKEN_FILENAME, EXTENSION_TOKEN_FILENAME,
};

use crate::bridge::{BridgeEvent, DaemonBridge};
use crate::progress_window::ProgressWindowView;
use crate::theme::apply_lindm_theme;
use crate::AppShell;

fn isolated_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("lindm-gpui-{tag}-{}-{nanos}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn sample_active_download() -> DownloadItem {
    DownloadItem {
        id: "dl-test-1".to_string(),
        url: "https://cdn.example.org/releases/rustdownload-linux-x86_64.tar.gz".to_string(),
        filename: "rustdownload-linux-x86_64.tar.gz".to_string(),
        dest_path: PathBuf::from("/tmp/rustdownload-linux-x86_64.tar.gz"),
        category: None,
        referer: None,
        resumable: true,
        temp_path: None,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_010,
        status: PersistedStatus::Downloading,
        downloaded_bytes: 500_000,
        total_bytes: Some(1_000_000),
        speed_bps: 125_000,
        active_workers: 4,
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
        apply_lindm_theme(gpui_kit::component::ThemeMode::Dark, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };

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
                move |window, cx| {
                    let (bridge, rx) = DaemonBridge::new_inert();
                    cx.new(|cx| AppShell::new(endpoint, bridge, rx, UiTheme::Dark, window, cx))
                },
            )
        })
        .await
        .expect("open main window");

    // Mutate settings away from defaults before testing Reset to Defaults.
    cx.update(|cx| {
        shell.update(cx, |s, cx| {
            let mut custom = Settings::default();
            custom.general.max_connections = 16;
            custom.general.create_category_folders = true;
            custom.general.category_folders.videos.folder = "CustomMovies".to_string();
            s.state.settings = Some(custom);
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
        let reset = shell.read(cx).effective_settings();
        assert_eq!(reset, Settings::default());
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
        apply_lindm_theme(gpui_kit::component::ThemeMode::Dark, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };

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
                move |window, cx| {
                    let (bridge, rx) = DaemonBridge::new_inert();
                    cx.new(|cx| AppShell::new(endpoint, bridge, rx, UiTheme::Dark, window, cx))
                },
            )
        })
        .await
        .expect("open main window");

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
        let cats = &shell.read(cx).effective_settings().general.category_folders;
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
            *shell.read(cx).effective_settings().general.category_folders,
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
        apply_lindm_theme(gpui_kit::component::ThemeMode::Dark, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };

    let (handle, _shell) = cx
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
                move |window, cx| {
                    let (bridge, rx) = DaemonBridge::new_inert();
                    cx.new(|cx| AppShell::new(endpoint, bridge, rx, UiTheme::Dark, window, cx))
                },
            )
        })
        .await
        .expect("open main window");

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
        apply_lindm_theme(gpui_kit::component::ThemeMode::Dark, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };

    let (_main_handle, shell) = cx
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
                move |window, cx| {
                    let (bridge, rx) = DaemonBridge::new_inert();
                    cx.new(|cx| AppShell::new(endpoint, bridge, rx, UiTheme::Dark, window, cx))
                },
            )
        })
        .await
        .expect("open main window");

    let item = sample_active_download();
    let mut view = DownloadView::from_item(item.clone());
    view.eta_seconds = Some(42);
    cx.update(|cx| {
        shell.update(cx, |s, _| {
            s.state.apply_event(BridgeEvent::ItemUpserted(item));
        });
    });

    let shell_weak = shell.downgrade();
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
                    cx.new(|cx| ProgressWindowView::new(view, 8, shell_weak, window, cx))
                },
            )
        })
        .await
        .expect("open progress window");

    cx.update_window(pw_handle, |_, window, cx| {
        window.render_frame(cx);
        // Download tab: footer sits fully inside the 380px minimum window height without clipping.
        let cancel_btn = window.find("pw-cancel-download");
        let close_btn = window.find("pw-close-window");
        let pause_btn = window.find("pw-primary-toggle");
        assert!(cancel_btn.visible());
        assert!(close_btn.visible());
        assert!(pause_btn.visible());
        assert!(cancel_btn.bounds().bottom() <= px(380.0));
        assert!(pause_btn.bounds().right() <= px(560.0));
        // Maximize button must NOT exist in the progress window titlebar.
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
        apply_lindm_theme(gpui_kit::component::ThemeMode::Dark, cx);
    });

    let endpoint = DaemonEndpoint {
        port: 47291,
        config_dir: config_dir.clone(),
        daemon_bin: None,
    };

    let (handle, _shell) = cx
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
                move |window, cx| {
                    let (bridge, rx) = DaemonBridge::new_inert();
                    cx.new(|cx| AppShell::new(endpoint, bridge, rx, UiTheme::Dark, window, cx))
                },
            )
        })
        .await
        .expect("open main window");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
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
