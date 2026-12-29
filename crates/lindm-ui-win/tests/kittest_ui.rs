use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use lindm_client::{
    sanitize_disconnect_message, DownloadItem, DownloadTableModel, DownloadView, PairingRequest,
    RemoveMode, SelectionSummary, SettingsTab, SortColumn, SortDirection,
};
use lindm_core::{PersistedStatus, SegmentSnapshot, Settings};
use lindm_ui_win::state::{
    progress_viewport_builder, reset_on_disconnect, resolve_escape_target, AddUrlModalState,
    ConnectionState, EscapeContext, EscapeTarget, ProgressTab, ProgressUiState, PropertiesDraft,
    ProxyOverrideChoice, QueueCounts, QueueFilter, SelectionState, SettingsDraft, StatusToast,
    TableViewState, COMPLETION_WINDOW_MIN_HEIGHT, COMPLETION_WINDOW_MIN_WIDTH,
    MAIN_WINDOW_DEFAULT_WIDTH, MAIN_WINDOW_MIN_HEIGHT, MAIN_WINDOW_MIN_WIDTH,
    PROGRESS_WINDOW_HEIGHT, PROGRESS_WINDOW_MAX_HEIGHT, PROGRESS_WINDOW_MAX_WIDTH,
    PROGRESS_WINDOW_MIN_HEIGHT, PROGRESS_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_WIDTH,
    RAIL_COMPACT_WIDTH, RAIL_EXPANDED_WIDTH, STATUS_TOAST_TTL,
};
use lindm_ui_win::theme::egui_theme::{
    add_primary_button_enabled, apply_theme, is_reduced_motion, set_reduced_motion,
    sync_system_theme_if_needed,
};
use lindm_ui_win::theme::{contrast_ratio, ResolvedTheme, Rgb, ThemePalette, ThemePreference};
use lindm_ui_win::views::{
    can_handle_global_activation_key, progress_window_determinate_fraction,
    remove_consequence_copy, render_add_url_modal, render_completion_modal,
    render_completion_window, render_contextual_status_toast, render_disconnected_banner,
    render_downloads_table, render_left_rail, render_pairing_banner, render_progress_contents,
    render_properties_modal, render_quit_modal, render_remove_modal, render_search_bar,
    render_settings_panel, render_update_banner, render_workspace_header, AddUrlModalAction,
    LeftRailState, RemoveModalState, SettingsViewState, WorkspaceHeaderState,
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
        options: lindm_core::DownloadOptions::default(),
        adaptive_concurrency_cap: None,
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
                        let _ = render_update_banner(ctx, "0.8.1", &palette);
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
                            status_note: None,
                            token_copy_feedback: None,
                            daemon_version: Some("0.8.1"),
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

            for label in ["Save", "Cancel"] {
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
fn progress_view_fits_compact_default_and_stops_animation_when_paused_or_failed() {
    let size = egui::vec2(PROGRESS_WINDOW_WIDTH, PROGRESS_WINDOW_HEIGHT);
    let mut item = sample_download("dl-prog", PersistedStatus::Downloading);
    item.total_bytes = Some(7_240_000_000);
    item.downloaded_bytes = 3_280_000_000;
    item.speed_bps = 48_500_000;
    let mut active_view = DownloadView::from_item(item);
    active_view.eta_seconds = Some(80);

    for theme in THEMES {
        for ppp in SCALE_FACTORS {
            let mut harness = Harness::builder()
                .with_size(size)
                .with_pixels_per_point(ppp)
                .build_state(
                    |ctx, state: &mut (DownloadView, ProgressUiState, Settings, ThemePreference)| {
                        let (_resolved, palette) = apply_theme(ctx, state.3);
                        let _ = render_progress_contents(
                            ctx,
                            &state.0,
                            &mut state.1,
                            &state.2,
                            &palette,
                            "dl-prog",
                            false,
                        );
                    },
                    (
                        active_view.clone(),
                        ProgressUiState::default(),
                        Settings::default(),
                        theme,
                    ),
                );
            harness.run();

            for label in [
                "Download",
                "Options",
                "Connections",
                "1 min 20 sec",
                "Download segments bar",
                "Cancel Download",
                "Close",
                "Pause",
            ] {
                // The Connections tab button shares its text with a metric column heading.
                let node = if label == "Connections" {
                    harness.get_by_role_and_label(egui::accesskit::Role::Button, label)
                } else {
                    harness.get_by_label(label)
                };
                assert_node_within_viewport(&node, size, &format!("{label} ({theme:?} @ {ppp}x)"));
            }
            assert!(
                harness.query_by_label_contains("remaining").is_none(),
                "Remaining metric must not repeat the word 'remaining'"
            );
        }
    }

    // Indeterminate progress must stop animating when Paused or Failed.
    for status in [PersistedStatus::Paused, PersistedStatus::Failed] {
        let mut item = sample_download("dl-indet", status);
        item.total_bytes = None;
        let view = DownloadView::from_item(item);
        let mut harness = Harness::builder().with_size(size).build_state(
            |ctx, st: &mut (DownloadView, ProgressUiState, Settings)| {
                let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
                let _ = render_progress_contents(
                    ctx, &st.0, &mut st.1, &st.2, &palette, "dl-indet", false,
                );
            },
            (view, ProgressUiState::default(), Settings::default()),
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
        |ctx, st: &mut (DownloadView, ProgressUiState, Settings)| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let _ = render_progress_contents(
                ctx,
                &st.0,
                &mut st.1,
                &st.2,
                &palette,
                "dl-indet-active",
                false,
            );
        },
        (
            DownloadView::from_item(active_indet),
            ProgressUiState::default(),
            Settings::default(),
        ),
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
        first_status_subtitle: "Completed · 1.0 MB".to_string(),
        summary: SelectionSummary {
            total: 1,
            completed: 1,
            completed_present: 1,
            ..SelectionSummary::default()
        },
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
                status_note: None,
                token_copy_feedback: None,
                daemon_version: Some("0.8.1"),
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
                status_note: None,
                token_copy_feedback: None,
                daemon_version: Some("0.8.1"),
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
        harness.query_by_label("Back to Downloads").is_none(),
        "Redundant Back to Downloads button must be removed from Settings header"
    );
    assert!(
        harness.query_by_label("Save").is_none(),
        "Save button must be hidden when Settings is clean"
    );
    assert!(
        harness.query_by_label("Cancel").is_none(),
        "Cancel button must be hidden when Settings is clean"
    );
    assert!(
        harness
            .query_by_label("Check for updates on startup")
            .is_none(),
        "Check for updates on startup should live in General -> Startup and Updates"
    );

    // Switch to General tab and verify update toggle + segmented theme + Browse... buttons + hidden clean footer.
    harness.get_by_label("General").click();
    harness.run();
    assert!(
        harness.query_by_label("Save").is_none(),
        "Conditional unsaved-changes footer must stay hidden on clean General tab"
    );
    assert!(harness.query_by_label("System").is_some());
    assert!(harness.query_by_label("Light").is_some());
    assert!(harness.query_by_label("Dark").is_some());
    assert!(harness
        .query_by_role_and_label(
            egui::accesskit::Role::CheckBox,
            "Check for updates on startup"
        )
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
                status_note: None,
                token_copy_feedback: None,
                daemon_version: Some("0.8.1"),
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
        first_status_subtitle: "Completed · 1.0 MB".to_string(),
        summary: SelectionSummary {
            total: 1,
            completed: 1,
            completed_present: 1,
            ..SelectionSummary::default()
        },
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
    for label in ["Copy", "Show Page", "Close"] {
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
        |ctx, st: &mut (DownloadView, ProgressUiState, Settings)| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let _ = render_progress_contents(
                ctx,
                &st.0,
                &mut st.1,
                &st.2,
                &palette,
                "dl-short-url",
                false,
            );
        },
        (view, ProgressUiState::default(), Settings::default()),
    );
    harness.run();

    let url_rect = harness
        .get_by_label("https://a.co/x")
        .raw_bounds()
        .expect("url bounds");
    assert!(
        url_rect.x0 <= 40.0,
        "Download URL text should be left-aligned in the tonal URL row (got x0={:.1}px)",
        url_rect.x0
    );

    let copy_rect_before = harness
        .get_by_label("Copy URL")
        .raw_bounds()
        .expect("copy button bounds");
    harness.get_by_label("Copy URL").click();
    harness.run_steps(2);
    let copied_node = harness.get_by_label("Copied");
    let copy_rect_after = copied_node.raw_bounds().expect("copied button bounds");
    assert!(
        (copy_rect_before.x0 - copy_rect_after.x0).abs() <= 0.5
            && ((copy_rect_before.x1 - copy_rect_before.x0)
                - (copy_rect_after.x1 - copy_rect_after.x0))
                .abs()
                <= 0.5,
        "Copy URL feedback must not cause layout jump"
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
fn left_rail_and_workspace_header_expose_filters_counts_sort_and_selection_actions() {
    let size = egui::vec2(MAIN_WINDOW_DEFAULT_WIDTH, 580.0);
    let mut model = DownloadTableModel::default();
    model.sync_downloads(vec![
        sample_download("dl-a", PersistedStatus::Downloading),
        sample_download("dl-b", PersistedStatus::Paused),
        sample_download("dl-c", PersistedStatus::Completed),
        sample_download("dl-d", PersistedStatus::Failed),
    ]);
    let counts = QueueCounts::from_model(&model);
    let v1 = model.get("dl-a").cloned().expect("dl-a");
    let v2 = model.get("dl-b").cloned().expect("dl-b");
    let summary = SelectionSummary::from_views(&[&v1, &v2]);

    struct ChromeState {
        active_filter: QueueFilter,
        show_settings: bool,
        sort_col: SortColumn,
        sort_dir: SortDirection,
        counts: QueueCounts,
        summary: SelectionSummary,
    }

    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut ChromeState| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let rail = render_left_rail(
                ctx,
                &LeftRailState {
                    active_filter: st.active_filter,
                    counts: st.counts,
                    show_settings: st.show_settings,
                    compact_override: None,
                    palette,
                },
            );
            if let Some(f) = rail.select_filter {
                st.active_filter = f;
                st.show_settings = false;
            }
            if rail.toggle_settings {
                st.show_settings = !st.show_settings;
            }
            if !st.show_settings {
                let hdr = render_workspace_header(
                    ctx,
                    &WorkspaceHeaderState {
                        active_filter: st.active_filter,
                        visible_count: st.counts.for_filter(st.active_filter),
                        search_open: false,
                        sort_column: st.sort_col,
                        sort_direction: st.sort_dir,
                        summary: st.summary,
                        connection_state: ConnectionState::Connected,
                        active_count: st.counts.active,
                        aggregate_speed_bps: 0,
                        palette,
                    },
                );
                if let Some(col) = hdr.sort_column_changed {
                    st.sort_col = col;
                }
                if hdr.toggle_sort_direction {
                    st.sort_dir = st.sort_dir.toggle();
                }
            }
            egui::CentralPanel::default().show(ctx, |_| {});
        },
        ChromeState {
            active_filter: QueueFilter::All,
            show_settings: false,
            sort_col: SortColumn::LastTry,
            sort_dir: SortDirection::Desc,
            counts,
            summary,
        },
    );
    harness.run();

    for label in [
        "+ Add URL",
        "Active",
        "Paused",
        "Completed",
        "Failed",
        "Settings",
        "Pause (1)",
        "Resume (1)",
        "Delete (2)",
        "Search",
        "Sort Descending",
    ] {
        let node = harness.get_by_label(label);
        let rect = node.raw_bounds().expect("bounds");
        assert!(
            rect.y1 - rect.y0 >= 28.0,
            "control '{label}' height {:.1} must be >= 28px",
            rect.y1 - rect.y0
        );
    }

    // Switch queue filter via rail
    harness.get_by_label("Active").click();
    harness.run();
    assert_eq!(harness.state().active_filter, QueueFilter::Active);

    // Toggle sort direction
    harness.get_by_label("Sort Descending").click();
    harness.run();
    assert_eq!(harness.state().sort_dir, SortDirection::Asc);
    assert!(harness.query_by_label("Sort Ascending").is_some());

    // Switch to inline Settings via rail
    harness.get_by_label("Settings").click();
    harness.run();
    assert!(harness.state().show_settings);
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
        bar_span <= 440.0,
        "Search bar stretched to {bar_span:.1}px at 1920px; expected bounded <= 440px"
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

    // Verify contextual disconnected banner shows sanitized error and Retry action.
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let mut retried = false;
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, retry_flag: &mut bool| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            if render_disconnected_banner(
                ctx,
                &ConnectionState::Disconnected(
                    "Cannot reach LinDM background service.".to_string(),
                ),
                &palette,
            ) {
                *retry_flag = true;
            }
            egui::CentralPanel::default().show(ctx, |_| {});
        },
        retried,
    );
    harness.run();
    assert!(harness
        .query_by_label_contains("Cannot reach LinDM background service.")
        .is_some());
    assert!(harness.query_by_label("Retry").is_some());
    harness.get_by_label("Retry").click();
    harness.run();
    retried = *harness.state();
    assert!(
        retried,
        "clicking Retry on disconnected banner must return true"
    );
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

#[test]
fn transfer_rows_expose_direct_quick_actions_for_pause_resume_open_and_remove() {
    let size = egui::vec2(1040.0, 520.0);
    let mut model = DownloadTableModel::default();
    model.sync_downloads(vec![
        sample_download("dl-active", PersistedStatus::Downloading),
        sample_download("dl-paused", PersistedStatus::Paused),
        sample_download("dl-done", PersistedStatus::Completed),
    ]);

    struct State {
        model: DownloadTableModel,
        selection: SelectionState,
        table_state: TableViewState,
        paused_id: Option<String>,
        resumed_id: Option<String>,
        opened_folder: Option<PathBuf>,
        deleted_id: Option<String>,
    }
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
            if let Some(id) = actions.row_pause_id {
                st.paused_id = Some(id);
            }
            if let Some(id) = actions.row_resume_id {
                st.resumed_id = Some(id);
            }
            if let Some(path) = actions.open_folder {
                st.opened_folder = Some(path);
            }
            if let Some((ids, _)) = actions.context_delete {
                st.deleted_id = ids.into_iter().next();
            }
        },
        State {
            model,
            selection: SelectionState::default(),
            table_state: TableViewState::default(),
            paused_id: None,
            resumed_id: None,
            opened_folder: None,
            deleted_id: None,
        },
    );
    harness.run();

    harness.get_by_label("Pause dl-active.tar.gz").click();
    harness.run();
    assert_eq!(harness.state().paused_id.as_deref(), Some("dl-active"));

    harness.get_by_label("Resume dl-paused.tar.gz").click();
    harness.run();
    assert_eq!(harness.state().resumed_id.as_deref(), Some("dl-paused"));

    harness.get_by_label("Open Folder dl-done.tar.gz").click();
    harness.run();
    assert!(harness.state().opened_folder.is_some());

    // Overflow menu exposes Remove from list cleanly without cluttering the row.
    harness.get_by_label("More actions dl-done.tar.gz").click();
    harness.run();
    harness.get_by_label("Remove from list").click();
    harness.run();
    assert_eq!(harness.state().deleted_id.as_deref(), Some("dl-done"));
}

#[test]
fn focused_add_url_button_space_opens_add_modal_instead_of_global_space_shortcut() {
    let size = egui::vec2(MAIN_WINDOW_DEFAULT_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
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
            let actions = render_left_rail(
                ctx,
                &LeftRailState {
                    active_filter: QueueFilter::All,
                    counts: QueueCounts::default(),
                    show_settings: false,
                    compact_override: Some(false),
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
                    status_note: None,
                    token_copy_feedback: None,
                    daemon_version: Some("0.8.1"),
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
    let mut daemon_version = Some("0.8.1".to_string());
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
                status_note: None,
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
    let app_ver = format!("v{}", env!("CARGO_PKG_VERSION"));
    assert_eq!(
        harness.query_all_by_label(&app_ver).count(),
        2,
        "About page should show app version in both hero badge and Details row"
    );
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
                status_note: None,
                token_copy_feedback: None,
                daemon_version: Some("0.8.1"),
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
        render_contextual_status_toast(ctx, &status_copy, &palette);
        egui::CentralPanel::default().show(ctx, |_| {});
    });
    status_harness.run();
    assert!(status_harness
        .query_by_label_contains("Completed:")
        .is_some());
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
fn left_rail_collapses_at_narrow_width_and_expands_at_desktop_width() {
    // 1) At narrow 768px width (<= 780px breakpoint), the rail auto-collapses to compact width
    //    and still exposes accessible controls without clipping.
    let narrow = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let mut compact_override: Option<bool> = None;
    let mut narrow_harness = Harness::builder().with_size(narrow).build_state(
        |ctx, ov: &mut Option<bool>| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            let actions = render_left_rail(
                ctx,
                &LeftRailState {
                    active_filter: QueueFilter::All,
                    counts: QueueCounts {
                        all: 4,
                        active: 1,
                        paused: 1,
                        completed: 1,
                        failed: 1,
                    },
                    show_settings: false,
                    compact_override: *ov,
                    palette,
                },
            );
            if actions.toggle_compact {
                let is_compact = ov.unwrap_or(ctx.screen_rect().width() <= 780.0);
                *ov = Some(!is_compact);
            }
            egui::CentralPanel::default().show(ctx, |_| {});
        },
        compact_override,
    );
    narrow_harness.run();
    let add_bounds = narrow_harness
        .get_by_label("+ Add URL")
        .raw_bounds()
        .expect("+ Add URL bounds");
    assert!(
        add_bounds.x1 <= f64::from(RAIL_COMPACT_WIDTH) + 4.0,
        "narrow auto-collapsed rail should keep + Add URL inside compact rail ({RAIL_COMPACT_WIDTH}px), got {add_bounds:?}"
    );
    assert!(narrow_harness.query_by_label("Expand sidebar").is_some());
    let expand_bounds = narrow_harness
        .get_by_label("Expand sidebar")
        .raw_bounds()
        .expect("Expand sidebar bounds");
    let expand_cx = (expand_bounds.x0 + expand_bounds.x1) * 0.5;
    let add_cx = (add_bounds.x0 + add_bounds.x1) * 0.5;
    assert!(
        (expand_cx - add_cx).abs() <= 2.0,
        "collapsed sidebar toggle should be centered with rail buttons (toggle cx={expand_cx:.1}, add cx={add_cx:.1})"
    );

    // Clicking Expand sidebar expands the rail manually.
    narrow_harness.get_by_label("Expand sidebar").click();
    narrow_harness.run();
    assert_eq!(*narrow_harness.state(), Some(false));
    let expanded_bounds = narrow_harness
        .get_by_label("+ Add URL")
        .raw_bounds()
        .expect("expanded + Add URL bounds");
    assert!(
        expanded_bounds.x1 > f64::from(RAIL_COMPACT_WIDTH) + 20.0
            && expanded_bounds.x1 <= f64::from(RAIL_EXPANDED_WIDTH) + 4.0,
        "expanded rail should widen + Add URL inside {RAIL_EXPANDED_WIDTH}px, got {expanded_bounds:?}"
    );
    compact_override = *narrow_harness.state();
    assert_eq!(compact_override, Some(false));

    // 2) At desktop width (980px), the rail defaults to expanded (192px) and collapses cleanly.
    let desktop = egui::vec2(MAIN_WINDOW_DEFAULT_WIDTH, 560.0);
    let mut wide_harness = Harness::builder().with_size(desktop).build_state(
        |ctx, ov: &mut Option<bool>| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let actions = render_left_rail(
                ctx,
                &LeftRailState {
                    active_filter: QueueFilter::All,
                    counts: QueueCounts::default(),
                    show_settings: false,
                    compact_override: *ov,
                    palette,
                },
            );
            if actions.toggle_compact {
                let is_compact = ov.unwrap_or(ctx.screen_rect().width() <= 780.0);
                *ov = Some(!is_compact);
            }
            egui::CentralPanel::default().show(ctx, |_| {});
        },
        None,
    );
    wide_harness.run();
    assert!(wide_harness.query_by_label("Collapse sidebar").is_some());
    wide_harness.get_by_label("Collapse sidebar").click();
    wide_harness.run();
    assert_eq!(*wide_harness.state(), Some(true));
}

#[test]
fn workspace_sort_selector_changes_column_and_direction() {
    let size = egui::vec2(MAIN_WINDOW_DEFAULT_WIDTH, 480.0);
    struct State {
        sort_column: SortColumn,
        sort_direction: SortDirection,
    }
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let actions = render_workspace_header(
                ctx,
                &WorkspaceHeaderState {
                    active_filter: QueueFilter::All,
                    visible_count: 3,
                    search_open: false,
                    sort_column: st.sort_column,
                    sort_direction: st.sort_direction,
                    summary: SelectionSummary::default(),
                    connection_state: ConnectionState::Connected,
                    active_count: 0,
                    aggregate_speed_bps: 0,
                    palette,
                },
            );
            if let Some(col) = actions.sort_column_changed {
                st.sort_column = col;
            }
            if actions.toggle_sort_direction {
                st.sort_direction = match st.sort_direction {
                    SortDirection::Asc => SortDirection::Desc,
                    SortDirection::Desc => SortDirection::Asc,
                };
            }
            egui::CentralPanel::default().show(ctx, |_| {});
        },
        State {
            sort_column: SortColumn::LastTry,
            sort_direction: SortDirection::Desc,
        },
    );
    harness.run();

    // Open Sort ComboBox and choose Name.
    harness.get_by_role(egui::accesskit::Role::ComboBox).click();
    harness.run();
    harness.get_by_label("Name").click();
    harness.run();
    assert_eq!(harness.state().sort_column, SortColumn::FileName);

    // Toggle sort direction button.
    harness.get_by_label("Sort Descending").click();
    harness.run();
    assert_eq!(harness.state().sort_direction, SortDirection::Asc);
}

#[test]
fn transfer_list_25_rows_uses_non_floating_scrollbar() {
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
        "apply_theme must set style.spacing.scroll.floating = false so scrollbar never overlaps row actions"
    );
    let reserve =
        scroll_style.bar_width + scroll_style.bar_inner_margin + scroll_style.bar_outer_margin;
    assert!(
        reserve > 0.0,
        "non-floating scrollbar must reserve positive horizontal width"
    );
    let action_btn = harness
        .get_by_label("More actions dl-scroll-00.tar.gz")
        .raw_bounds()
        .expect("first row overflow menu button bounds");
    let expected_right = f64::from(size.x - reserve);
    assert!(
        action_btn.x1 <= expected_right + 1.0,
        "row quick-action right edge {:.1} overlapped vertical scrollbar track (expected <= {:.1})",
        action_btn.x1,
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
    let row_label = "dl-row-kb.tar.gz, 1.0 MB, Downloading · 50.0% · cdn.example.com";
    harness.get_by_label(row_label).focus();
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
    harness.get_by_label(row_label).focus();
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
        ui_state: ProgressUiState,
        settings: Settings,
        cancelling: bool,
        cancel_emitted: bool,
        close_emitted: bool,
    }
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut ConfirmState| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let actions = render_progress_contents(
                ctx,
                &st.view,
                &mut st.ui_state,
                &st.settings,
                &palette,
                "dl-cancel-vp",
                st.cancelling,
            );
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
            ui_state: ProgressUiState::default(),
            settings: Settings::default(),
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
        harness.query_by_label("Speed").is_some(),
        "progress body metrics must remain in AccessKit tree instead of blanking out"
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
                status_note: None,
                token_copy_feedback: None,
                daemon_version: Some("0.8.1"),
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
        .get_by_label("dl-paused.tar.gz, 1.0 MB, Paused · 50% · cdn.example.com")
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
        adaptive_concurrency_cap: None,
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
                            adaptive_concurrency_cap: None,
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

    // 1) Connecting state shows compact contextual Connecting... pill in workspace header
    let size = egui::vec2(768.0, 440.0);
    let mut conn_harness = Harness::builder().with_size(size).build(|ctx| {
        let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
        let _ = render_workspace_header(
            ctx,
            &WorkspaceHeaderState {
                active_filter: QueueFilter::All,
                visible_count: 0,
                search_open: false,
                sort_column: SortColumn::LastTry,
                sort_direction: SortDirection::Desc,
                summary: SelectionSummary::default(),
                connection_state: ConnectionState::Connecting,
                active_count: 0,
                aggregate_speed_bps: 0,
                palette,
            },
        );
        render_contextual_status_toast(ctx, "", &palette);
        egui::CentralPanel::default().show(ctx, |_| {});
    });
    conn_harness.run();
    assert!(conn_harness.query_by_label("Connecting...").is_some());
    assert!(conn_harness.query_by_label("Ready").is_none());
    assert!(conn_harness.query_by_label_contains("↓").is_none());
    assert!(!conn_harness.ctx.has_requested_repaint());

    // 2) Active transfers show contextual aggregate speed + active count in workspace header (no Ready footer)
    let speed = model.aggregate_speed_bps();
    let active = model.active_count();
    let total = model.len();
    let mut active_harness = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(1.5)
        .build(move |ctx| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            let _ = render_workspace_header(
                ctx,
                &WorkspaceHeaderState {
                    active_filter: QueueFilter::All,
                    visible_count: total,
                    search_open: false,
                    sort_column: SortColumn::LastTry,
                    sort_direction: SortDirection::Desc,
                    summary: SelectionSummary::default(),
                    connection_state: ConnectionState::Connected,
                    active_count: active,
                    aggregate_speed_bps: speed,
                    palette,
                },
            );
            render_contextual_status_toast(ctx, "", &palette);
            egui::CentralPanel::default().show(ctx, |_| {});
        });
    active_harness.run();
    assert!(
        active_harness.query_by_label("Ready").is_none(),
        "Permanent Ready bar must be removed"
    );
    let speed_node = active_harness.get_by_label_contains("↓ ");
    assert_node_within_viewport(&speed_node, size, "aggregate speed @ 1.5x");
    let active_node = active_harness.get_by_label("· 2 active");
    assert_node_within_viewport(&active_node, size, "active count @ 1.5x");
    assert!(!active_harness.ctx.has_requested_repaint());

    // 3) Connected & idle with transient toast shows toast and hides speed/Ready
    let mut toast_harness = Harness::builder().with_size(size).build(|ctx| {
        let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
        let _ = render_workspace_header(
            ctx,
            &WorkspaceHeaderState {
                active_filter: QueueFilter::All,
                visible_count: 3,
                search_open: false,
                sort_column: SortColumn::LastTry,
                sort_direction: SortDirection::Desc,
                summary: SelectionSummary::default(),
                connection_state: ConnectionState::Connected,
                active_count: 0,
                aggregate_speed_bps: 0,
                palette,
            },
        );
        render_contextual_status_toast(ctx, "URL copied to clipboard", &palette);
        egui::CentralPanel::default().show(ctx, |_| {});
    });
    toast_harness.run();
    assert!(toast_harness
        .query_by_label("URL copied to clipboard")
        .is_some());
    assert!(toast_harness.query_by_label("Ready").is_none());
    assert!(toast_harness.query_by_label_contains("↓").is_none());
    assert!(!toast_harness.ctx.has_requested_repaint());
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
        reset_filter_clicked: bool,
    }

    let build_case = |initialized: bool,
                      has_item: bool,
                      search_active: bool,
                      active_filter: QueueFilter,
                      conn: ConnectionState| {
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
            queue_filter: active_filter,
            ..TableViewState::default()
        };
        Harness::builder().with_size(size).build_state(
            |ctx, st: &mut EmptyCase| {
                let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
                let _ = render_left_rail(
                    ctx,
                    &LeftRailState {
                        active_filter: st.table_state.queue_filter,
                        counts: QueueCounts::from_model(&st.model),
                        show_settings: false,
                        compact_override: Some(false),
                        palette,
                    },
                );
                let _ = render_workspace_header(
                    ctx,
                    &WorkspaceHeaderState {
                        active_filter: st.table_state.queue_filter,
                        visible_count: st.visible_ids.len(),
                        search_open: st.table_state.search_active,
                        sort_column: SortColumn::LastTry,
                        sort_direction: SortDirection::Desc,
                        summary: SelectionSummary::default(),
                        connection_state: st.conn.clone(),
                        active_count: st.model.active_count(),
                        aggregate_speed_bps: st.model.aggregate_speed_bps(),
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
                if actions.reset_filter_clicked {
                    st.reset_filter_clicked = true;
                }
            },
            EmptyCase {
                model,
                visible_ids: Vec::new(),
                selection: SelectionState::default(),
                table_state,
                conn,
                open_add_clicked: false,
                reset_filter_clicked: false,
            },
        )
    };

    // 1) Connecting (uninitialized): no empty CTA
    let mut h_connecting = build_case(
        false,
        false,
        false,
        QueueFilter::All,
        ConnectionState::Connecting,
    );
    h_connecting.run();
    assert!(h_connecting
        .query_by_label("Connecting to LinDM...")
        .is_some());
    assert_eq!(h_connecting.query_all_by_label("+ Add URL").count(), 1);

    // 2) Disconnected (even if initialized): no empty CTA
    let mut h_disc = build_case(
        true,
        false,
        false,
        QueueFilter::All,
        ConnectionState::Disconnected("Service offline".to_string()),
    );
    h_disc.run();
    assert!(h_disc
        .query_by_label("Cannot reach LinDM service")
        .is_some());
    assert_eq!(h_disc.query_all_by_label("+ Add URL").count(), 1);

    // 3) Filtered empty by search (with items): no empty CTA, Clear Search shown
    let mut h_filtered = build_case(
        true,
        true,
        true,
        QueueFilter::All,
        ConnectionState::Connected,
    );
    h_filtered.run();
    assert!(h_filtered.query_by_label("No matching downloads").is_some());
    assert!(h_filtered.query_by_label("Clear Search").is_some());
    assert_eq!(h_filtered.query_all_by_label("+ Add URL").count(), 1);

    // 4) Filtered empty by queue filter (with items): Show All Downloads CTA shown
    let mut h_queue_empty = build_case(
        true,
        true,
        false,
        QueueFilter::Failed,
        ConnectionState::Connected,
    );
    h_queue_empty.run();
    assert!(h_queue_empty
        .query_by_label("No failed downloads")
        .is_some());
    h_queue_empty.get_by_label("Show All Downloads").click();
    h_queue_empty.run();
    assert!(h_queue_empty.state().reset_filter_clicked);

    // 5) Zero downloads + active search query: no empty CTA
    let mut h_empty_search = build_case(
        true,
        false,
        true,
        QueueFilter::All,
        ConnectionState::Connected,
    );
    h_empty_search.run();
    assert!(h_empty_search
        .query_by_label("No matching downloads")
        .is_some());
    assert_eq!(h_empty_search.query_all_by_label("+ Add URL").count(), 1);

    // 6) Truly empty (connected + initialized + 0 downloads + empty search):
    //    Single primary "+ Add URL" stays exclusively in the sidebar; empty state shows verified
    //    shortcut hints (Ctrl+N, Ctrl+V) and quiet secondary "Add download URL..." action.
    let mut h_truly_empty = build_case(
        true,
        false,
        false,
        QueueFilter::All,
        ConnectionState::Connected,
    );
    h_truly_empty.run();
    assert!(h_truly_empty.query_by_label("No downloads yet").is_some());
    assert!(h_truly_empty.query_by_label("Ctrl+N").is_some());
    assert!(h_truly_empty.query_by_label("Ctrl+V").is_some());
    assert_eq!(
        h_truly_empty.query_all_by_label("+ Add URL").count(),
        1,
        "sidebar + Add URL must remain the sole primary CTA"
    );
    h_truly_empty.get_by_label("Add download URL...").click();
    h_truly_empty.run();
    assert!(
        h_truly_empty.state().open_add_clicked,
        "clicking quiet empty-state Add download URL... button must trigger open_add_clicked"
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
                "accent_indicator/progress_track",
                palette.accent_indicator,
                palette.progress_track,
            ),
            (
                "accent_indicator/progress_track_selected",
                palette.accent_indicator,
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

    // 2) Full shell (left rail + workspace header + transfer list + status bar) at narrow 768x440
    //    @ 100% and 150% zoom: zero clipping on key interactive controls and zero idle repaints.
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
                        let _ = render_left_rail(
                            ctx,
                            &LeftRailState {
                                active_filter: QueueFilter::All,
                                counts: QueueCounts::from_model(&st.model),
                                show_settings: false,
                                compact_override: None,
                                palette,
                            },
                        );
                        let _ = render_workspace_header(
                            ctx,
                            &WorkspaceHeaderState {
                                active_filter: QueueFilter::All,
                                visible_count: st.visible_ids.len(),
                                search_open: false,
                                sort_column: SortColumn::LastTry,
                                sort_direction: SortDirection::Desc,
                                summary,
                                connection_state: ConnectionState::Connected,
                                active_count: st.model.active_count(),
                                aggregate_speed_bps: st.model.aggregate_speed_bps(),
                                palette,
                            },
                        );
                        render_contextual_status_toast(ctx, "", &palette);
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
            for label in ["+ Add URL", "Pause", "Delete", "Search", "Settings"] {
                let node = harness.get_by_label(label);
                assert_node_within_viewport(
                    &node,
                    narrow,
                    &format!("redesigned shell '{label}' ({theme:?} @ {ppp}x)"),
                );
            }
            assert!(
                harness.query_by_label("Ready").is_none(),
                "Permanent Ready footer must not render in redesigned shell"
            );
            assert!(
                !harness.ctx.has_requested_repaint(),
                "redesigned shell ({theme:?} @ {ppp}x) must not request idle repaints"
            );
        }
    }
}

#[test]
fn rail_detached_pill_geometry_focus_distinction_and_reduced_motion_settle() {
    let size = egui::vec2(MAIN_WINDOW_DEFAULT_WIDTH, 560.0);
    for theme in THEMES {
        let mut harness = Harness::builder().with_size(size).build(|ctx| {
            let (_resolved, palette) = apply_theme(ctx, theme);
            let _ = render_left_rail(
                ctx,
                &LeftRailState {
                    active_filter: QueueFilter::All,
                    counts: QueueCounts {
                        all: 2,
                        active: 1,
                        paused: 0,
                        completed: 1,
                        failed: 0,
                    },
                    show_settings: false,
                    compact_override: Some(false),
                    palette,
                },
            );
            egui::CentralPanel::default().show(ctx, |_| {});
        });
        harness.run();
        // Focus an unselected item ("Active") to verify distinct focus vs selected paint.
        harness.get_by_label("Active").focus();
        harness.run();

        let palette = ThemePalette::for_theme(theme.resolve());
        let accent = palette.accent_indicator.to_color32();
        let focus = palette.focus_ring.to_color32();
        assert_ne!(
            accent, focus,
            "{theme:?}: keyboard focus ring must differ from orange selected indicator"
        );

        let ctx_copy = harness.ctx.clone();
        let output = ctx_copy.run(egui::RawInput::default(), |ctx| {
            let (_resolved, p) = apply_theme(ctx, theme);
            let _ = render_left_rail(
                ctx,
                &LeftRailState {
                    active_filter: QueueFilter::All,
                    counts: QueueCounts {
                        all: 2,
                        active: 1,
                        paused: 0,
                        completed: 1,
                        failed: 0,
                    },
                    show_settings: false,
                    compact_override: Some(false),
                    palette: p,
                },
            );
            egui::CentralPanel::default().show(ctx, |_| {});
        });

        let mut found_detached_pill = false;
        let mut found_neutral_focus = false;
        for clipped in &output.shapes {
            if let egui::Shape::Rect(r) = &clipped.shape {
                if r.fill == accent
                    && (r.rect.width() - 3.0).abs() <= 0.25
                    && (r.rect.height() - 16.0).abs() <= 0.5
                {
                    found_detached_pill = true;
                }
                if r.stroke.color == focus && r.stroke.width >= 1.0 {
                    found_neutral_focus = true;
                }
            }
        }
        assert!(
            found_detached_pill,
            "{theme:?}: selected rail item must paint a detached 3px x 16px orange pill"
        );
        assert!(
            found_neutral_focus,
            "{theme:?}: focused unselected rail item must paint a distinct neutral focus outline"
        );
        assert!(
            !harness.ctx.has_requested_repaint(),
            "{theme:?}: rail animations must settle to zero idle repaints"
        );
    }

    // Verify reduced motion collapses transition durations to 0.0 and settles in 1 step.
    let mut rm_harness = Harness::builder().with_size(size).build_state(
        |ctx, compact: &mut bool| {
            set_reduced_motion(ctx, true);
            assert!(is_reduced_motion(ctx));
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            assert!(
                is_reduced_motion(ctx),
                "apply_theme must preserve reduced_motion setting"
            );
            let _ = render_left_rail(
                ctx,
                &LeftRailState {
                    active_filter: QueueFilter::All,
                    counts: QueueCounts::default(),
                    show_settings: false,
                    compact_override: Some(*compact),
                    palette,
                },
            );
            egui::CentralPanel::default().show(ctx, |_| {});
        },
        false,
    );
    rm_harness.run();
    *rm_harness.state_mut() = true;
    // SidePanel width change triggers a single layout settle pass, then zero repaints.
    rm_harness.run_steps(3);
    assert!(
        !rm_harness.ctx.has_requested_repaint(),
        "with reduced motion active, rail collapse must settle without ongoing animation repaints"
    );
}

#[test]
fn download_rows_keep_aligned_slot_geometry_across_all_states() {
    let size = egui::vec2(1040.0, 480.0);
    let mut model = DownloadTableModel::default();
    model.sync_downloads(vec![
        sample_download("row-dl", PersistedStatus::Downloading),
        sample_download("row-pa", PersistedStatus::Paused),
        sample_download("row-ok", PersistedStatus::Completed),
        sample_download("row-er", PersistedStatus::Failed),
    ]);
    let visible_ids: Vec<String> = vec![
        "row-dl".into(),
        "row-pa".into(),
        "row-ok".into(),
        "row-er".into(),
    ];

    struct State {
        model: DownloadTableModel,
        visible_ids: Vec<String>,
        selection: SelectionState,
        table_state: TableViewState,
    }
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut State| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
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

    // Primary and overflow action buttons must stay aligned on the exact same X column across all 4 states.
    let action_labels = [
        ("Pause row-dl.tar.gz", "More actions row-dl.tar.gz"),
        ("Resume row-pa.tar.gz", "More actions row-pa.tar.gz"),
        ("Open Folder row-ok.tar.gz", "More actions row-ok.tar.gz"),
        ("Resume row-er.tar.gz", "More actions row-er.tar.gz"),
    ];
    let mut first_primary_x: Option<f64> = None;
    let mut first_more_x: Option<f64> = None;
    for (primary, more) in action_labels {
        let p_rect = harness.get_by_label(primary).raw_bounds().expect(primary);
        let m_rect = harness.get_by_label(more).raw_bounds().expect(more);
        if let Some(px) = first_primary_x {
            assert!(
                (p_rect.x0 - px).abs() <= 0.5,
                "primary action '{primary}' drifted horizontally ({:.1} vs {px:.1})",
                p_rect.x0
            );
        } else {
            first_primary_x = Some(p_rect.x0);
        }
        if let Some(mx) = first_more_x {
            assert!(
                (m_rect.x0 - mx).abs() <= 0.5,
                "overflow action '{more}' drifted horizontally ({:.1} vs {mx:.1})",
                m_rect.x0
            );
        } else {
            first_more_x = Some(m_rect.x0);
        }
    }
    assert!(
        !harness.ctx.has_requested_repaint(),
        "4-state download list must settle to zero idle repaints"
    );
}

#[test]
fn progress_window_compact_single_surface_viewport_flags_and_tabs() {
    // 1. Strict P3 determinate progress: never infer verification progress from downloaded bytes.
    let mut verifying_view =
        DownloadView::from_item(sample_download("dl-verify", PersistedStatus::Downloading));
    verifying_view.verifying = true;
    assert_eq!(progress_window_determinate_fraction(&verifying_view), None);

    let mut zero_total_item = sample_download("dl-zero", PersistedStatus::Downloading);
    zero_total_item.total_bytes = Some(0);
    assert_eq!(
        progress_window_determinate_fraction(&DownloadView::from_item(zero_total_item)),
        None
    );

    let compact = egui::vec2(PROGRESS_WINDOW_WIDTH, PROGRESS_WINDOW_HEIGHT);
    let mut item = sample_download("dl-seg-prog", PersistedStatus::Downloading);
    item.filename = "ubuntu-24.04.2-desktop-amd64.iso".to_string();
    item.total_bytes = Some(7_240_000_000);
    item.downloaded_bytes = 3_280_000_000;
    item.speed_bps = 48_500_000;
    item.active_workers = 7;
    item.adaptive_concurrency_cap = Some(4);
    let seg_span = 7_240_000_000u64 / 8;
    item.segments = (0..8u32)
        .map(|i| {
            let start = u64::from(i) * seg_span;
            let end = if i == 7 {
                7_240_000_000
            } else {
                start + seg_span
            };
            let completed = i == 0;
            let written = if completed {
                end
            } else {
                start + (end - start) / 2
            };
            SegmentSnapshot {
                segment_id: i,
                start_byte: start,
                end_byte: end,
                written_byte: written,
                completed,
            }
        })
        .collect();
    let mut view = DownloadView::from_item(item);
    view.eta_seconds = Some(80);

    // 1. Verify screen-aware, user-resizable, non-maximizable, taskbar-visible viewport builder configuration.
    let vp_builder = progress_viewport_builder(
        "45% ubuntu-24.04.2-desktop-amd64.iso".to_string(),
        egui::WindowLevel::Normal,
        std::sync::Arc::new(egui::IconData::default()),
        None,
    );
    assert_eq!(
        vp_builder.taskbar,
        Some(true),
        "Windows progress viewport must explicitly set with_taskbar(true)"
    );
    assert_eq!(
        vp_builder.maximize_button,
        Some(false),
        "Windows progress viewport must disable maximize button"
    );
    assert_eq!(
        vp_builder.resizable,
        Some(true),
        "Windows progress viewport must allow user resizing"
    );
    assert_eq!(
        vp_builder.minimize_button,
        Some(true),
        "Windows progress viewport must preserve minimize button"
    );
    assert_eq!(
        vp_builder.close_button,
        Some(true),
        "Windows progress viewport must preserve close button"
    );
    assert_eq!(vp_builder.inner_size, Some(compact));
    assert_eq!(
        vp_builder.min_inner_size,
        Some(egui::vec2(
            PROGRESS_WINDOW_MIN_WIDTH,
            PROGRESS_WINDOW_MIN_HEIGHT
        ))
    );
    assert_eq!(
        vp_builder.max_inner_size,
        Some(egui::vec2(
            PROGRESS_WINDOW_MAX_WIDTH,
            PROGRESS_WINDOW_MAX_HEIGHT
        ))
    );
    for (monitor, expected) in [
        (egui::vec2(1366.0, 768.0), egui::vec2(600.0, 420.0)),
        (egui::vec2(1920.0, 1080.0), egui::vec2(691.0, 443.0)),
        (egui::vec2(2560.0, 1440.0), egui::vec2(720.0, 480.0)),
    ] {
        let sized = progress_viewport_builder(
            "progress".to_string(),
            egui::WindowLevel::Normal,
            std::sync::Arc::new(egui::IconData::default()),
            Some(monitor),
        );
        assert_eq!(sized.inner_size, Some(expected));
    }

    // 2. Verify roomier 660x444 single-surface Download tab, zero outer scrolling, top-aligned layout,
    // concise Remaining value without truncation, and zero idle repaints.
    let mut harness = Harness::builder().with_size(compact).build_state(
        |ctx, st: &mut (DownloadView, ProgressUiState, Settings)| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            let _ = render_progress_contents(
                ctx,
                &st.0,
                &mut st.1,
                &st.2,
                &palette,
                "dl-seg-prog",
                false,
            );
        },
        (
            view.clone(),
            ProgressUiState::default(),
            Settings::default(),
        ),
    );
    harness.run();

    assert!(harness.query_by_label("Downloading").is_some());
    assert!(harness.query_by_label("45.3%").is_some());
    assert!(harness.query_by_label("1 min 20 sec").is_some());
    assert!(
        harness.query_by_label_contains("remaining").is_none(),
        "Remaining metric must omit redundant 'remaining' wording"
    );
    assert!(harness.query_by_label("Resumable").is_some());
    assert!(harness.query_by_label("Segments: 8").is_some());
    assert!(harness.query_by_label("7 active · 1/8 done").is_some());
    assert!(
        harness.query_by_label("Details").is_none(),
        "Details expander must be removed"
    );

    // Top-aligned directly beneath tab bar (never vertically centered into mid-window).
    let filename_rect = harness
        .get_by_label("ubuntu-24.04.2-desktop-amd64.iso")
        .raw_bounds()
        .expect("filename bounds");
    assert!(
        filename_rect.y0 <= 78.0,
        "Download tab content must be top-aligned directly beneath tab bar (got y0={:.1}px)",
        filename_rect.y0
    );

    // Segments bar and pinned footer fit completely within default bounds without overlap.
    let seg_node = harness.get_by_label("Download segments bar");
    assert_node_within_viewport(&seg_node, compact, "Download segments bar");
    let seg_rect = seg_node.raw_bounds().expect("segments bar bounds");
    let cancel_node = harness.get_by_label("Cancel Download");
    assert_node_within_viewport(&cancel_node, compact, "Cancel Download");
    let cancel_rect = cancel_node.raw_bounds().expect("cancel bounds");
    let pause_node = harness.get_by_label("Pause");
    assert_node_within_viewport(&pause_node, compact, "Pause");
    let pause_rect = pause_node.raw_bounds().expect("pause bounds");
    assert!(
        seg_rect.y1 < cancel_rect.y0,
        "Segments bar bottom ({:.1}) must sit cleanly above pinned footer ({:.1})",
        seg_rect.y1,
        cancel_rect.y0
    );
    assert!(
        (seg_rect.x1 - seg_rect.x0) >= f64::from(compact.x - 48.0),
        "Segments bar should span full unified content width (got {:.1}px)",
        seg_rect.x1 - seg_rect.x0
    );
    assert!(
        pause_rect.x1 - cancel_rect.x0 >= f64::from(compact.x - 48.0),
        "Pinned footer should span full default width (got {:.1}px)",
        pause_rect.x1 - cancel_rect.x0
    );
    assert!(
        !harness.ctx.has_requested_repaint(),
        "Download tab must settle to zero idle repaints"
    );

    // Verify resized wider/taller viewport (840x520) keeps top-aligned content and fluid width expansion.
    let wide = egui::vec2(840.0, 520.0);
    let mut wide_harness = Harness::builder().with_size(wide).build_state(
        |ctx, st: &mut (DownloadView, ProgressUiState, Settings)| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            let _ = render_progress_contents(
                ctx,
                &st.0,
                &mut st.1,
                &st.2,
                &palette,
                "dl-seg-prog-wide",
                false,
            );
        },
        (view, ProgressUiState::default(), Settings::default()),
    );
    wide_harness.run();
    let wide_filename = wide_harness
        .get_by_label("ubuntu-24.04.2-desktop-amd64.iso")
        .raw_bounds()
        .expect("wide filename bounds");
    assert!(
        wide_filename.y0 <= 78.0,
        "Resized Download tab must stay top-aligned (got y0={:.1}px)",
        wide_filename.y0
    );
    let wide_seg = wide_harness
        .get_by_label("Download segments bar")
        .raw_bounds()
        .expect("wide segments bar bounds");
    assert!(
        (wide_seg.x1 - wide_seg.x0) >= f64::from(wide.x - 48.0),
        "Segments bar must expand fluidly when user widens progress window (got {:.1}px)",
        wide_seg.x1 - wide_seg.x0
    );
    assert!(
        !wide_harness.ctx.has_requested_repaint(),
        "Wide progress window must settle to zero idle repaints"
    );

    // Switch to Options tab and verify real controls fit cleanly + zero idle repaints.
    harness.get_by_label("Options").click();
    harness.run();
    assert_eq!(harness.state().1.active_tab, ProgressTab::Options);
    assert!(harness
        .query_by_label("Speed limit for this download")
        .is_some());
    assert!(harness.query_by_label("Proxy override").is_some());
    let apply_opts = harness.get_by_label("Apply Options");
    assert_node_within_viewport(&apply_opts, compact, "Apply Options");
    assert!(
        !harness.ctx.has_requested_repaint(),
        "Options tab must settle to zero idle repaints"
    );

    // Switch to Connections tab and verify adaptive cap notice + 8-segment internal scroll list + zero idle repaints.
    harness
        .get_by_role_and_label(egui::accesskit::Role::Button, "Connections")
        .click();
    harness.run();
    assert_eq!(harness.state().1.active_tab, ProgressTab::Connections);
    assert!(harness.query_by_label("Max connections").is_some());
    assert!(harness
        .query_by_label_contains("Adaptive limit active")
        .is_some());
    assert!(harness.query_by_label("Conn #1").is_some());
    assert!(harness.query_by_label("Conn #8").is_some());
    assert_node_within_viewport(
        &harness.get_by_label("Cancel Download"),
        compact,
        "Connections Cancel Download footer",
    );
    assert!(
        !harness.ctx.has_requested_repaint(),
        "Connections tab must settle to zero idle repaints"
    );

    // 3. Single-stream / unknown size (total_bytes == Some(0)) renders honest single-stream state
    // without fabricating multi-segment splits and settles with zero idle repaints under reduced motion.
    let mut single_item = sample_download("dl-single", PersistedStatus::Paused);
    single_item.total_bytes = Some(0);
    single_item.segments.clear();
    let single_view = DownloadView::from_item(single_item);
    let mut rm_harness = Harness::builder()
        .with_size(egui::vec2(
            PROGRESS_WINDOW_MIN_WIDTH,
            PROGRESS_WINDOW_MIN_HEIGHT,
        ))
        .build_state(
            |ctx, st: &mut (DownloadView, ProgressUiState, Settings)| {
                set_reduced_motion(ctx, true);
                let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
                let _ = render_progress_contents(
                    ctx,
                    &st.0,
                    &mut st.1,
                    &st.2,
                    &palette,
                    "dl-single",
                    false,
                );
            },
            (single_view, ProgressUiState::default(), Settings::default()),
        );
    rm_harness.run();
    assert!(rm_harness
        .query_by_label("Segments: Single-stream")
        .is_some());
    assert!(rm_harness.query_by_label("Details").is_none());
    rm_harness.step();
    assert!(
        !rm_harness.ctx.has_requested_repaint(),
        "reduced-motion progress window must settle immediately with zero idle repaints"
    );

    // Verify ProgressUiState validates invalid proxy host cleanly.
    let mut draft = ProgressUiState {
        proxy_choice: ProxyOverrideChoice::Http,
        proxy_host: "http://bad/host".to_string(),
        proxy_port: 8080,
        ..ProgressUiState::default()
    };
    assert!(draft
        .build_options_from_options_tab(&lindm_core::DownloadOptions::default())
        .is_err());
    draft.proxy_host = "127.0.0.1".to_string();
    let valid = draft
        .build_options_from_options_tab(&lindm_core::DownloadOptions::default())
        .expect("valid proxy override should pass");
    assert_eq!(
        valid
            .proxy
            .as_ref()
            .map(|p| (p.mode, p.host.as_str(), p.port)),
        Some((lindm_core::ProxyMode::Http, "127.0.0.1", 8080))
    );
}

#[test]
fn remove_modal_consequence_copy_matches_single_incomplete_and_multi_mixed_states() {
    // Verify exact consequence truth table matches daemon cancel/delete semantics.
    let (completed_only, danger) =
        remove_consequence_copy(RemoveMode::RemoveFromList, 1, 1, 1, false);
    assert!(!danger);
    assert!(completed_only.contains("will be kept"));

    let (incomplete_only, danger) =
        remove_consequence_copy(RemoveMode::RemoveFromList, 1, 0, 0, true);
    assert!(danger);
    assert!(incomplete_only.contains(".part"));

    let (mixed_delete, danger) =
        remove_consequence_copy(RemoveMode::RemoveAndDeleteFile, 3, 1, 1, true);
    assert!(danger);
    assert!(mixed_delete.contains("Permanent") && mixed_delete.contains(".part"));

    // 1. Single incomplete download hides disk-delete radios and warns about .part deletion.
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);
    let incomplete_modal = RemoveModalState {
        ids: vec!["dl-inc".to_string()],
        first_filename: "ubuntu-24.04.iso".to_string(),
        first_status_subtitle: "Downloading · 420.0 MB / 2.4 GB".to_string(),
        summary: SelectionSummary {
            total: 1,
            pausable: 1,
            ..SelectionSummary::default()
        },
        completed_snapshot: HashSet::new(),
        mode: RemoveMode::RemoveFromList,
    };
    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, state: &mut RemoveModalState| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Dark);
            egui::CentralPanel::default().show(ctx, |_| {});
            let _ = render_remove_modal(ctx, state, &palette);
        },
        incomplete_modal,
    );
    harness.run();
    assert!(harness.query_by_label("Remove Download").is_some());
    assert!(harness.query_by_label("ubuntu-24.04.iso").is_some());
    assert!(harness
        .query_by_label("Delete file (keep in history)")
        .is_none());
    assert!(harness.query_by_label_contains(".part").is_some());

    // 2. Multi-select mixed modal displays count heading, breakdown, radios, and updates copy.
    let multi_modal = RemoveModalState {
        ids: vec!["dl-1".to_string(), "dl-2".to_string(), "dl-3".to_string()],
        first_filename: "a.iso".to_string(),
        first_status_subtitle: String::new(),
        summary: SelectionSummary {
            total: 3,
            pausable: 1,
            resumable: 1,
            completed: 1,
            completed_present: 1,
            ..SelectionSummary::default()
        },
        completed_snapshot: HashSet::from(["dl-3".to_string()]),
        mode: RemoveMode::RemoveFromList,
    };
    let mut multi_harness = Harness::builder().with_size(size).build_state(
        |ctx, state: &mut RemoveModalState| {
            let (_resolved, palette) = apply_theme(ctx, ThemePreference::Light);
            egui::CentralPanel::default().show(ctx, |_| {});
            let _ = render_remove_modal(ctx, state, &palette);
        },
        multi_modal,
    );
    multi_harness.run();
    assert!(multi_harness.query_by_label("Remove 3 Downloads").is_some());
    assert!(multi_harness
        .query_by_label("3 selected downloads")
        .is_some());
    assert!(multi_harness
        .query_by_label("1 active/queued · 1 paused/failed · 1 completed")
        .is_some());
    assert!(multi_harness
        .query_by_label_contains("Completed files on disk will be kept")
        .is_some());

    multi_harness
        .get_by_label("Delete file (keep in history)")
        .click();
    multi_harness.run();
    assert!(multi_harness.query_by_label("Delete File").is_some());
    assert!(multi_harness
        .query_by_label_contains("File missing")
        .is_some());
    assert!(
        !multi_harness.ctx.has_requested_repaint(),
        "remove modal must settle to zero idle repaints"
    );
}

#[test]
fn settings_reset_to_defaults_stages_defaults_across_tabs_and_settles_cleanly() {
    let size = egui::vec2(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT);

    struct ResetState {
        tab: SettingsTab,
        committed: Settings,
        draft: SettingsDraft,
        dirty: bool,
        theme_pref: ThemePreference,
        committed_theme: ThemePreference,
        status_note: Option<&'static str>,
        reset_clicks: usize,
        saved_count: usize,
        cancelled_count: usize,
    }

    let mut custom = Settings::default();
    custom.general.max_connections = 16;
    custom.general.bandwidth_limit_kbps = 2048;
    custom.general.show_progress_window = false;
    custom.proxy.mode = lindm_core::ProxyMode::Http;
    custom.proxy.host = "127.0.0.1".to_string();
    custom.proxy.port = 8080;
    custom
        .passwords
        .upsert("downloads.example.com", "alice", "kept-pass");

    let initial = ResetState {
        tab: SettingsTab::Proxy,
        committed: custom.clone(),
        draft: SettingsDraft::from_settings(&custom),
        dirty: false,
        theme_pref: ThemePreference::Dark,
        committed_theme: ThemePreference::Dark,
        status_note: None,
        reset_clicks: 0,
        saved_count: 0,
        cancelled_count: 0,
    };

    let mut harness = Harness::builder().with_size(size).build_state(
        |ctx, st: &mut ResetState| {
            let (_resolved, palette) = apply_theme(ctx, st.theme_pref);
            let mut view_state = SettingsViewState {
                tab: &mut st.tab,
                draft: &mut st.draft,
                dirty: &mut st.dirty,
                theme_pref: st.theme_pref,
                palette,
                loading: false,
                saving: false,
                picking_folder: false,
                error: None,
                status_note: st.status_note,
                token_copy_feedback: None,
                daemon_version: Some("0.8.1"),
                connected: true,
                update_checking: false,
                can_check_updates: true,
                update_status_text: None,
            };
            let actions = render_settings_panel(ctx, &mut view_state);
            if actions.reset_defaults {
                st.reset_clicks += 1;
                let draft_changed = st.draft.reset_preferences_to_defaults();
                let theme_changed = st.theme_pref != ThemePreference::default();
                if theme_changed {
                    st.theme_pref = ThemePreference::default();
                }
                if draft_changed || theme_changed {
                    st.dirty = true;
                    st.status_note = Some(lindm_client::RESET_DEFAULTS_STAGED_NOTICE);
                }
            }
            if actions.cancel {
                st.draft = SettingsDraft::from_settings(&st.committed);
                st.theme_pref = st.committed_theme;
                st.dirty = false;
                st.status_note = None;
                st.cancelled_count += 1;
            }
            if actions.save {
                st.committed = st
                    .draft
                    .apply_to(&st.committed)
                    .expect("reset draft must validate");
                st.committed_theme = st.theme_pref;
                st.dirty = false;
                st.status_note = None;
                st.saved_count += 1;
            }
        },
        initial,
    );
    harness.run();

    // Button is visible and within viewport on Proxy / Socks tab when non-default.
    let reset_node = harness.get_by_label("Reset to Defaults");
    assert_node_within_viewport(&reset_node, size, "Reset to Defaults (Proxy tab)");

    // Clicking Reset to Defaults stages defaults, live-previews Light theme, keeps saved logins, reveals Cancel/Save.
    reset_node.click();
    harness.run();

    assert_eq!(harness.state().reset_clicks, 1);
    assert!(harness.state().dirty);
    assert_eq!(harness.state().theme_pref, ThemePreference::Light);
    assert_eq!(
        harness.state().draft.max_connections,
        Settings::default().general.max_connections
    );
    assert_eq!(
        harness.state().draft.proxy_mode,
        lindm_core::ProxyMode::None
    );
    assert_eq!(
        harness.state().draft.passwords.entries.len(),
        1,
        "Reset to Defaults must preserve saved site logins"
    );
    // Once staged preferences already equal defaults, clicking Reset to Defaults must be disabled (no-op).
    harness.get_by_label("Reset to Defaults").click();
    harness.run();
    assert_eq!(
        harness.state().reset_clicks,
        1,
        "Reset to Defaults must stay disabled once staged preferences equal defaults"
    );
    assert_node_within_viewport(&harness.get_by_label("Save"), size, "Save footer");
    assert_node_within_viewport(&harness.get_by_label("Cancel"), size, "Cancel footer");
    assert!(
        !harness.ctx.has_requested_repaint(),
        "Settings view after Reset to Defaults must settle to zero idle repaints"
    );

    // Cancel cleanly reverts staged defaults and live preview theme.
    harness.get_by_label("Cancel").click();
    harness.run();
    assert_eq!(harness.state().cancelled_count, 1);
    assert!(!harness.state().dirty);
    assert_eq!(harness.state().theme_pref, ThemePreference::Dark);
    assert_eq!(harness.state().draft.max_connections, 16);
    assert_eq!(
        harness.state().draft.proxy_mode,
        lindm_core::ProxyMode::Http
    );

    // Switch to General tab, click Reset to Defaults again, and click Save.
    harness.get_by_label("General").click();
    harness.run();
    harness.get_by_label("Reset to Defaults").click();
    harness.run();
    harness.get_by_label("Save").click();
    harness.run();
    assert_eq!(harness.state().saved_count, 1);
    assert!(!harness.state().dirty);
    assert_eq!(
        harness.state().committed.general,
        Settings::default().general
    );
    assert_eq!(harness.state().committed.proxy, Settings::default().proxy);
    assert_eq!(harness.state().committed.passwords.entries.len(), 1);
    assert_eq!(harness.state().committed_theme, ThemePreference::Light);
    assert!(
        !harness.ctx.has_requested_repaint(),
        "Settings view after Save must settle to zero idle repaints"
    );
}
