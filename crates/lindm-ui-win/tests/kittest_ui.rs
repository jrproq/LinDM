use std::collections::HashSet;
use std::path::PathBuf;

use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use lindm_client::{
    sanitize_disconnect_message, DownloadItem, DownloadTableModel, DownloadView, PairingRequest,
    RemoveMode, SettingsTab,
};
use lindm_core::{PersistedStatus, SegmentSnapshot, Settings};
use lindm_ui_win::state::{
    ConnectionState, PropertiesDraft, SelectionState, SettingsDraft, COMPLETION_WINDOW_MIN_HEIGHT,
    COMPLETION_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT, MAIN_WINDOW_MIN_WIDTH,
    PROGRESS_WINDOW_MIN_HEIGHT, PROGRESS_WINDOW_MIN_WIDTH,
};
use lindm_ui_win::theme::egui_theme::apply_theme;
use lindm_ui_win::theme::{contrast_ratio, Rgb, ThemePreference};
use lindm_ui_win::views::{
    render_completion_window, render_downloads_table, render_pairing_banner,
    render_progress_contents, render_properties_modal, render_remove_modal, render_settings_panel,
    render_status_bar, render_update_banner, RemoveModalState, SettingsViewState,
};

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

            for label in [
                "Open File",
                "Open Folder",
                "Close",
                "Never show this again",
            ] {
                let node = harness.get_by_label(label);
                assert_node_within_viewport(
                    &node,
                    size,
                    &format!("{label} ({theme:?} @ {ppp}x)"),
                );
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
                        let _ = render_update_banner(ctx, "0.4.7", &palette);
                        render_status_bar(
                            ctx,
                            "",
                            &ConnectionState::Connected,
                            0,
                            true,
                            1,
                            3,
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
                            daemon_version: Some("0.4.6"),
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
                assert_node_within_viewport(
                    &node,
                    size,
                    &format!("{label} ({theme:?} @ {ppp}x)"),
                );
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
                assert_node_within_viewport(
                    &node,
                    size,
                    &format!("{label} ({theme:?} @ {ppp}x)"),
                );
            }
        }
    }
}

#[test]
fn progress_view_fits_at_480x420_and_stops_animation_when_paused_or_failed() {
    let size = egui::vec2(PROGRESS_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_MIN_HEIGHT);
    let active_view = DownloadView::from_item(sample_download("dl-prog", PersistedStatus::Downloading));

    for theme in THEMES {
        for ppp in SCALE_FACTORS {
            let mut harness = Harness::builder()
                .with_size(size)
                .with_pixels_per_point(ppp)
                .build_state(
                    |ctx, state: &mut (DownloadView, ThemePreference)| {
                        let (_resolved, palette) = apply_theme(ctx, state.1);
                        let _ = render_progress_contents(ctx, &state.0, &palette, "dl-prog");
                    },
                    (active_view.clone(), theme),
                );
            harness.run();

            for label in ["Pause", "Cancel"] {
                let node = harness.get_by_label(label);
                assert_node_within_viewport(
                    &node,
                    size,
                    &format!("{label} ({theme:?} @ {ppp}x)"),
                );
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
                let _ = render_progress_contents(ctx, v, &palette, "dl-indet");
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
            let _ = render_progress_contents(ctx, v, &palette, "dl-indet-active");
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
                activated: Option<String>,
                theme: ThemePreference,
            }
            let state = TableState {
                model,
                visible_ids,
                selection: SelectionState::default(),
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
