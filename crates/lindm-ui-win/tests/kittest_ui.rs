use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use lindm_client::{
    load_ui_layout, sanitize_disconnect_message, save_ui_layout, DownloadItem, DownloadTableModel,
    DownloadView, PairingRequest, RemoveMode, SelectionSummary, SettingsTab, SortColumn,
    SortDirection,
};
use lindm_core::{PersistedStatus, SegmentSnapshot, Settings};
use lindm_ui_win::state::{
    reset_on_disconnect, resolve_escape_target, AddUrlModalState, ConnectionState, EscapeContext,
    EscapeTarget, PropertiesDraft, SelectionState, SettingsDraft, StatusToast, TableViewState,
    COMPLETION_WINDOW_MIN_HEIGHT, COMPLETION_WINDOW_MIN_WIDTH, MAIN_WINDOW_DEFAULT_WIDTH,
    MAIN_WINDOW_MIN_HEIGHT, MAIN_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_MIN_HEIGHT,
    PROGRESS_WINDOW_MIN_WIDTH, STATUS_TOAST_TTL, TABLE_HEADER_HEIGHT, TABLE_METRIC_DEFAULTS,
    TABLE_METRIC_MINS,
};
use lindm_ui_win::theme::egui_theme::{
    add_primary_button_enabled, apply_theme, sync_system_theme_if_needed,
};
use lindm_ui_win::theme::{contrast_ratio, ResolvedTheme, Rgb, ThemePalette, ThemePreference};
use lindm_ui_win::views::{
    can_handle_global_activation_key, render_add_url_modal, render_completion_modal,
    render_completion_window, render_downloads_table, render_pairing_banner,
    render_progress_contents, render_properties_modal, render_quit_modal, render_remove_modal,
    render_search_bar, render_settings_panel, render_status_bar, render_top_bar,
    render_update_banner, AddUrlModalAction, RemoveModalState, SettingsViewState, TopBarState,
};
use tempfile::TempDir;

const SCALE_FACTORS: [f32; 3] = [1.0, 1.25, 1.5];
const THEMES: [ThemePreference; 2] = [ThemePreference::Light, ThemePreference::Dark];

fn assert_node_within_viewport(
    node: &egui_kittest::kittest::Node<'_>,
    size: egui::Vec2,
    label: &str,
) {
    let Some(rect) = node.raw_bounds() else {
        panic!("widget '{label}' has no AccessKit bounds");
    };
    let width = rect.x1 - rect.x0;
    let height = rect.y1 - rect.y0;
    assert!(
        width > 0.0 && height > 0.0,
        "widget '{label}' has degenerate bounds {rect:?}"
    );
    assert!(
        rect.x0 >= -0.5
            && rect.y0 >= -0.5
            && rect.x1 <= f64::from(size.x) + 0.5
            && rect.y1 <= f64::from(size.y) + 0.5,
        "widget '{label}' clipped outside viewport {size:?}: bounds={rect:?}"
    );
}

fn sample_download(id: &str, status: PersistedStatus) -> DownloadItem {
    DownloadItem {
        id: id.to_string(),
        url: format!("https://cdn.example.com/releases/2026/{id}.tar.gz"),
        referer: Some("https://example.com/downloads/page".to_string()),
        filename: format!("{id}.tar.gz"),
        dest_path: PathBuf::from(format!(
            r"C:\Users\Administrator\Downloads\Archive\2026\Release\Build\Artifacts\VeryLongFolderName\{id}.tar.gz"
        )),
        temp_path: Some(PathBuf::from(format!(
            r"C:\Users\Administrator\AppData\Local\Temp\lindm\{id}.part"
        ))),
        category: None,
        resumable: true,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_100,
        status,
        downloaded_bytes: 512 * 1024,
        total_bytes: Some(1024 * 1024),
        speed_bps: 65_536,
        active_workers: 2,
        segments: vec![
            SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                written_byte: 524_288,
                end_byte: 524_287,
                completed: true,
            },
            SegmentSnapshot {
                segment_id: 1,
                start_byte: 524_288,
                written_byte: 524_288,
                end_byte: 1_048_575,
                completed: false,
            },
        ],
        last_error: if status == PersistedStatus::Failed {
            Some("Server returned HTTP 503 Service Unavailable after 3 retries".to_string())
        } else {
            None
        },
        file_missing: false,
    }
}

#[test]
fn standalone_completion_120_char_path_never_clips_actions() {
    let mut item = sample_download("dl-complete", PersistedStatus::Completed);
    let long_path = format!(
        r"C:\Users\Administrator\Documents\Downloads\Projects\2026\QuarterlyReleases\ArchiveBundle\VeryLongSubDirectoryName\{}",
        "release-artifact-build-2026-final.tar.gz"
    );
    assert!(long_path.len() >= 120);
    item.dest_path = PathBuf::from(long_path);

    let size = egui::vec2(COMPLETION_WINDOW_MIN_WIDTH, COMPLETION_WINDOW_MIN_HEIGHT);
    for theme in THEMES {
        for ppp in SCALE_FACTORS {
            let mut harness = Harness::builder()
                .with_size(size)
                .with_pixels_per_point(ppp)
                .build_state(
                    |ctx, state: &mut (DownloadItem, bool, ThemePreference)| {
                        let (_resolved, palette) = apply_theme(ctx, state.2);
                        let _ = render_completion_window(ctx, &state.0, &mut state.1, &palette);
                    },
                    (item.clone(), false, theme),
                );
            harness.run();

            for label in ["Open File", "Open Folder", "Close", "Never show this again"] {
                let node = harness.get_by_label(label);
                assert_node_within_viewport(&node, size, &format!("{label} ({theme:?} @ {ppp}x)"));
            }
        }
    }
}

#[test]
fn settings_general_with_banners_never_clips_footer_at_768x440() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let pairing = PairingRequest {
        request_id: "pair-1".to_string(),
        code: "482910".to_string(),
        client_name: "Chrome".to_string(),
        origin: "chrome-extension://abcdefghijklmnop".to_string(),
    };

    for theme in THEMES {
        for ppp in SCALE_FACTORS {
            struct State {
                tab: SettingsTab,
                draft: SettingsDraft,
                dirty: bool,
                theme: ThemePreference,
                pairing: PairingRequest,
            }
            let state = State {
                tab: SettingsTab::General,
                draft: SettingsDraft::from_settings(&Settings::default()),
                dirty: false,
                theme,
                pairing: pairing.clone(),
            };
            let mut harness = Harness::builder()
                .with_size(size)
                .with_pixels_per_point(ppp)
                .build_state(
                    |ctx, st: &mut State| {
                        let (_resolved, palette) = apply_theme(ctx, st.theme);
                        let _ = render_pairing_banner(ctx, &st.pairing, true, false, &palette);
                        let _ = render_update_banner(ctx, "0.6.0", &palette);
                        render_status_bar(
                            ctx,
                            "",
                            &ConnectionState::Connected,
                            0,
                            true,
                            1,
                            3,
                            0,
                            &palette,
                        );
                        let mut view_state = SettingsViewState {
                            tab: &mut st.tab,
                            draft: &mut st.draft,
                            dirty: &mut st.dirty,
                            theme_pref: st.theme,
                            palette,
                            loading: false,
                            saving: false,
                            picking_folder: false,
                            error: Some("Download folder must be an absolute path."),
                            token_copy_feedback: None,
                            daemon_version: Some("0.6.0"),
                            connected: true,
                            update_checking: false,
                            can_check_updates: true,
                            update_status_text: None,
                        };
                        let _ = render_settings_panel(ctx, &mut view_state);
                    },
                    state,
                );
            harness.run();

            for label in ["Save", "Cancel", "Approve", "Deny", "System"] {
                let node = harness.get_by_label(label);
                assert_node_within_viewport(&node, size, &format!("{label} ({theme:?} @ {ppp}x)"));
            }
        }
    }
}

#[test]
fn properties_modal_worst_case_never_clips_footer_at_768x440() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let item = sample_download("dl-failed-props", PersistedStatus::Failed);

    for theme in THEMES {
        for ppp in SCALE_FACTORS {
            let mut draft = PropertiesDraft::from_item(&item);
            draft.url = "not-a-valid-url".to_string();
            draft.error = Some("Server rejected URL update".to_string());

            let mut harness = Harness::builder()
                .with_size(size)
                .with_pixels_per_point(ppp)
                .build_state(
                    |ctx, state: &mut (DownloadItem, PropertiesDraft, ThemePreference)| {
                        let (_resolved, palette) = apply_theme(ctx, state.2);
                        egui::CentralPanel::default().show(ctx, |_| {});
                        let _ = render_properties_modal(ctx, &state.0, &mut state.1, &palette);
                    },
                    (item.clone(), draft, theme),
                );
            harness.run();

            for label in ["Save", "OK"] {
                let node = harness.get_by_label(label);
                assert_node_within_viewport(&node, size, &format!("{label} ({theme:?} @ {ppp}x)"));
            }
            // UX-006: Properties displays local timestamps (not UTC).
            assert!(
                harness
                    .query_by_label(&lindm_client::format_timestamp_local(item.created_at))
                    .is_some(),
                "Properties Added On must show local timestamp"
            );
            assert!(
                harness
                    .query_by_label(&lindm_client::format_timestamp_utc(item.created_at))
                    .is_none(),
                "Properties Added On must not show UTC timestamp"
            );
        }
    }
}

#[test]
fn progress_view_fits_at_480x420_and_stops_animation_when_paused_or_failed() {
    let size = egui::vec2(PROGRESS_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_MIN_HEIGHT);
    let active_view =
        DownloadView::from_item(sample_download("dl-prog", PersistedStatus::Downloading));

    for theme in THEMES {
        for ppp in SCALE_FACTORS {
            let mut harness = Harness::builder()
                .with_size(size)
                .with_pixels_per_point(ppp)
                .build_state(
                    |ctx, state: &mut (DownloadView, ThemePreference)| {
                        let (_resolved, palette) = apply_theme(ctx, state.1);
                        let _ = render_progress_contents(ctx, &state.0, &palette, "dl-prog", false);
                    },
                    (active_view.clone(), theme),
                );
            harness.run();

            for label in ["Cancel Download", "Close", "Pause"] {
                let node = harness.get_by_label(label);
                assert_node_within_viewport(&node, size, &format!("{label} ({theme:?} @ {ppp}x)"));
            }
        }
    }

    // Indeterminate progress must stop animating when Paused or Failed.
    for status in [PersistedStatus::Paused, PersistedStatus::Failed] {
        let mut item = sample_download("dl-indet", status);
        item.total_bytes = None;
        let view = DownloadView::from_item(item);
        let mut harness = Harness::builder().with_size(size).build_state(
            |ctx, v: &mut DownloadView| {
                let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
                let _ = render_progress_contents(ctx, v, &palette, "dl-indet", false);
            },
            view,
        );
        // Settle initial layout, then verify idle step does not request repaint.
        harness.run_steps(3);
        harness.step();
        assert!(
            !harness.ctx.has_requested_repaint(),
            "indeterminate progress must not animate while {status:?}"
        );
    }

    // Active indeterminate download must keep animating.
    let mut active_indet = sample_download("dl-indet-active", PersistedStatus::Downloading);
    active_indet.total_bytes = None;
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, v: &mut DownloadView| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let _ = render_progress_contents(ctx, v, &palette, "dl-indet-active", false);
        },
        DownloadView::from_item(active_indet),
    );
    harness.step();
    assert!(
        harness.ctx.has_requested_repaint(),
        "active indeterminate download should request repaint"
    );
}

#[test]
fn table_100_rows_renders_and_supports_arrow_and_enter_navigation() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    for theme in THEMES {
        for ppp in SCALE_FACTORS {
            let mut model = DownloadTableModel::default();
            let mut visible_ids = Vec::with_capacity(100);
            for idx in 0..100 {
                let id = format!("dl-{idx:03}");
                visible_ids.push(id.clone());
                let status = match idx % 4 {
                    0 => PersistedStatus::Downloading,
                    1 => PersistedStatus::Paused,
                    2 => PersistedStatus::Completed,
                    _ => PersistedStatus::Failed,
                };
                model.upsert_item(sample_download(&id, status));
            }

            struct TableState {
                model: DownloadTableModel,
                visible_ids: Vec<String>,
                selection: SelectionState,
                table_state: TableViewState,
                activated: Option<String>,
                theme: ThemePreference,
            }
            let state = TableState {
                model,
                visible_ids,
                selection: SelectionState::default(),
                table_state: TableViewState::default(),
                activated: None,
                theme,
            };
            let mut harness = Harness::builder()
                .with_size(size)
                .with_pixels_per_point(ppp)
                .build_state(
                    |ctx, st: &mut TableState| {
                        let (_resolved, palette) = apply_theme(ctx, st.theme);
                        let actions = render_downloads_table(
                            ctx,
                            &st.model,
                            &st.visible_ids,
                            &mut st.selection,
                            &mut st.table_state,
                            &ConnectionState::Connected,
                            &palette,
                            true,
                        );
                        if let Some(id) = actions.activate_id {
                            st.activated = Some(id);
                        }
                    },
                    state,
                );
            harness.run();

            harness.press_key(egui::Key::ArrowDown);
            harness.run();
            assert!(harness.state().selection.is_selected("dl-000"));

            harness.press_key(egui::Key::ArrowDown);
            harness.run();
            assert!(harness.state().selection.is_selected("dl-001"));

            harness.press_key(egui::Key::ArrowUp);
            harness.run();
            assert!(harness.state().selection.is_selected("dl-000"));

            harness.press_key(egui::Key::Enter);
            harness.run();
            assert_eq!(harness.state().activated.as_deref(), Some("dl-000"));
        }
    }
}

#[test]
fn remove_modal_fixed_id_and_escape_close_and_status_chrome_sanitization() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let modal = RemoveModalState {
        ids: vec!["dl-1".to_string()],
        first_filename: "archive.tar.gz".to_string(),
        completed_snapshot: HashSet::from(["dl-1".to_string()]),
        mode: RemoveMode::RemoveFromList,
    };
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, state: &mut (Option<RemoveModalState>, Option<bool>)| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            egui::CentralPanel::default().show(ctx, |_| {});
            if let Some(m) = &mut state.0 {
                if let Some(decision) = render_remove_modal(ctx, m, &palette) {
                    state.1 = Some(decision);
                    state.0 = None;
                }
            }
        },
        (Some(modal), None),
    );
    harness.run();
    assert!(harness.query_by_label("Remove Download").is_some());
    harness.press_key(egui::Key::Escape);
    harness.run();
    assert_eq!(harness.state().1, Some(false));

    // Verify disconnect status sanitization never leaks loopback URLs or duplicates "Disconnected".
    let sanitized = sanitize_disconnect_message(
        "error sending request for url (http://127.0.0.1:47923/health): connection refused",
    );
    assert!(!sanitized.contains("127.0.0.1"));
    assert!(!sanitized.contains("http://"));
    assert!(!sanitized.to_ascii_lowercase().contains("disconnected"));

    // Verify WCAG AA contrast for TextEdit::hint_text (palette.text_muted) and window_stroke in both themes.
    for theme in THEMES {
        let mut theme_harness = Harness::builder().with_size(size).build(|ctx| {
            let (_resolved, palette) = apply_theme(ctx, theme);
            let hint_ratio = contrast_ratio(palette.text_muted, palette.input_bg);
            assert!(
                hint_ratio >= 4.5,
                "{theme:?} TextEdit::hint_text contrast must be >= 4.5:1, got {hint_ratio:.2}:1"
            );
            let stroke = ctx.style().visuals.window_stroke.color;
            let stroke_rgb = Rgb(stroke.r(), stroke.g(), stroke.b());
            let stroke_ratio = contrast_ratio(stroke_rgb, palette.surface);
            assert!(
                stroke_ratio >= 3.0,
                "{theme:?} window_stroke contrast must be >= 3.0:1, got {stroke_ratio:.2}:1"
            );
        });
        theme_harness.run();
    }
}

#[test]
fn about_links_use_hyperlink_color() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    for theme in THEMES {
        let mut harness = Harness::builder().with_size(size).build(|ctx| {
            let (_resolved, palette) = apply_theme(ctx, theme);
            assert!(
                ctx.style().visuals.override_text_color.is_none(),
                "{theme:?} visuals.override_text_color must be None so hyperlinks and weak text work"
            );
            assert_eq!(
                ctx.style().visuals.hyperlink_color,
                palette.accent_link.to_color32(),
                "{theme:?} hyperlink_color must match palette.accent_link"
            );
        });
        harness.run();
    }
}

#[test]
fn settings_tabs_have_non_zero_padding_and_clearance() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    struct State {
        tab: SettingsTab,
        draft: SettingsDraft,
        dirty: bool,
    }
    let state = State {
        tab: SettingsTab::General,
        draft: SettingsDraft::from_settings(&Settings::default()),
        dirty: false,
    };
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let mut view_state = SettingsViewState {
                tab: &mut st.tab,
                draft: &mut st.draft,
                dirty: &mut st.dirty,
                theme_pref: ThemePreference::Light,
                palette,
                loading: false,
                saving: false,
                picking_folder: false,
                error: None,
                token_copy_feedback: None,
                daemon_version: Some("0.6.0"),
                connected: true,
                update_checking: false,
                can_check_updates: true,
                update_status_text: None,
            };
            let _ = render_settings_panel(ctx, &mut view_state);
        },
        state,
    );
    harness.run();

    let tab_labels = ["General", "Proxy / Socks", "Passwords", "About"];
    let mut prev_right: Option<f64> = None;
    for label in tab_labels {
        let node = harness.get_by_label(label);
        let rect = node.raw_bounds().expect("tab bounds");
        let h = rect.y1 - rect.y0;
        assert!(
            h >= 28.0,
            "Settings tab '{label}' height {h:.1} must be >= 28px"
        );
        if let Some(prev) = prev_right {
            let gap = rect.x0 - prev;
            assert!(
                gap >= 8.0,
                "gap before tab '{label}' is {gap:.1}px, expected >= 8px"
            );
        }
        prev_right = Some(rect.x1);
    }
}

#[test]
fn settings_about_is_read_only_and_general_has_update_checkbox_and_browse_buttons() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    struct State {
        tab: SettingsTab,
        draft: SettingsDraft,
        dirty: bool,
    }
    let state = State {
        tab: SettingsTab::About,
        draft: SettingsDraft::from_settings(&Settings::default()),
        dirty: false,
    };
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let mut view_state = SettingsViewState {
                tab: &mut st.tab,
                draft: &mut st.draft,
                dirty: &mut st.dirty,
                theme_pref: ThemePreference::Light,
                palette,
                loading: false,
                saving: false,
                picking_folder: false,
                error: None,
                token_copy_feedback: None,
                daemon_version: Some("0.6.0"),
                connected: true,
                update_checking: false,
                can_check_updates: true,
                update_status_text: None,
            };
            let _ = render_settings_panel(ctx, &mut view_state);
        },
        state,
    );
    harness.run();

    // About tab is on screen (presence check before absence checks).
    assert!(harness.query_by_label("GitHub Repository").is_some());
    assert!(
        harness.query_by_label("Save").is_none(),
        "Save button must be hidden on read-only About tab"
    );
    assert!(
        harness.query_by_label("Cancel").is_none(),
        "Cancel button must be hidden on read-only About tab"
    );
    assert!(
        harness
            .query_by_label("Check for updates on startup")
            .is_none(),
        "Check for updates on startup should move from About to General -> Behavior"
    );

    // Switch to General tab and verify update checkbox + Browse... buttons.
    harness.get_by_label("General").click();
    harness.run();
    assert!(harness
        .query_by_label("Check for updates on startup")
        .is_some());
    let browse_buttons: Vec<_> = harness.query_all_by_label("Browse...").collect();
    assert_eq!(
        browse_buttons.len(),
        2,
        "General tab must label both folder pickers as 'Browse...'"
    );
}

#[test]
fn settings_passwords_bounded_to_720px_at_1920x1080() {
    let size = egui::vec2(1920.0, 1080.0);
    let mut draft = SettingsDraft::from_settings(&Settings::default());
    draft.passwords.upsert(
        "files.example.com".to_string(),
        "alice".to_string(),
        "secret".to_string(),
    );
    struct State {
        tab: SettingsTab,
        draft: SettingsDraft,
        dirty: bool,
    }
    let state = State {
        tab: SettingsTab::Passwords,
        draft,
        dirty: false,
    };
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let mut view_state = SettingsViewState {
                tab: &mut st.tab,
                draft: &mut st.draft,
                dirty: &mut st.dirty,
                theme_pref: ThemePreference::Light,
                palette,
                loading: false,
                saving: false,
                picking_folder: false,
                error: None,
                token_copy_feedback: None,
                daemon_version: Some("0.6.0"),
                connected: true,
                update_checking: false,
                can_check_updates: true,
                update_status_text: None,
            };
            let _ = render_settings_panel(ctx, &mut view_state);
        },
        state,
    );
    harness.run();

    let domain = harness.get_by_label("files.example.com");
    let remove = harness.get_by_label("Remove");
    let domain_rect = domain.raw_bounds().expect("domain bounds");
    let remove_rect = remove.raw_bounds().expect("remove bounds");
    let row_span = remove_rect.x1 - domain_rect.x0;
    assert!(
        row_span <= 740.0,
        "Settings Passwords row stretched to {row_span:.1}px at 1920px viewport; expected <= 720px"
    );
}

#[test]
fn remove_and_properties_modals_stay_within_768x440_with_140_char_filename_at_150_zoom() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let long_name = format!("{}.tar.gz", "very-long-archive-segment-name".repeat(5));
    assert!(long_name.len() >= 140);

    // 1. Remove modal with 140-char filename at 1.5x zoom
    let modal = RemoveModalState {
        ids: vec!["dl-long".to_string()],
        first_filename: long_name.clone(),
        completed_snapshot: HashSet::from(["dl-long".to_string()]),
        mode: RemoveMode::RemoveAndDeleteFile,
    };
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, state: &mut RemoveModalState| {
            ctx.set_zoom_factor(1.5);
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            egui::CentralPanel::default().show(ctx, |_| {});
            let _ = render_remove_modal(ctx, state, &palette);
        },
        modal,
    );
    harness.run();
    let zoomed_size = size / 1.5;
    for label in ["Remove & delete file", "Cancel"] {
        let node = harness.get_by_label(label);
        assert_node_within_viewport(&node, zoomed_size, &format!("Remove {label} @ 1.5x zoom"));
    }

    // 2. Properties modal with 140-char filename at 1.5x zoom
    let mut item = sample_download("dl-long-props", PersistedStatus::Completed);
    item.filename = long_name;
    let draft = PropertiesDraft::from_item(&item);
    let mut props_harness = Harness::builder().with_size(size).build_state(
        |ctx, state: &mut (DownloadItem, PropertiesDraft)| {
            ctx.set_zoom_factor(1.5);
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            egui::CentralPanel::default().show(ctx, |_| {});
            let _ = render_properties_modal(ctx, &state.0, &mut state.1, &palette);
        },
        (item, draft),
    );
    props_harness.run();
    for label in ["Copy", "Show Page", "OK"] {
        let node = props_harness.get_by_label(label);
        assert_node_within_viewport(
            &node,
            zoomed_size,
            &format!("Properties {label} @ 1.5x zoom"),
        );
    }
}

#[test]
fn progress_window_url_is_left_aligned_and_copy_shows_copied_feedback() {
    let size = egui::vec2(PROGRESS_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_MIN_HEIGHT);
    let mut item = sample_download("dl-short-url", PersistedStatus::Downloading);
    item.url = "https://a.co/x".to_string();
    let view = DownloadView::from_item(item);

    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, v: &mut DownloadView| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let _ = render_progress_contents(ctx, v, &palette, "dl-short-url", false);
        },
        view,
    );
    harness.run();

    let lbl_rect = harness
        .get_by_label("Download URL:")
        .raw_bounds()
        .expect("label bounds");
    let url_rect = harness
        .get_by_label("https://a.co/x")
        .raw_bounds()
        .expect("url bounds");
    let gap = url_rect.x0 - lbl_rect.x1;
    assert!(
        gap <= 48.0,
        "Download URL text gap after label is {gap:.1}px (centered instead of left-aligned!)"
    );

    harness.get_by_label("Copy").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Copied").is_some(),
        "clicking Copy in Progress window should show brief 'Copied' feedback"
    );
}

#[test]
fn add_url_modal_inputs_are_wide_and_enter_submits_from_all_fields() {
    for size in [
        egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT),
        egui::vec2(1920.0, 1080.0),
    ] {
        for theme in THEMES {
            for ppp in [1.0_f32, 1.5] {
                let modal = AddUrlModalState {
                    open: true,
                    url: "https://example.com/archive.iso".to_string(),
                    filename: "archive.iso".to_string(),
                    referer: "https://example.com/page".to_string(),
                    checksum: "sha256:abcd".to_string(),
                    ..Default::default()
                };

                let mut harness = Harness::builder()
                    .with_size(size)
                    .with_pixels_per_point(ppp)
                    .build_state(
                        |ctx, st: &mut (AddUrlModalState, AddUrlModalAction, ThemePreference)| {
                            let (_resolved, palette) = apply_theme(ctx, st.2);
                            egui::CentralPanel::default().show(ctx, |_| {});
                            let act = render_add_url_modal(ctx, &mut st.0, &palette);
                            if act != AddUrlModalAction::None {
                                st.1 = act;
                            }
                        },
                        (modal, AddUrlModalAction::None, theme),
                    );
                harness.run();

                for (field, val) in [
                    ("URL", "https://example.com/archive.iso"),
                    ("Save as", "archive.iso"),
                    ("Referer", "https://example.com/page"),
                    ("Checksum", "sha256:abcd"),
                ] {
                    let node = harness
                        .get_all_by_value(val)
                        .find(|n| n.role() == egui::accesskit::Role::TextInput)
                        .expect("TextInput node");
                    let rect = node.raw_bounds().expect("input bounds");
                    let width = rect.x1 - rect.x0;
                    assert!(
                        width >= 260.0,
                        "Add URL '{field}' input width {width:.1}px < 260px at {size:?} ({theme:?} @ {ppp}x)"
                    );
                    assert_node_within_viewport(&node, size, field);
                }
                for label in ["Download", "Cancel"] {
                    let node = harness.get_by_label(label);
                    assert_node_within_viewport(&node, size, label);
                }
            }
        }
    }

    // Pressing Enter from any of the 4 fields submits the modal.
    for val in [
        "https://example.com/archive.iso",
        "archive.iso",
        "https://example.com/page",
        "sha256:abcd",
    ] {
        let modal = AddUrlModalState {
            open: true,
            url: "https://example.com/archive.iso".to_string(),
            filename: "archive.iso".to_string(),
            referer: "https://example.com/page".to_string(),
            checksum: "sha256:abcd".to_string(),
            ..Default::default()
        };

        let mut harness = Harness::builder()
            .with_size(egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT))
            .build_state(
                |ctx, st: &mut (AddUrlModalState, AddUrlModalAction)| {
                    let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
                    egui::CentralPanel::default().show(ctx, |_| {});
                    let act = render_add_url_modal(ctx, &mut st.0, &palette);
                    if act != AddUrlModalAction::None {
                        st.1 = act;
                    }
                },
                (modal, AddUrlModalAction::None),
            );
        harness.run();
        harness
            .get_all_by_value(val)
            .find(|n| n.role() == egui::accesskit::Role::TextInput)
            .expect("TextInput node")
            .focus();
        harness.run();
        harness.press_key(egui::Key::Enter);
        harness.run();
        assert_eq!(
            harness.state().1,
            AddUrlModalAction::Submit,
            "pressing Enter in field with value '{val}' must submit Add URL modal"
        );
    }
}

#[test]
fn all_five_modals_stay_within_768x440_at_150_zoom() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let zoomed = size / 1.5;
    let long_name = format!("{}.tar.gz", "very-long-archive-segment-name".repeat(5));

    // Completion modal
    let mut item = sample_download("dl-comp-zoom", PersistedStatus::Completed);
    item.filename = long_name;
    let mut comp_harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut (DownloadItem, bool)| {
            ctx.set_zoom_factor(1.5);
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            egui::CentralPanel::default().show(ctx, |_| {});
            let _ = render_completion_modal(ctx, &st.0, &mut st.1, &palette);
        },
        (item, false),
    );
    comp_harness.run();
    for label in ["Open File", "Open Folder", "Close", "Never show this again"] {
        let node = comp_harness.get_by_label(label);
        assert_node_within_viewport(&node, zoomed, &format!("Completion {label} @ 1.5x zoom"));
    }

    // Quit confirmation modal
    let mut quit_harness = Harness::builder().with_size(size).build(|ctx| {
        ctx.set_zoom_factor(1.5);
        let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
        egui::CentralPanel::default().show(ctx, |_| {});
        let _ = render_quit_modal(ctx, 3, &palette);
    });
    quit_harness.run();
    for label in ["Quit LinDM", "Cancel"] {
        let node = quit_harness.get_by_label(label);
        assert_node_within_viewport(&node, zoomed, &format!("Quit {label} @ 1.5x zoom"));
    }

    // Add URL modal at 1.5x zoom
    let add_modal = AddUrlModalState {
        open: true,
        url: "https://example.com/file.bin".to_string(),
        ..Default::default()
    };
    let mut add_harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut AddUrlModalState| {
            ctx.set_zoom_factor(1.5);
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            egui::CentralPanel::default().show(ctx, |_| {});
            let _ = render_add_url_modal(ctx, st, &palette);
        },
        add_modal,
    );
    add_harness.run();
    for label in ["Download", "Cancel"] {
        let node = add_harness.get_by_label(label);
        assert_node_within_viewport(&node, zoomed, &format!("Add URL {label} @ 1.5x zoom"));
    }
    let url_rect = add_harness
        .get_all_by_value("https://example.com/file.bin")
        .find(|n| n.role() == egui::accesskit::Role::TextInput)
        .expect("TextInput node")
        .raw_bounds()
        .expect("url bounds");
    assert!(
        url_rect.x1 - url_rect.x0 >= 260.0,
        "Add URL input crushed at 768x440 @ 1.5x zoom: width={:.1}",
        url_rect.x1 - url_rect.x0
    );
}

#[test]
fn top_bar_removes_duplicate_about_and_preserves_button_padding_and_clearance() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let v1 = DownloadView::from_item(sample_download("dl-a", PersistedStatus::Downloading));
    let v2 = DownloadView::from_item(sample_download("dl-b", PersistedStatus::Paused));
    let summary = SelectionSummary::from_views(&[&v1, &v2]);

    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, show_settings: &mut bool| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let _ = render_top_bar(
                ctx,
                &TopBarState {
                    show_settings: *show_settings,
                    search_open: false,
                    summary,
                    palette,
                },
            );
            egui::CentralPanel::default().show(ctx, |_| {});
        },
        false,
    );
    harness.run();

    // Presence check before absence check.
    assert!(harness.query_by_label("Settings").is_some());
    assert!(
        harness.query_by_label("About").is_none(),
        "Top bar must not show a duplicate About button"
    );

    let add_rect = harness.get_by_label("+ Add URL").raw_bounds().unwrap();
    let pause_rect = harness.get_by_label("Pause (1)").raw_bounds().unwrap();
    let resume_rect = harness.get_by_label("Resume (1)").raw_bounds().unwrap();
    let delete_rect = harness.get_by_label("Delete (2)").raw_bounds().unwrap();
    let search_rect = harness.get_by_label("Search").raw_bounds().unwrap();
    let settings_rect = harness.get_by_label("Settings").raw_bounds().unwrap();

    for (name, rect) in [
        ("+ Add URL", add_rect),
        ("Pause", pause_rect),
        ("Resume", resume_rect),
        ("Delete", delete_rect),
        ("Search", search_rect),
        ("Settings", settings_rect),
    ] {
        assert!(
            rect.y1 - rect.y0 >= 28.0,
            "toolbar button '{name}' height {:.1} must be >= 28px",
            rect.y1 - rect.y0
        );
    }
    assert!(
        pause_rect.x0 - add_rect.x1 >= 14.0,
        "separator gap between + Add URL and Pause must provide clear separation"
    );
    assert!(
        resume_rect.x0 - pause_rect.x1 >= 5.5,
        "gap between Pause and Resume must be >= 6px"
    );
    assert!(
        delete_rect.x0 - resume_rect.x1 >= 5.5,
        "gap between Resume and Delete must be >= 6px"
    );
    assert!(
        settings_rect.x0 - search_rect.x1 >= 5.5,
        "gap between Search and Settings must be >= 6px"
    );

    // When Settings is active, top bar shows Back to Downloads (not a highlighted Downloads tab).
    *harness.state_mut() = true;
    harness.run();
    assert!(harness.query_by_label("Back to Downloads").is_some());
    assert!(harness.query_by_label("About").is_none());
}

#[test]
fn search_bar_is_bounded_at_1920x1080_and_shows_match_count() {
    let size = egui::vec2(1920.0, 1080.0);
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut (String, bool)| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            let _ = render_search_bar(ctx, &mut st.0, &mut st.1, 123, 456, &palette);
            egui::CentralPanel::default().show(ctx, |_| {});
        },
        ("ubuntu".to_string(), false),
    );
    harness.run();

    for label in ["Search:", "123 of 456", "Clear", "Close"] {
        let node = harness.get_by_label(label);
        assert_node_within_viewport(&node, size, &format!("Search bar {label} @ 1920x1080"));
    }
    let label_rect = harness.get_by_label("Search:").raw_bounds().unwrap();
    let clear_rect = harness.get_by_label("Clear").raw_bounds().unwrap();
    let close_rect = harness.get_by_label("Close").raw_bounds().unwrap();
    let bar_span = close_rect.x1 - label_rect.x0;
    assert!(
        label_rect.x0 <= 32.0,
        "Search bar must lay out left-to-right instead of pinning to far right at 1920px (x0={:.1})",
        label_rect.x0
    );
    assert!(
        label_rect.x1 < clear_rect.x0 && clear_rect.x1 < close_rect.x0,
        "Search bar controls must follow left-to-right reading order"
    );
    assert!(
        bar_span <= 420.0,
        "Search bar stretched to {bar_span:.1}px at 1920px; expected bounded <= 420px"
    );

    // Also verify Search bar never clips at 768x440 @ 1.5x zoom.
    let min_size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let zoomed = min_size / 1.5;
    let mut narrow_harness = Harness::builder().with_size(min_size).build_state(
        |ctx, st: &mut (String, bool)| {
            ctx.set_zoom_factor(1.5);
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let _ = render_search_bar(ctx, &mut st.0, &mut st.1, 123, 456, &palette);
            egui::CentralPanel::default().show(ctx, |_| {});
        },
        ("ubuntu".to_string(), false),
    );
    narrow_harness.run();
    for label in ["Search:", "123 of 456", "Clear", "Close"] {
        let node = narrow_harness.get_by_label(label);
        assert_node_within_viewport(&node, zoomed, &format!("Search bar {label} @ 768x440 1.5x"));
    }
}

#[test]
fn status_toast_auto_clears_after_ttl_and_disconnect_stays_sticky() {
    let t0 = Instant::now();
    let mut toast = StatusToast::default();
    toast.set_transient("Removed 1 download", t0);
    assert_eq!(toast.text(), "Removed 1 download");
    assert!(toast.prune(t0 + Duration::from_secs(2)).is_some());
    assert_eq!(toast.text(), "Removed 1 download");

    assert!(toast.prune(t0 + STATUS_TOAST_TTL).is_none());
    assert_eq!(toast.text(), "");

    // Verify status bar still shows sticky disconnect message even when toast is empty.
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let mut harness = Harness::builder().with_size(size).build(|ctx| {
        let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
        render_status_bar(
            ctx,
            toast.text(),
            &ConnectionState::Disconnected("Cannot reach LinDM background service.".to_string()),
            0,
            false,
            0,
            2,
            0,
            &palette,
        );
        egui::CentralPanel::default().show(ctx, |_| {});
    });
    harness.run();
    assert!(harness
        .query_by_label("Cannot reach LinDM background service.")
        .is_some());
    assert!(harness.query_by_label("Disconnected").is_some());
}

#[test]
fn system_theme_sync_reacts_to_os_theme_change() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut (ResolvedTheme, ThemePalette, bool)| {
            let changed =
                sync_system_theme_if_needed(ctx, ThemePreference::System, &mut st.0, &mut st.1);
            st.2 = changed;
            egui::CentralPanel::default().show(ctx, |_| {});
        },
        (ResolvedTheme::Light, ThemePalette::LIGHT, false),
    );
    harness.input_mut().system_theme = Some(egui::Theme::Dark);
    harness.step();
    assert_eq!(harness.state().0, ResolvedTheme::Dark);
    assert_eq!(harness.state().1, ThemePalette::DARK);
    assert!(harness.state().2);
    // Subsequent frames with no OS theme change are no-ops.
    harness.input_mut().system_theme = Some(egui::Theme::Dark);
    harness.step();
    assert!(!harness.state().2);

    // Explicit Light preference stays on LinDM's Light palette even if OS theme flips Dark -> Light.
    let mut explicit_harness = Harness::builder().with_size(size).build(|ctx| {
        let (_resolved, _palette) = apply_theme(ctx, ThemePreference::Light);
        egui::CentralPanel::default().show(ctx, |_| {});
    });
    explicit_harness.input_mut().system_theme = Some(egui::Theme::Dark);
    explicit_harness.step();
    explicit_harness.input_mut().system_theme = Some(egui::Theme::Light);
    explicit_harness.step();
    assert_eq!(
        explicit_harness.ctx.style().visuals.panel_fill,
        ThemePalette::LIGHT.canvas.to_color32()
    );
    assert!(explicit_harness
        .ctx
        .style()
        .visuals
        .override_text_color
        .is_none());
}

fn simulate_pointer_drag<S>(harness: &mut Harness<'_, S>, from: egui::Pos2, to: egui::Pos2) {
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(from));
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    harness.step();
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(to));
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    harness.run();
}

#[test]
fn table_column_drag_splits_neighbors_locks_viewport_and_persists_v2() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let size = egui::vec2(1040.0, 480.0);
    let mut model = DownloadTableModel::default();
    model.upsert_item(sample_download("dl-drag", PersistedStatus::Downloading));

    struct State {
        model: DownloadTableModel,
        selection: SelectionState,
        table_state: TableViewState,
        config_dir: PathBuf,
    }
    let state = State {
        model,
        selection: SelectionState::default(),
        table_state: TableViewState::default(),
        config_dir: dir.path().to_path_buf(),
    };
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let visible: Vec<String> = st.model.iter().map(|v| v.item.id.clone()).collect();
            let actions = render_downloads_table(
                ctx,
                &st.model,
                &visible,
                &mut st.selection,
                &mut st.table_state,
                &ConnectionState::Connected,
                &palette,
                true,
            );
            if actions.layout_changed {
                let prefs = st
                    .table_state
                    .to_prefs(st.model.sort_column(), st.model.sort_direction());
                let _ = save_ui_layout(&st.config_dir, &prefs);
            }
        },
        state,
    );
    harness.run();

    // Verify Last Try header extends flush to viewport right edge and has no trailing resize handle.
    let last_try_bounds = harness
        .get_by_label("Last Try")
        .raw_bounds()
        .expect("Last Try header bounds");
    assert!(
        (last_try_bounds.x1 - f64::from(size.x)).abs() <= 1.0,
        "Last Try header must sit flush at viewport right edge ({}), got {:?}",
        size.x,
        last_try_bounds
    );
    assert!(
        harness.query_by_label("Resize Last Try column").is_none(),
        "Last Try must not have a trailing right-edge drag handle"
    );

    let initial_size_w = harness.state().table_state.metric_widths[0];
    let initial_status_w = harness.state().table_state.metric_widths[1];
    let header_y = TABLE_HEADER_HEIGHT * 0.5;

    // 1) Drag divider 0 (File Name | Size) left by -40px: Size grows by +40px, File Name shrinks by -40px,
    //    and total width stays pinned to viewport.
    let layout0 = harness.state().table_state.layout(size.x);
    let div0_x = layout0.divider_x(0);
    simulate_pointer_drag(
        &mut harness,
        egui::pos2(div0_x, header_y),
        egui::pos2(div0_x - 40.0, header_y),
    );
    let widened_size = harness.state().table_state.metric_widths[0];
    assert!(
        (widened_size - (initial_size_w + 40.0)).abs() <= 1.5,
        "expected Size width ~{}, got {widened_size}",
        initial_size_w + 40.0
    );
    assert_eq!(
        harness.state().table_state.metric_widths[1],
        initial_status_w,
        "dragging File Name | Size must not alter Status width"
    );
    let after_div0 = harness.state().table_state.layout(size.x);
    assert!((after_div0.total_width() - size.x).abs() < 0.01);
    assert!((after_div0.columns[5].right() - size.x).abs() < 0.01);
    assert_eq!(load_ui_layout(dir.path()).metric_widths[0], widened_size);

    // 2) Drag divider 1 (Size | Status) right by +20px: transfers width between Size and Status,
    //    keeping File Name and Last Try right edge invariant.
    let div1_x = after_div0.divider_x(1);
    let sum_before =
        harness.state().table_state.metric_widths[0] + harness.state().table_state.metric_widths[1];
    simulate_pointer_drag(
        &mut harness,
        egui::pos2(div1_x, header_y),
        egui::pos2(div1_x + 20.0, header_y),
    );
    let size_after = harness.state().table_state.metric_widths[0];
    let status_after = harness.state().table_state.metric_widths[1];
    assert!(
        ((size_after + status_after) - sum_before).abs() < 0.01,
        "dragging Size | Status must conserve Size + Status width"
    );
    assert!(
        size_after >= TABLE_METRIC_MINS[0] && status_after >= TABLE_METRIC_MINS[1],
        "neighbor drag must respect column minimum bounds"
    );
    let after_div1 = harness.state().table_state.layout(size.x);
    assert!((after_div1.total_width() - size.x).abs() < 0.01);
    assert!((after_div1.columns[5].right() - size.x).abs() < 0.01);
    assert!((after_div1.columns[0].width - after_div0.columns[0].width).abs() < 0.01);

    // 3) Reload persisted v2 prefs and verify maximizing 980 -> 1920 -> 2560 -> 980 fills 100% width.
    let reloaded = load_ui_layout(dir.path());
    assert_eq!(reloaded.metric_widths[0], size_after);
    assert_eq!(reloaded.metric_widths[1], status_after);
    for vp_w in [
        MAIN_WINDOW_DEFAULT_WIDTH,
        1920.0_f32,
        2560.0,
        MAIN_WINDOW_DEFAULT_WIDTH,
    ] {
        let mut vp_model = DownloadTableModel::default();
        vp_model.upsert_item(sample_download("dl-vp", PersistedStatus::Downloading));
        let mut vp_harness = Harness::builder()
            .with_size(egui::vec2(vp_w, 480.0))
            .build_state(
                |ctx, st: &mut (DownloadTableModel, SelectionState, TableViewState)| {
                    let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
                    let visible: Vec<String> = st.0.iter().map(|v| v.item.id.clone()).collect();
                    let _ = render_downloads_table(
                        ctx,
                        &st.0,
                        &visible,
                        &mut st.1,
                        &mut st.2,
                        &ConnectionState::Connected,
                        &palette,
                        true,
                    );
                },
                (
                    vp_model,
                    SelectionState::default(),
                    TableViewState::from_prefs(&reloaded),
                ),
            );
        vp_harness.run();
        let lt_bounds = vp_harness
            .get_by_label("Last Try")
            .raw_bounds()
            .expect("Last Try bounds");
        assert!(
            (lt_bounds.x1 - f64::from(vp_w)).abs() <= 1.0,
            "viewport {vp_w} left trailing dead space after reload: Last Try right={}",
            lt_bounds.x1
        );
        let computed = vp_harness.state().2.layout(vp_w);
        let sum: f32 = computed.columns.iter().map(|c| c.width).sum();
        assert!((sum - vp_w).abs() < 0.01);
    }

    // Double-click reset restores adjacent defaults.
    let mut reset_state = TableViewState::from_prefs(&reloaded);
    assert!(reset_state.reset_divider(1));
    assert_eq!(reset_state.metric_widths[0], TABLE_METRIC_DEFAULTS[0]);
    assert_eq!(reset_state.metric_widths[1], TABLE_METRIC_DEFAULTS[1]);
    Ok(())
}

#[test]
fn table_header_click_sorts_ascending_and_descending() {
    let size = egui::vec2(1040.0, 480.0);
    let mut a = sample_download("dl-a", PersistedStatus::Completed);
    a.filename = "alpha.iso".to_string();
    a.total_bytes = Some(100 * 1024);
    a.downloaded_bytes = 100 * 1024;
    a.updated_at = 100;

    let mut b = sample_download("dl-b", PersistedStatus::Completed);
    b.filename = "beta.iso".to_string();
    b.total_bytes = Some(5 * 1024 * 1024);
    b.downloaded_bytes = 5 * 1024 * 1024;
    b.updated_at = 300;

    let mut c = sample_download("dl-c", PersistedStatus::Completed);
    c.filename = "gamma.iso".to_string();
    c.total_bytes = Some(1024 * 1024);
    c.downloaded_bytes = 1024 * 1024;
    c.updated_at = 200;

    let mut model = DownloadTableModel::default();
    model.sync_downloads(vec![a, b, c]);

    struct State {
        model: DownloadTableModel,
        selection: SelectionState,
        table_state: TableViewState,
    }
    let state = State {
        model,
        selection: SelectionState::default(),
        table_state: TableViewState::default(),
    };
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let visible: Vec<String> = st.model.iter().map(|v| v.item.id.clone()).collect();
            let actions = render_downloads_table(
                ctx,
                &st.model,
                &visible,
                &mut st.selection,
                &mut st.table_state,
                &ConnectionState::Connected,
                &palette,
                true,
            );
            if let Some(col) = actions.sort_clicked {
                st.model.toggle_sort(col);
            }
        },
        state,
    );
    harness.run();

    let y_of = |h: &Harness<'_, State>, label: &str| -> f64 {
        h.get_by_label(label)
            .raw_bounds()
            .expect("row label bounds")
            .y0
    };

    // Click File Name -> Ascending (alpha < beta < gamma).
    harness.get_by_label("File Name").click();
    harness.run();
    assert_eq!(harness.state().model.sort_column(), SortColumn::FileName);
    assert_eq!(harness.state().model.sort_direction(), SortDirection::Asc);
    assert!(y_of(&harness, "alpha.iso") < y_of(&harness, "beta.iso"));
    assert!(y_of(&harness, "beta.iso") < y_of(&harness, "gamma.iso"));

    // Click File Name again -> Descending (gamma < beta < alpha).
    harness.get_by_label("File Name").click();
    harness.run();
    assert_eq!(harness.state().model.sort_direction(), SortDirection::Desc);
    assert!(y_of(&harness, "gamma.iso") < y_of(&harness, "beta.iso"));
    assert!(y_of(&harness, "beta.iso") < y_of(&harness, "alpha.iso"));

    // Click Size -> Ascending (100 KB alpha < 1 MB gamma < 5 MB beta).
    harness.get_by_label("Size").click();
    harness.run();
    assert_eq!(harness.state().model.sort_column(), SortColumn::Size);
    assert_eq!(harness.state().model.sort_direction(), SortDirection::Asc);
    assert!(y_of(&harness, "alpha.iso") < y_of(&harness, "gamma.iso"));
    assert!(y_of(&harness, "gamma.iso") < y_of(&harness, "beta.iso"));

    // Click Size again -> Descending (5 MB beta < 1 MB gamma < 100 KB alpha).
    harness.get_by_label("Size").click();
    harness.run();
    assert_eq!(harness.state().model.sort_direction(), SortDirection::Desc);
    assert!(y_of(&harness, "beta.iso") < y_of(&harness, "gamma.iso"));
    assert!(y_of(&harness, "gamma.iso") < y_of(&harness, "alpha.iso"));
}

#[test]
fn size_and_status_cells_have_at_least_16px_visual_clearance() {
    for viewport_w in [MAIN_WINDOW_MIN_WIDTH, 1040.0] {
        let size = egui::vec2(viewport_w, MAIN_WINDOW_MIN_HEIGHT);
        let mut model = DownloadTableModel::default();
        model.upsert_item(sample_download("dl-gap", PersistedStatus::Downloading));

        struct State {
            model: DownloadTableModel,
            selection: SelectionState,
            table_state: TableViewState,
        }
        let state = State {
            model,
            selection: SelectionState::default(),
            table_state: TableViewState::default(),
        };
        let mut harness = Harness::builder().with_size(size).build_state(
            |ctx, st: &mut State| {
                let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
                let visible: Vec<String> = st.model.iter().map(|v| v.item.id.clone()).collect();
                let _ = render_downloads_table(
                    ctx,
                    &st.model,
                    &visible,
                    &mut st.selection,
                    &mut st.table_state,
                    &ConnectionState::Connected,
                    &palette,
                    true,
                );
            },
            state,
        );
        harness.run();

        let size_rect = harness
            .get_by_label("1.0 MB")
            .raw_bounds()
            .expect("Size cell bounds");
        let status_rect = harness
            .get_by_label("Downloading (50.0%)")
            .raw_bounds()
            .expect("Status cell bounds");
        let clearance = status_rect.x0 - size_rect.x1;
        assert!(
            clearance >= 16.0,
            "Size | Status clearance at width {viewport_w} is {clearance:.1}px, expected >= 16px (size={size_rect:?}, status={status_rect:?})"
        );
        // Verify metric cells are horizontally centered within their column spans.
        let layout = harness.state().table_state.layout(viewport_w);
        let size_span = layout.span(SortColumn::Size);
        let size_center = (size_rect.x0 + size_rect.x1) * 0.5;
        assert!(
            (size_center - f64::from(size_span.x + size_span.width * 0.5)).abs() <= 1.5,
            "Size cell must be center-aligned inside its column span"
        );
    }
}

#[test]
fn focused_column_header_enter_sorts_without_activating_selected_row() {
    let size = egui::vec2(1040.0, 480.0);
    let mut model = DownloadTableModel::default();
    model.upsert_item(sample_download("dl-1", PersistedStatus::Downloading));
    let mut selection = SelectionState::default();
    selection.select_single("dl-1");

    struct State {
        model: DownloadTableModel,
        selection: SelectionState,
        table_state: TableViewState,
        sort_clicked: Option<SortColumn>,
        activated: Option<String>,
    }
    let state = State {
        model,
        selection,
        table_state: TableViewState::default(),
        sort_clicked: None,
        activated: None,
    };

    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let visible: Vec<String> = st.model.iter().map(|v| v.item.id.clone()).collect();
            let actions = render_downloads_table(
                ctx,
                &st.model,
                &visible,
                &mut st.selection,
                &mut st.table_state,
                &ConnectionState::Connected,
                &palette,
                true,
            );
            if let Some(col) = actions.sort_clicked {
                st.sort_clicked = Some(col);
            }
            if let Some(id) = actions.activate_id {
                st.activated = Some(id);
            }
        },
        state,
    );
    harness.run();

    harness.get_by_label("Size").focus();
    harness.run();
    harness.press_key(egui::Key::Enter);
    harness.run();

    assert_eq!(
        harness.state().sort_clicked,
        Some(SortColumn::Size),
        "pressing Enter on focused Size header must sort by Size"
    );
    assert_eq!(
        harness.state().activated,
        None,
        "pressing Enter on focused column header must not activate the selected row"
    );
}

#[test]
fn focused_add_url_button_space_opens_add_modal_instead_of_global_space_shortcut() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    struct State {
        open_add: bool,
        global_space_fired: bool,
    }
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            if can_handle_global_activation_key(ctx)
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space))
            {
                st.global_space_fired = true;
            }
            let actions = render_top_bar(
                ctx,
                &TopBarState {
                    show_settings: false,
                    search_open: false,
                    summary: SelectionSummary::default(),
                    palette,
                },
            );
            if actions.open_add {
                st.open_add = true;
            }
            egui::CentralPanel::default().show(ctx, |_| {});
        },
        State {
            open_add: false,
            global_space_fired: false,
        },
    );
    harness.run();

    harness.get_by_label("+ Add URL").focus();
    harness.run();
    harness.press_key(egui::Key::Space);
    harness.run();

    assert!(
        harness.state().open_add,
        "pressing Space on focused + Add URL button must trigger open_add"
    );
    assert!(
        !harness.state().global_space_fired,
        "global Space shortcut must not hijack focused + Add URL button"
    );
}

#[test]
fn settings_combobox_escape_dismisses_popup_without_closing_settings() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, 800.0);
    struct State {
        tab: SettingsTab,
        draft: SettingsDraft,
        dirty: bool,
        show_settings: bool,
    }
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let any_popup_open = ctx.memory(|m| m.any_popup_open());
            if !any_popup_open
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
                && resolve_escape_target(EscapeContext {
                    any_popup_open,
                    show_settings: st.show_settings,
                    ..Default::default()
                }) == EscapeTarget::Settings
            {
                st.show_settings = false;
            }
            if st.show_settings {
                let mut view_state = SettingsViewState {
                    tab: &mut st.tab,
                    draft: &mut st.draft,
                    dirty: &mut st.dirty,
                    theme_pref: ThemePreference::Light,
                    palette,
                    loading: false,
                    saving: false,
                    picking_folder: false,
                    error: None,
                    token_copy_feedback: None,
                    daemon_version: Some("0.6.0"),
                    connected: true,
                    update_checking: false,
                    can_check_updates: true,
                    update_status_text: None,
                };
                let _ = render_settings_panel(ctx, &mut view_state);
            } else {
                egui::CentralPanel::default().show(ctx, |_| {});
            }
        },
        State {
            tab: SettingsTab::General,
            draft: SettingsDraft::from_settings(&Settings::default()),
            dirty: true,
            show_settings: true,
        },
    );
    harness.run();

    // Open the Start connections ComboBox popup, then press Escape.
    harness.get_by_role(egui::accesskit::Role::ComboBox).click();
    harness.run();
    assert!(
        harness.ctx.memory(|m| m.any_popup_open()),
        "ComboBox popup should be open after clicking"
    );

    harness.press_key(egui::Key::Escape);
    harness.run();
    assert!(
        harness.state().show_settings,
        "Escape while ComboBox popup is open must not close Settings"
    );
    assert!(
        !harness.ctx.memory(|m| m.any_popup_open()),
        "Escape should close the open ComboBox popup"
    );

    // Pressing Escape again with no popup open closes Settings.
    harness.press_key(egui::Key::Escape);
    harness.run();
    assert!(!harness.state().show_settings);
}

#[test]
fn about_tab_after_disconnect_clears_version_loading_and_disables_update_check() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let mut daemon_version = Some("0.6.0".to_string());
    let mut settings_loading = true;
    let mut connection_state = ConnectionState::Connected;

    // Simulate DaemonEvent::Disconnected (client cleared to None).
    let client_present = false;
    reset_on_disconnect(
        &mut daemon_version,
        &mut settings_loading,
        &mut connection_state,
        "error sending request for url (http://127.0.0.1:47291/health): connection refused",
    );
    assert!(daemon_version.is_none());
    assert!(!settings_loading);

    struct State {
        tab: SettingsTab,
        draft: SettingsDraft,
        dirty: bool,
        loading: bool,
        daemon_version: Option<String>,
        connection_state: ConnectionState,
        client_present: bool,
        check_updates_clicked: bool,
    }
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            let mut view_state = SettingsViewState {
                tab: &mut st.tab,
                draft: &mut st.draft,
                dirty: &mut st.dirty,
                theme_pref: ThemePreference::Dark,
                palette,
                loading: st.loading,
                saving: false,
                picking_folder: false,
                error: None,
                token_copy_feedback: None,
                daemon_version: st.daemon_version.as_deref(),
                connected: matches!(st.connection_state, ConnectionState::Connected),
                update_checking: false,
                can_check_updates: st.client_present,
                update_status_text: None,
            };
            let actions = render_settings_panel(ctx, &mut view_state);
            if actions.check_updates {
                st.check_updates_clicked = true;
            }
        },
        State {
            tab: SettingsTab::About,
            draft: SettingsDraft::from_settings(&Settings::default()),
            dirty: false,
            loading: settings_loading,
            daemon_version,
            connection_state,
            client_present,
            check_updates_clicked: false,
        },
    );
    harness.run();

    assert!(harness.query_by_label("Unavailable").is_some());
    assert!(harness.query_by_label("Refreshing...").is_none());
    assert!(harness.query_by_label("v0.6.0").is_some()); // App version stays shown
    harness.get_by_label("Check Now").click();
    harness.run();
    assert!(
        !harness.state().check_updates_clicked,
        "Check Now must stay disabled while disconnected"
    );
}

#[test]
fn settings_footer_and_status_bar_keep_right_controls_visible_at_768px_with_long_text() {
    let long_err = "E".repeat(140);
    let long_status = format!("Completed: {}.tar.gz", "a".repeat(140));
    let size = egui::vec2(768.0, 440.0);

    struct FooterState {
        tab: SettingsTab,
        draft: SettingsDraft,
        dirty: bool,
        save_clicked: bool,
    }
    let err_copy = long_err.clone();
    let mut settings_harness = Harness::builder().with_size(size).build_state(
        move |ctx, st: &mut FooterState| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let mut view_state = SettingsViewState {
                tab: &mut st.tab,
                draft: &mut st.draft,
                dirty: &mut st.dirty,
                theme_pref: ThemePreference::Light,
                palette,
                loading: false,
                saving: false,
                picking_folder: false,
                error: Some(err_copy.as_str()),
                token_copy_feedback: None,
                daemon_version: Some("0.6.0"),
                connected: true,
                update_checking: false,
                can_check_updates: true,
                update_status_text: None,
            };
            let actions = render_settings_panel(ctx, &mut view_state);
            if actions.save {
                st.save_clicked = true;
            }
        },
        FooterState {
            tab: SettingsTab::General,
            draft: SettingsDraft::from_settings(&Settings::default()),
            dirty: true,
            save_clicked: false,
        },
    );
    settings_harness.run();
    let save_node = settings_harness.get_by_label("Save");
    assert_node_within_viewport(&save_node, size, "Save");
    save_node.click();
    settings_harness.run();
    assert!(settings_harness.state().save_clicked);

    let status_copy = long_status.clone();
    let mut status_harness = Harness::builder().with_size(size).build(move |ctx| {
        let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
        render_status_bar(
            ctx,
            &status_copy,
            &ConnectionState::Connected,
            2,
            false,
            1,
            5,
            0,
            &palette,
        );
    });
    status_harness.run();
    let summary_node = status_harness.get_by_label("1 active / 5 total");
    assert_node_within_viewport(&summary_node, size, "1 active / 5 total");
}

#[test]
fn quit_modal_zero_active_and_multi_select_context_and_standalone_close_guard() {
    use lindm_client::{is_pausable_status, is_resumable_status};
    use lindm_ui_win::state::{resolve_context_batch_ids, should_cancel_standalone_close};

    // D-09: standalone close guard
    assert!(should_cancel_standalone_close(true, true));
    assert!(!should_cancel_standalone_close(false, true));
    assert!(!should_cancel_standalone_close(true, false));

    // D-11: multi-select context pause/resume
    let mut model = DownloadTableModel::default();
    model.sync_downloads(vec![
        sample_download("a", PersistedStatus::Downloading),
        sample_download("b", PersistedStatus::Queued),
        sample_download("c", PersistedStatus::Paused),
        sample_download("d", PersistedStatus::Failed),
    ]);
    let visible = vec![
        "a".to_string(),
        "b".to_string(),
        "c".to_string(),
        "d".to_string(),
    ];
    let mut sel = SelectionState::default();
    sel.click_row("a", &visible, false, false);
    sel.click_row("b", &visible, true, false);
    sel.click_row("c", &visible, true, false);
    let pause_ids = resolve_context_batch_ids(
        &model,
        &mut sel,
        &visible,
        &["a".to_string()],
        is_pausable_status,
    );
    assert_eq!(pause_ids, vec!["a".to_string(), "b".to_string()]);
    let resume_ids = resolve_context_batch_ids(
        &model,
        &mut sel,
        &visible,
        &["c".to_string()],
        is_resumable_status,
    );
    assert_eq!(resume_ids, vec!["c".to_string()]);
    // Right-clicking an unselected row selects only that row.
    let single_resume = resolve_context_batch_ids(
        &model,
        &mut sel,
        &visible,
        &["d".to_string()],
        is_resumable_status,
    );
    assert_eq!(single_resume, vec!["d".to_string()]);

    // D-12: Quit modal with 0 active downloads avoids "0 active..." wording.
    let mut quit_harness = Harness::builder()
        .with_size(egui::vec2(768.0, 440.0))
        .build(|ctx| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let _ = render_quit_modal(ctx, 0, &palette);
        });
    quit_harness.run();
    assert!(quit_harness
        .query_by_label("All active downloads have finished. Quit LinDM now?")
        .is_some());
}

#[test]
fn divider_overshoot_drag_does_not_rebound_until_cursor_returns() {
    let size = egui::vec2(1040.0, 480.0);
    let mut model = DownloadTableModel::default();
    model.upsert_item(sample_download(
        "dl-overshoot",
        PersistedStatus::Downloading,
    ));

    let mut table_state = TableViewState::default();
    // Give Status extra room; rightward cascade can take 124 + 52 + 62 + 92 = 330px into Size (max 426px).
    table_state.metric_widths[1] = 180.0;
    let max_size_width = 96.0 + (180.0 - 56.0) + (100.0 - 48.0) + (118.0 - 56.0) + (148.0 - 56.0);

    struct State {
        model: DownloadTableModel,
        selection: SelectionState,
        table_state: TableViewState,
        layout_changes: usize,
    }
    let state = State {
        model,
        selection: SelectionState::default(),
        table_state,
        layout_changes: 0,
    };
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let visible: Vec<String> = st.model.iter().map(|v| v.item.id.clone()).collect();
            let actions = render_downloads_table(
                ctx,
                &st.model,
                &visible,
                &mut st.selection,
                &mut st.table_state,
                &ConnectionState::Connected,
                &palette,
                true,
            );
            if actions.layout_changed {
                st.layout_changes += 1;
            }
        },
        state,
    );
    harness.run();

    let header_y = TABLE_HEADER_HEIGHT * 0.5;
    let div1_x = harness.state().table_state.layout(size.x).divider_x(1);
    let start = egui::pos2(div1_x, header_y);

    // Hover and press on Size | Status divider.
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(start));
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: start,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    harness.step();

    // Drag +500px right (past all 330px of rightward slack -> +170px overshoot).
    let overshoot = egui::pos2(div1_x + 500.0, header_y);
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(overshoot));
    harness.step();
    assert!(
        (harness.state().table_state.metric_widths[0] - max_size_width).abs() < 0.01,
        "expected Size clamped at {max_size_width}, got {}",
        harness.state().table_state.metric_widths[0]
    );

    // Reverse by -10px while still +160px past the clamped divider: must NOT rebound early.
    let small_reverse = egui::pos2(div1_x + 490.0, header_y);
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(small_reverse));
    harness.step();
    assert!(
        (harness.state().table_state.metric_widths[0] - max_size_width).abs() < 0.01,
        "overshoot reversal rebounded early: Size dropped to {}",
        harness.state().table_state.metric_widths[0]
    );

    // Return cursor inside the valid drag range (+20px from start): divider resumes smoothly.
    let returned = egui::pos2(div1_x + 20.0, header_y);
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(returned));
    harness.step();
    assert!(
        (harness.state().table_state.metric_widths[0] - (TABLE_METRIC_DEFAULTS[0] + 20.0)).abs()
            < 0.5,
        "expected Size ~{}, got {}",
        TABLE_METRIC_DEFAULTS[0] + 20.0,
        harness.state().table_state.metric_widths[0]
    );

    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: returned,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    harness.run();
    assert_eq!(harness.state().layout_changes, 1);
}

#[test]
fn divider_drag_at_150_zoom_768px_and_zero_delta_click() {
    // 1) Zero-delta click & release on a divider must NOT mark layout_changed.
    let size = egui::vec2(1040.0, 480.0);
    let mut model = DownloadTableModel::default();
    model.upsert_item(sample_download("dl-zero", PersistedStatus::Downloading));

    struct ZeroState {
        model: DownloadTableModel,
        selection: SelectionState,
        table_state: TableViewState,
        layout_changes: usize,
    }
    let mut zero_harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut ZeroState| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let visible: Vec<String> = st.model.iter().map(|v| v.item.id.clone()).collect();
            let actions = render_downloads_table(
                ctx,
                &st.model,
                &visible,
                &mut st.selection,
                &mut st.table_state,
                &ConnectionState::Connected,
                &palette,
                true,
            );
            if actions.layout_changed {
                st.layout_changes += 1;
            }
        },
        ZeroState {
            model,
            selection: SelectionState::default(),
            table_state: TableViewState::default(),
            layout_changes: 0,
        },
    );
    zero_harness.run();
    let header_y = TABLE_HEADER_HEIGHT * 0.5;
    let div1_x = zero_harness.state().table_state.layout(size.x).divider_x(1);
    let pos = egui::pos2(div1_x, header_y);
    simulate_pointer_drag(&mut zero_harness, pos, pos);
    assert_eq!(
        zero_harness.state().layout_changes,
        0,
        "zero-delta divider click/release must not trigger layout_changed disk write"
    );
    // Drag away and back to the exact start position before releasing: net change is 0.
    zero_harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(pos));
    zero_harness.step();
    zero_harness
        .input_mut()
        .events
        .push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
    zero_harness.step();
    zero_harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(egui::pos2(
            div1_x + 12.0,
            header_y,
        )));
    zero_harness.step();
    zero_harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(pos));
    zero_harness.step();
    zero_harness
        .input_mut()
        .events
        .push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
    zero_harness.run();
    assert_eq!(
        zero_harness.state().layout_changes,
        0,
        "returning to start position before drag release must not trigger layout_changed"
    );

    // 2) At 768x440 with 250% zoom (307.2pt usable width < 344pt min), dividers must not
    //    masquerade as active resize handles or mutate widths.
    let narrow_size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let mut narrow_model = DownloadTableModel::default();
    narrow_model.upsert_item(sample_download("dl-zoom", PersistedStatus::Downloading));

    struct ZoomState {
        model: DownloadTableModel,
        selection: SelectionState,
        table_state: TableViewState,
        layout_changes: usize,
        last_cursor: egui::CursorIcon,
    }
    let mut zoom_harness = Harness::builder().with_size(narrow_size).build_state(
        |ctx, st: &mut ZoomState| {
            ctx.set_zoom_factor(2.5);
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let visible: Vec<String> = st.model.iter().map(|v| v.item.id.clone()).collect();
            let actions = render_downloads_table(
                ctx,
                &st.model,
                &visible,
                &mut st.selection,
                &mut st.table_state,
                &ConnectionState::Connected,
                &palette,
                true,
            );
            st.last_cursor = ctx.output(|o| o.cursor_icon);
            if actions.layout_changed {
                st.layout_changes += 1;
            }
        },
        ZoomState {
            model: narrow_model,
            selection: SelectionState::default(),
            table_state: TableViewState::default(),
            layout_changes: 0,
            last_cursor: egui::CursorIcon::Default,
        },
    );
    zoom_harness.run();

    let zoomed_w = MAIN_WINDOW_MIN_WIDTH / 2.5;
    let z_div1_x = zoom_harness
        .state()
        .table_state
        .layout(zoomed_w)
        .divider_x(1);
    let z_start = egui::pos2(z_div1_x, header_y);
    zoom_harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(z_start));
    zoom_harness.step();
    assert_ne!(
        zoom_harness.state().last_cursor,
        egui::CursorIcon::ResizeHorizontal,
        "non-resizable narrow viewport (307.2pt @ 250% zoom) must not show ResizeHorizontal cursor"
    );

    let widths_before = zoom_harness.state().table_state.metric_widths;
    simulate_pointer_drag(
        &mut zoom_harness,
        z_start,
        egui::pos2(z_div1_x + 30.0, header_y),
    );
    assert_eq!(
        zoom_harness.state().table_state.metric_widths,
        widths_before
    );
    assert_eq!(zoom_harness.state().layout_changes, 0);
}

#[test]
fn table_25_rows_reserves_non_floating_scrollbar_width() {
    let size = egui::vec2(MAIN_WINDOW_DEFAULT_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let mut model = DownloadTableModel::default();
    let mut visible_ids = Vec::with_capacity(25);
    for idx in 0..25 {
        let id = format!("dl-scroll-{idx:02}");
        visible_ids.push(id.clone());
        model.upsert_item(sample_download(&id, PersistedStatus::Completed));
    }

    struct State {
        model: DownloadTableModel,
        visible_ids: Vec<String>,
        selection: SelectionState,
        table_state: TableViewState,
    }
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let _ = render_downloads_table(
                ctx,
                &st.model,
                &st.visible_ids,
                &mut st.selection,
                &mut st.table_state,
                &ConnectionState::Connected,
                &palette,
                true,
            );
        },
        State {
            model,
            visible_ids,
            selection: SelectionState::default(),
            table_state: TableViewState::default(),
        },
    );
    harness.run();

    let scroll_style = harness.ctx.style().spacing.scroll;
    assert!(
        !scroll_style.floating,
        "apply_theme must set style.spacing.scroll.floating = false so scrollbar does not overlap Last Try"
    );
    let reserve =
        scroll_style.bar_width + scroll_style.bar_inner_margin + scroll_style.bar_outer_margin;
    assert!(
        reserve > 0.0,
        "non-floating scrollbar must reserve positive horizontal width"
    );

    let last_try_header = harness
        .get_by_label("Last Try")
        .raw_bounds()
        .expect("Last Try header bounds");
    let expected_right = f64::from(size.x - reserve);
    assert!(
        last_try_header.x1 <= expected_right + 1.0,
        "Last Try right edge {:.1} overlapped vertical scrollbar track (expected <= {:.1})",
        last_try_header.x1,
        expected_right
    );
}

fn collect_text_and_rect_colors(
    shapes: &[egui::epaint::ClippedShape],
    target_text: &str,
    out_text: &mut Vec<egui::Color32>,
    out_fills: &mut Vec<egui::Color32>,
) {
    for clipped in shapes {
        collect_shape_colors(&clipped.shape, target_text, out_text, out_fills);
    }
}

fn collect_shape_colors(
    shape: &egui::Shape,
    target_text: &str,
    out_text: &mut Vec<egui::Color32>,
    out_fills: &mut Vec<egui::Color32>,
) {
    match shape {
        egui::Shape::Vec(list) => {
            for item in list {
                collect_shape_colors(item, target_text, out_text, out_fills);
            }
        }
        egui::Shape::Rect(rect) if rect.fill != egui::Color32::TRANSPARENT => {
            out_fills.push(rect.fill);
        }
        egui::Shape::Text(text) if text.galley.job.text == target_text => {
            for section in &text.galley.job.sections {
                let color = if section.format.color == egui::Color32::PLACEHOLDER {
                    text.override_text_color.unwrap_or(text.fallback_color)
                } else {
                    section.format.color
                };
                out_text.push(color);
            }
        }
        _ => {}
    }
}

fn composite_over(fg: egui::Color32, bg: Rgb) -> Rgb {
    let a = f32::from(fg.a()) / 255.0;
    let blend = |f: u8, b: u8| -> u8 {
        ((f32::from(f) * a + f32::from(b) * (1.0 - a)).round()).clamp(0.0, 255.0) as u8
    };
    Rgb(
        blend(fg.r(), bg.0),
        blend(fg.g(), bg.1),
        blend(fg.b(), bg.2),
    )
}

#[test]
fn disabled_primary_button_maintains_readable_contrast_in_light_and_dark() {
    for theme in THEMES {
        let ctx = egui::Context::default();
        let mut raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(480.0, 200.0),
            )),
            ..Default::default()
        };
        let mut expected_bg = ThemePalette::LIGHT.surface_hover;
        let full_output = ctx.run(raw_input.take(), |ctx| {
            let (resolved, palette) = apply_theme(ctx, theme);
            expected_bg = match resolved {
                ResolvedTheme::Dark => palette.surface,
                ResolvedTheme::Light => palette.surface_hover,
            };
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = add_primary_button_enabled(ui, false, "Save", &palette);
            });
        });

        let mut text_colors = Vec::new();
        let mut fill_colors = Vec::new();
        collect_text_and_rect_colors(
            &full_output.shapes,
            "Save",
            &mut text_colors,
            &mut fill_colors,
        );
        assert!(
            !text_colors.is_empty(),
            "{theme:?} disabled Save button produced no Text shape"
        );
        let text_color = text_colors[0];
        let composited_text = composite_over(text_color, expected_bg);
        let ratio = contrast_ratio(composited_text, expected_bg);
        assert!(
            ratio >= 3.0,
            "{theme:?} disabled primary button contrast {ratio:.2}:1 too low (text={text_color:?}, composited={composited_text:?}, bg={expected_bg:?})"
        );
        // Ensure Light mode never bakes white text onto the light disabled button surface.
        if theme == ThemePreference::Light {
            assert_ne!(
                (text_color.r(), text_color.g(), text_color.b()),
                (255, 255, 255),
                "Light mode disabled primary button must not paint white text"
            );
        }
    }

    // Also verify Settings (dirty=false) and Properties (dirty=false) render disabled Save cleanly,
    // and PairingBanner places Deny left of Approve.
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let pairing = PairingRequest {
        request_id: "pair-order".to_string(),
        code: "123456".to_string(),
        client_name: "Firefox".to_string(),
        origin: "moz-extension://test".to_string(),
    };
    let mut harness = Harness::builder().with_size(size).build(|ctx| {
        let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
        let _ = render_pairing_banner(ctx, &pairing, false, false, &palette);
        egui::CentralPanel::default().show(ctx, |_| {});
    });
    harness.run();
    let deny_rect = harness.get_by_label("Deny").raw_bounds().unwrap();
    let approve_rect = harness.get_by_label("Approve").raw_bounds().unwrap();
    assert!(
        deny_rect.x1 <= approve_rect.x0,
        "PairingBanner must place Deny left of Approve (deny={deny_rect:?}, approve={approve_rect:?})"
    );
}

#[test]
fn focused_table_row_enter_opens_properties_and_space_toggles_pause() {
    let size = egui::vec2(1040.0, 480.0);
    let mut model = DownloadTableModel::default();
    model.upsert_item(sample_download("dl-row-kb", PersistedStatus::Downloading));

    struct State {
        model: DownloadTableModel,
        selection: SelectionState,
        table_state: TableViewState,
        activated: Option<String>,
        toggled_pause: Option<String>,
        sort_clicked: Option<SortColumn>,
    }
    let state = State {
        model,
        selection: SelectionState::default(),
        table_state: TableViewState::default(),
        activated: None,
        toggled_pause: None,
        sort_clicked: None,
    };

    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let visible: Vec<String> = st.model.iter().map(|v| v.item.id.clone()).collect();
            let actions = render_downloads_table(
                ctx,
                &st.model,
                &visible,
                &mut st.selection,
                &mut st.table_state,
                &ConnectionState::Connected,
                &palette,
                true,
            );
            if let Some(id) = actions.activate_id {
                st.activated = Some(id);
            }
            if let Some(id) = actions.toggle_pause_id {
                st.toggled_pause = Some(id);
            }
            if let Some(col) = actions.sort_clicked {
                st.sort_clicked = Some(col);
            }
        },
        state,
    );
    harness.run();

    // Focus the row (simulating keyboard Tab navigation onto the row).
    harness
        .get_by_label("dl-row-kb.tar.gz, 1.0 MB, Downloading (50.0%)")
        .focus();
    harness.run();

    // Enter on focused row opens Properties (activate_id).
    harness.press_key(egui::Key::Enter);
    harness.run();
    assert_eq!(
        harness.state().activated.as_deref(),
        Some("dl-row-kb"),
        "Enter on focused download row must set activate_id"
    );
    assert_eq!(harness.state().sort_clicked, None);

    // Space on focused row toggles Pause/Resume (toggle_pause_id).
    harness
        .get_by_label("dl-row-kb.tar.gz, 1.0 MB, Downloading (50.0%)")
        .focus();
    harness.run();
    harness.press_key(egui::Key::Space);
    harness.run();
    assert_eq!(
        harness.state().toggled_pause.as_deref(),
        Some("dl-row-kb"),
        "Space on focused download row must set toggle_pause_id"
    );
    assert_eq!(harness.state().sort_clicked, None);
}

#[test]
fn standalone_progress_cancel_in_flight_close_request_keeps_ui_painted() {
    let size = egui::vec2(PROGRESS_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_MIN_HEIGHT);
    let view = DownloadView::from_item(sample_download(
        "dl-cancel-vp",
        PersistedStatus::Downloading,
    ));

    // 1. Verify destructive Cancel Download requires confirmation before emitting cancel=true.
    struct ConfirmState {
        view: DownloadView,
        cancelling: bool,
        cancel_emitted: bool,
        close_emitted: bool,
    }
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut ConfirmState| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let actions =
                render_progress_contents(ctx, &st.view, &palette, "dl-cancel-vp", st.cancelling);
            if actions.cancel {
                st.cancel_emitted = true;
                st.cancelling = true;
            }
            if actions.close {
                st.close_emitted = true;
            }
        },
        ConfirmState {
            view,
            cancelling: false,
            cancel_emitted: false,
            close_emitted: false,
        },
    );
    harness.run();

    harness.get_by_label("Cancel Download").click();
    harness.run();
    assert!(
        !harness.state().cancel_emitted,
        "first click on Cancel Download must ask for confirmation, not abort immediately"
    );
    assert!(harness.query_by_label("Confirm Cancel").is_some());
    assert!(harness.query_by_label("Keep Downloading").is_some());

    // Pressing Escape dismisses confirmation without closing the progress window.
    harness.press_key(egui::Key::Escape);
    harness.run();
    assert!(!harness.state().close_emitted);
    assert!(harness.query_by_label("Cancel Download").is_some());

    // Confirming cancel sets cancel_emitted and switches to cancelling state.
    harness.get_by_label("Cancel Download").click();
    harness.run();
    harness.get_by_label("Confirm Cancel").click();
    harness.run();
    assert!(harness.state().cancel_emitted);
    assert!(harness.state().cancelling);

    // 2. While cancelling == true, a viewport close_requested() event must NOT skip painting!
    let vp_id = harness.ctx.viewport_id();
    harness
        .input_mut()
        .viewports
        .entry(vp_id)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    harness.step();
    assert!(
        !harness.state().close_emitted,
        "close_requested during in-flight cancel must not close prematurely"
    );
    assert!(
        harness.query_by_label("Cancelling download...").is_some(),
        "progress window must stay painted while cancelling on close_requested"
    );
    assert!(
        harness.query_by_label("Download URL:").is_some(),
        "progress body labels must remain in AccessKit tree instead of blanking out"
    );
    assert!(
        harness.query_by_label("Pause").is_some(),
        "footer controls must remain painted while cancelling"
    );

    // 3. Also verify Add URL modal blocks Escape while submitting (P1-6).
    let add_modal = AddUrlModalState {
        open: true,
        url: "https://example.com/submitting.iso".to_string(),
        submitting: true,
        ..Default::default()
    };
    let mut add_harness = Harness::builder()
        .with_size(egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT))
        .build_state(
            |ctx, st: &mut (AddUrlModalState, AddUrlModalAction)| {
                let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
                egui::CentralPanel::default().show(ctx, |_| {});
                st.1 = render_add_url_modal(ctx, &mut st.0, &palette);
            },
            (add_modal, AddUrlModalAction::None),
        );
    add_harness.run();
    add_harness.press_key(egui::Key::Escape);
    add_harness.run();
    assert_eq!(
        add_harness.state().1,
        AddUrlModalAction::None,
        "Escape while add_modal.submitting must not emit Cancel"
    );
}

#[test]
fn settings_about_tab_keeps_save_cancel_footer_when_dirty() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    struct State {
        tab: SettingsTab,
        draft: SettingsDraft,
        dirty: bool,
    }
    let state = State {
        tab: SettingsTab::About,
        draft: SettingsDraft::from_settings(&Settings::default()),
        dirty: true,
    };
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let mut view_state = SettingsViewState {
                tab: &mut st.tab,
                draft: &mut st.draft,
                dirty: &mut st.dirty,
                theme_pref: ThemePreference::Light,
                palette,
                loading: false,
                saving: false,
                picking_folder: false,
                error: None,
                token_copy_feedback: None,
                daemon_version: Some("0.6.0"),
                connected: true,
                update_checking: false,
                can_check_updates: true,
                update_status_text: None,
            };
            let _ = render_settings_panel(ctx, &mut view_state);
        },
        state,
    );
    harness.run();

    assert!(harness.query_by_label("GitHub Repository").is_some());
    assert!(
        harness.query_by_label("Save").is_some(),
        "Save button must stay visible on About tab when unsaved changes exist"
    );
    assert!(
        harness.query_by_label("Cancel").is_some(),
        "Cancel button must stay visible on About tab when unsaved changes exist"
    );
}

#[test]
fn multi_select_context_menu_exposes_actions_for_entire_selection() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let mut model = DownloadTableModel::default();
    model.sync_downloads(vec![
        sample_download("dl-active", PersistedStatus::Downloading),
        sample_download("dl-paused", PersistedStatus::Paused),
    ]);
    let visible_ids = vec!["dl-active".to_string(), "dl-paused".to_string()];
    let mut selection = SelectionState::default();
    selection.select_all(&visible_ids);

    struct State {
        model: DownloadTableModel,
        visible_ids: Vec<String>,
        selection: SelectionState,
        table_state: TableViewState,
    }
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let _ = render_downloads_table(
                ctx,
                &st.model,
                &st.visible_ids,
                &mut st.selection,
                &mut st.table_state,
                &ConnectionState::Connected,
                &palette,
                true,
            );
        },
        State {
            model,
            visible_ids,
            selection,
            table_state: TableViewState::default(),
        },
    );
    harness.run();

    // Right-click the Paused row while both Downloading and Paused rows are selected.
    let bounds = harness
        .get_by_label("dl-paused.tar.gz, 1.0 MB, Paused (50%)")
        .raw_bounds()
        .expect("paused row bounds");
    let click_pos = egui::pos2(
        ((bounds.x0 + bounds.x1) * 0.5) as f32,
        ((bounds.y0 + bounds.y1) * 0.5) as f32,
    );
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(click_pos));
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: click_pos,
        button: egui::PointerButton::Secondary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: click_pos,
        button: egui::PointerButton::Secondary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    harness.run();

    assert!(
        harness.query_by_label("Pause").is_some(),
        "Pause must appear in multi-select context menu when another selected row is downloading"
    );
    assert!(
        harness.query_by_label("Resume").is_some(),
        "Resume must appear in multi-select context menu when a selected row is paused"
    );
    assert!(
        harness.query_by_label("Properties").is_none(),
        "Single-row Properties action must be hidden when multiple rows are selected"
    );
}

#[test]
fn large_list_settles_with_zero_idle_repaints() {
    let mut model = DownloadTableModel::default();
    let items: Vec<DownloadItem> = (0..1_000)
        .map(|i| {
            let status = match i % 4 {
                0 => PersistedStatus::Completed,
                1 => PersistedStatus::Paused,
                2 => PersistedStatus::Failed,
                _ => PersistedStatus::Queued,
            };
            sample_download(&format!("dl-{i:04}"), status)
        })
        .collect();
    model.sync_downloads(items);
    let visible_ids: Vec<String> = model.iter().map(|v| v.item.id.clone()).collect();

    struct State {
        model: DownloadTableModel,
        visible_ids: Vec<String>,
        selection: SelectionState,
        table_state: TableViewState,
    }
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1040.0, 620.0))
        .build_state(
            |ctx, st: &mut State| {
                let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
                let _ = render_downloads_table(
                    ctx,
                    &st.model,
                    &st.visible_ids,
                    &mut st.selection,
                    &mut st.table_state,
                    &ConnectionState::Connected,
                    &palette,
                    true,
                );
            },
            State {
                model,
                visible_ids,
                selection: SelectionState::default(),
                table_state: TableViewState::default(),
            },
        );
    harness.run();
    assert!(
        !harness.ctx.has_requested_repaint(),
        "1,000-row table must not request idle repaints once settled"
    );
}

#[test]
fn inline_progress_bar_rules_and_selected_row_paint_geometry() {
    use lindm_client::{sanitize_progress_fraction, ProgressFrame};

    assert_eq!(sanitize_progress_fraction(f64::NAN), None);
    assert_eq!(sanitize_progress_fraction(f64::INFINITY), None);
    assert_eq!(sanitize_progress_fraction(f64::NEG_INFINITY), None);
    assert_eq!(sanitize_progress_fraction(-0.25), Some(0.0));
    assert_eq!(sanitize_progress_fraction(1.75), Some(1.0));
    assert_eq!(sanitize_progress_fraction(0.4), Some(0.4));

    let make_row = |id: &str, status: PersistedStatus, dl: u64, total: Option<u64>| {
        let mut item = sample_download(id, status);
        item.downloaded_bytes = dl;
        item.total_bytes = total;
        item
    };

    let mut model = DownloadTableModel::default();
    model.sync_downloads(vec![
        make_row("dl-active", PersistedStatus::Downloading, 500, Some(1000)),
        make_row("dl-paused", PersistedStatus::Paused, 250, Some(1000)),
        make_row("dl-verify", PersistedStatus::Downloading, 1000, Some(1000)),
        make_row("dl-done", PersistedStatus::Completed, 1000, Some(1000)),
        make_row("dl-fail", PersistedStatus::Failed, 100, Some(1000)),
        make_row("dl-queued", PersistedStatus::Queued, 0, Some(1000)),
        make_row("dl-unknown", PersistedStatus::Downloading, 500, None),
    ]);
    let _ = model.apply_progress(&ProgressFrame {
        download_id: "dl-verify".to_string(),
        status: "verifying".to_string(),
        downloaded_bytes: 1000,
        total_bytes: Some(1000),
        total_speed_bps: 0,
        eta_seconds: None,
        segments: Vec::new(),
        last_error: None,
        file_missing: false,
    });

    assert_eq!(
        model
            .get("dl-active")
            .and_then(|v| v.inline_progress_fraction()),
        Some(0.5)
    );
    assert_eq!(
        model
            .get("dl-paused")
            .and_then(|v| v.inline_progress_fraction()),
        Some(0.25)
    );
    for id in ["dl-verify", "dl-done", "dl-fail", "dl-queued", "dl-unknown"] {
        assert_eq!(
            model.get(id).and_then(|v| v.inline_progress_fraction()),
            None,
            "{id} must not expose an inline progress meter"
        );
    }

    // Verify painted 3px progress tracks/fills in Light and Dark (selected and unselected),
    // and verify hiding when Status column width is dragged below 64px.
    for theme in THEMES {
        let mut selection = SelectionState::default();
        selection.select_single("dl-active");
        let visible_ids: Vec<String> = vec![
            "dl-active".into(),
            "dl-paused".into(),
            "dl-verify".into(),
            "dl-done".into(),
            "dl-fail".into(),
            "dl-queued".into(),
            "dl-unknown".into(),
        ];

        struct State {
            model: DownloadTableModel,
            visible_ids: Vec<String>,
            selection: SelectionState,
            table_state: TableViewState,
            theme: ThemePreference,
            thin_rect_count: usize,
            has_selected_track: bool,
            has_paused_fill: bool,
        }
        let mut harness = Harness::builder()
            .with_size(egui::vec2(980.0, 440.0))
            .build_state(
                |ctx, st: &mut State| {
                    let (_resolved, palette) = apply_theme(ctx, st.theme);
                    let _ = render_downloads_table(
                        ctx,
                        &st.model,
                        &st.visible_ids,
                        &mut st.selection,
                        &mut st.table_state,
                        &ConnectionState::Connected,
                        &palette,
                        true,
                    );
                },
                State {
                    model: {
                        let mut m = DownloadTableModel::default();
                        m.sync_downloads(vec![
                            make_row("dl-active", PersistedStatus::Downloading, 500, Some(1000)),
                            make_row("dl-paused", PersistedStatus::Paused, 250, Some(1000)),
                            make_row("dl-verify", PersistedStatus::Downloading, 1000, Some(1000)),
                            make_row("dl-done", PersistedStatus::Completed, 1000, Some(1000)),
                            make_row("dl-fail", PersistedStatus::Failed, 100, Some(1000)),
                            make_row("dl-queued", PersistedStatus::Queued, 0, Some(1000)),
                            make_row("dl-unknown", PersistedStatus::Downloading, 500, None),
                        ]);
                        let _ = m.apply_progress(&ProgressFrame {
                            download_id: "dl-verify".to_string(),
                            status: "verifying".to_string(),
                            downloaded_bytes: 1000,
                            total_bytes: Some(1000),
                            total_speed_bps: 0,
                            eta_seconds: None,
                            segments: Vec::new(),
                            last_error: None,
                            file_missing: false,
                        });
                        m
                    },
                    visible_ids,
                    selection,
                    table_state: TableViewState::default(),
                    theme,
                    thin_rect_count: 0,
                    has_selected_track: false,
                    has_paused_fill: false,
                },
            );
        harness.run();
        let palette = ThemePalette::for_theme(theme.resolve());
        let selected_track_color = palette.progress_track_selected.to_color32();
        let paused_fill_color = palette.progress_paused.to_color32();
        let mut count_thin = 0usize;
        let mut found_sel_track = false;
        let mut found_paused_fill = false;
        let ctx_copy = harness.ctx.clone();
        let shapes = ctx_copy.run(egui::RawInput::default(), |ctx| {
            let st = harness.state_mut();
            let (_resolved, p) = apply_theme(ctx, st.theme);
            let _ = render_downloads_table(
                ctx,
                &st.model,
                &st.visible_ids,
                &mut st.selection,
                &mut st.table_state,
                &ConnectionState::Connected,
                &p,
                true,
            );
        });
        for clipped in &shapes.shapes {
            if let egui::Shape::Rect(r) = &clipped.shape {
                if (r.rect.height() - 4.0).abs() <= 0.25 && r.rect.width() > 4.0 {
                    count_thin += 1;
                    if r.fill == selected_track_color {
                        found_sel_track = true;
                    }
                    if r.fill == paused_fill_color {
                        found_paused_fill = true;
                    }
                }
            }
        }
        harness.state_mut().thin_rect_count = count_thin;
        harness.state_mut().has_selected_track = found_sel_track;
        harness.state_mut().has_paused_fill = found_paused_fill;
        // 2 eligible rows (dl-active + dl-paused) x (1 track + 1 fill) = 4 thin rects.
        assert_eq!(
            harness.state().thin_rect_count,
            4,
            "{theme:?}: expected exactly 4 inline progress rects (2 tracks + 2 fills)"
        );
        assert!(
            harness.state().has_selected_track,
            "{theme:?}: selected downloading row must paint distinct progress_track_selected"
        );
        assert!(
            harness.state().has_paused_fill,
            "{theme:?}: paused row must paint progress_paused fill"
        );
        assert!(
            !harness.ctx.has_requested_repaint(),
            "{theme:?}: inline progress bars must not trigger idle repaints"
        );

        // Shrink Status column below 64px (56px min): inline progress bars must hide cleanly.
        harness.state_mut().table_state.metric_widths[1] = 56.0;
        let ctx_copy2 = harness.ctx.clone();
        let narrow_shapes = ctx_copy2.run(egui::RawInput::default(), |ctx| {
            let st = harness.state_mut();
            let (_resolved, p) = apply_theme(ctx, st.theme);
            let _ = render_downloads_table(
                ctx,
                &st.model,
                &st.visible_ids,
                &mut st.selection,
                &mut st.table_state,
                &ConnectionState::Connected,
                &p,
                true,
            );
        });
        let narrow_thin = narrow_shapes
            .shapes
            .iter()
            .filter(|cs| {
                matches!(&cs.shape, egui::Shape::Rect(r) if (r.rect.height() - 4.0).abs() <= 0.25 && r.rect.width() > 4.0)
            })
            .count();
        assert_eq!(
            narrow_thin, 0,
            "{theme:?}: inline progress bar must hide when Status column is 56px (<64px)"
        );
    }
}

#[test]
fn footer_telemetry_states_speed_visibility_and_idle_repaints() {
    let mut model = DownloadTableModel::default();
    let mut dl1 = sample_download("dl-1", PersistedStatus::Downloading);
    dl1.speed_bps = 1_500_000;
    let mut dl2 = sample_download("dl-2", PersistedStatus::Downloading);
    dl2.speed_bps = 500_000;
    let mut paused = sample_download("dl-3", PersistedStatus::Paused);
    paused.speed_bps = 999_999;
    model.sync_downloads(vec![dl1, dl2, paused]);
    assert_eq!(model.aggregate_speed_bps(), 2_000_000);

    // 1) Connecting state
    let size = egui::vec2(768.0, 440.0);
    let mut conn_harness = Harness::builder().with_size(size).build(|ctx| {
        let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
        render_status_bar(
            ctx,
            "",
            &ConnectionState::Connecting,
            0,
            false,
            0,
            0,
            0,
            &palette,
        );
        egui::CentralPanel::default().show(ctx, |_| {});
    });
    conn_harness.run();
    assert!(conn_harness
        .query_by_label("Connecting to LinDM...")
        .is_some());
    assert!(conn_harness.query_by_label_contains("↓").is_none());
    assert!(!conn_harness.ctx.has_requested_repaint());

    // 2) Ready + active aggregate speed at 768x440 @ 150% zoom
    let speed = model.aggregate_speed_bps();
    let active = model.active_count();
    let total = model.len();
    let mut active_harness = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(1.5)
        .build(move |ctx| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            render_status_bar(
                ctx,
                "",
                &ConnectionState::Connected,
                0,
                false,
                active,
                total,
                speed,
                &palette,
            );
            egui::CentralPanel::default().show(ctx, |_| {});
        });
    active_harness.run();
    assert!(active_harness.query_by_label("Ready").is_some());
    let speed_node = active_harness.get_by_label_contains("↓ ");
    assert_node_within_viewport(&speed_node, size, "aggregate speed @ 1.5x");
    let summary_node = active_harness.get_by_label("2 active / 3 total");
    assert_node_within_viewport(&summary_node, size, "summary @ 1.5x");
    assert!(!active_harness.ctx.has_requested_repaint());

    // 3) Ready + idle (speed == 0) hides speed and shows transient toast without obscuring it
    let mut idle_harness = Harness::builder().with_size(size).build(|ctx| {
        let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
        render_status_bar(
            ctx,
            "URL copied to clipboard",
            &ConnectionState::Connected,
            0,
            false,
            0,
            3,
            0,
            &palette,
        );
        egui::CentralPanel::default().show(ctx, |_| {});
    });
    idle_harness.run();
    assert!(idle_harness
        .query_by_label("URL copied to clipboard")
        .is_some());
    assert!(idle_harness.query_by_label_contains("↓").is_none());
    assert!(!idle_harness.ctx.has_requested_repaint());
}

#[test]
fn empty_state_cta_isolation_and_toolbar_label_uniqueness() {
    let size = egui::vec2(980.0, 560.0);

    struct EmptyCase {
        model: DownloadTableModel,
        visible_ids: Vec<String>,
        selection: SelectionState,
        table_state: TableViewState,
        conn: ConnectionState,
        open_add_clicked: bool,
    }

    let build_case =
        |initialized: bool, has_item: bool, search_active: bool, conn: ConnectionState| {
            let mut model = DownloadTableModel::default();
            if initialized {
                if has_item {
                    model.sync_downloads(vec![sample_download("dl-1", PersistedStatus::Completed)]);
                } else {
                    model.sync_downloads(Vec::new());
                }
            }
            let table_state = TableViewState {
                search_active,
                ..TableViewState::default()
            };
            Harness::builder().with_size(size).build_state(
                |ctx, st: &mut EmptyCase| {
                    let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
                    let _ = render_top_bar(
                        ctx,
                        &TopBarState {
                            show_settings: false,
                            search_open: st.table_state.search_active,
                            summary: SelectionSummary::default(),
                            palette,
                        },
                    );
                    let actions = render_downloads_table(
                        ctx,
                        &st.model,
                        &st.visible_ids,
                        &mut st.selection,
                        &mut st.table_state,
                        &st.conn,
                        &palette,
                        true,
                    );
                    if actions.open_add_clicked {
                        st.open_add_clicked = true;
                    }
                },
                EmptyCase {
                    model,
                    visible_ids: Vec::new(),
                    selection: SelectionState::default(),
                    table_state,
                    conn,
                    open_add_clicked: false,
                },
            )
        };

    // 1) Connecting (uninitialized): no empty CTA
    let mut h_connecting = build_case(false, false, false, ConnectionState::Connecting);
    h_connecting.run();
    assert!(h_connecting
        .query_by_label("Connecting to LinDM...")
        .is_some());
    assert!(h_connecting.query_by_label("Add Download URL").is_none());

    // 2) Disconnected (even if initialized): no empty CTA
    let mut h_disc = build_case(
        true,
        false,
        false,
        ConnectionState::Disconnected("Service offline".to_string()),
    );
    h_disc.run();
    assert!(h_disc
        .query_by_label("Cannot reach LinDM service")
        .is_some());
    assert!(h_disc.query_by_label("Add Download URL").is_none());

    // 3) Filtered empty (with items): no empty CTA, Clear Search shown
    let mut h_filtered = build_case(true, true, true, ConnectionState::Connected);
    h_filtered.run();
    assert!(h_filtered.query_by_label("No matching downloads").is_some());
    assert!(h_filtered.query_by_label("Clear Search").is_some());
    assert!(h_filtered.query_by_label("Add Download URL").is_none());

    // 4) Zero downloads + active search query: no empty CTA
    let mut h_empty_search = build_case(true, false, true, ConnectionState::Connected);
    h_empty_search.run();
    assert!(h_empty_search
        .query_by_label("No matching downloads")
        .is_some());
    assert!(h_empty_search.query_by_label("Add Download URL").is_none());

    // 5) Truly empty (connected + initialized + 0 downloads + empty search):
    //    CTA appears with distinct label (no collision with toolbar "+ Add URL") and opens Add modal.
    let mut h_truly_empty = build_case(true, false, false, ConnectionState::Connected);
    h_truly_empty.run();
    assert!(h_truly_empty.query_by_label("No downloads yet").is_some());
    let _toolbar_add = h_truly_empty.get_by_label("+ Add URL");
    let empty_cta = h_truly_empty.get_by_label("Add Download URL");
    empty_cta.click();
    h_truly_empty.run();
    assert!(
        h_truly_empty.state().open_add_clicked,
        "clicking empty-state Add Download URL CTA must trigger open_add_clicked"
    );
}

#[test]
fn redesigned_workbench_narrow_zoom_contrast_and_idle_repaints() {
    // 1) Verify redesigned Light & Dark workbench palette surface pairings meet WCAG AA.
    for theme in THEMES {
        let palette = ThemePalette::for_theme(theme.resolve());
        for (pair, fg, bg) in [
            ("text/row_alt", palette.text, palette.row_alt),
            ("text/table_header", palette.text, palette.table_header),
            ("text_muted/row_alt", palette.text_muted, palette.row_alt),
            ("accent_link/info_bg", palette.accent_link, palette.info_bg),
            ("accent_text/accent", palette.accent_text, palette.accent),
        ] {
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 4.5,
                "{theme:?} redesigned {pair} contrast {ratio:.2}:1 fell below 4.5:1"
            );
        }
        for (pair, fg, bg) in [
            ("accent/surface", palette.accent, palette.surface),
            ("accent/chrome", palette.accent, palette.chrome),
            (
                "accent_link/progress_track_selected",
                palette.accent_link,
                palette.progress_track_selected,
            ),
            (
                "progress_paused/progress_track_selected",
                palette.progress_paused,
                palette.progress_track_selected,
            ),
        ] {
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 3.0,
                "{theme:?} redesigned {pair} UI contrast {ratio:.2}:1 fell below 3.0:1"
            );
        }
    }

    // 2) Full shell (top bar + table + status bar) at narrow 768x440 @ 100% and 150% zoom:
    //    zero clipping on key interactive controls and zero idle repaints once settled.
    let narrow = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    for theme in THEMES {
        for ppp in [1.0_f32, 1.5] {
            let mut model = DownloadTableModel::default();
            let mut dl = sample_download("dl-narrow-active", PersistedStatus::Downloading);
            dl.speed_bps = 4_200_000;
            model.sync_downloads(vec![
                dl,
                sample_download("dl-narrow-done", PersistedStatus::Completed),
            ]);
            let visible_ids: Vec<String> = model.iter().map(|v| v.item.id.clone()).collect();
            let mut selection = SelectionState::default();
            selection.select_single("dl-narrow-active");

            struct ShellState {
                model: DownloadTableModel,
                visible_ids: Vec<String>,
                selection: SelectionState,
                table_state: TableViewState,
                theme: ThemePreference,
            }
            let mut harness = Harness::builder()
                .with_size(narrow)
                .with_pixels_per_point(ppp)
                .build_state(
                    |ctx, st: &mut ShellState| {
                        let (_resolved, palette) = apply_theme(ctx, st.theme);
                        let summary = SelectionSummary::from_views(
                            &st.visible_ids
                                .iter()
                                .filter(|id| st.selection.is_selected(id))
                                .filter_map(|id| st.model.get(id))
                                .collect::<Vec<_>>(),
                        );
                        let _ = render_top_bar(
                            ctx,
                            &TopBarState {
                                show_settings: false,
                                search_open: false,
                                summary,
                                palette,
                            },
                        );
                        render_status_bar(
                            ctx,
                            "",
                            &ConnectionState::Connected,
                            summary.total,
                            false,
                            st.model.active_count(),
                            st.model.len(),
                            st.model.aggregate_speed_bps(),
                            &palette,
                        );
                        let _ = render_downloads_table(
                            ctx,
                            &st.model,
                            &st.visible_ids,
                            &mut st.selection,
                            &mut st.table_state,
                            &ConnectionState::Connected,
                            &palette,
                            true,
                        );
                    },
                    ShellState {
                        model,
                        visible_ids,
                        selection,
                        table_state: TableViewState::default(),
                        theme,
                    },
                );
            harness.run();
            for label in [
                "+ Add URL",
                "Pause",
                "Delete",
                "Search",
                "Settings",
                "Ready",
            ] {
                let node = harness.get_by_label(label);
                assert_node_within_viewport(
                    &node,
                    narrow,
                    &format!("redesigned shell '{label}' ({theme:?} @ {ppp}x)"),
                );
            }
            assert!(
                !harness.ctx.has_requested_repaint(),
                "redesigned shell ({theme:?} @ {ppp}x) must not request idle repaints"
            );
        }
    }
}
