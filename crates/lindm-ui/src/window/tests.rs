use std::path::PathBuf;

use gtk4::Entry;
use lindm_client::{
    progress_window_determinate_fraction, remove_consequence_copy, DownloadView, RemoveMode,
};
use lindm_core::SegmentSnapshot;

use crate::tray::TrayCommand;

use super::dialogs::show_completion_dialog;
use super::*;

fn sample_download_item(id: &str) -> DownloadItem {
    DownloadItem {
        id: id.to_string(),
        url: "https://example.com/archive.tar.gz".to_string(),
        filename: format!("{id}.tar.gz"),
        dest_path: PathBuf::from(format!("/tmp/{id}.tar.gz")),
        category: None,
        referer: None,
        resumable: true,
        temp_path: Some(PathBuf::from(format!("/tmp/{id}.tar.gz.part"))),
        created_at: 1,
        updated_at: 1,
        status: PersistedStatus::Downloading,
        downloaded_bytes: 512,
        total_bytes: Some(1024),
        speed_bps: 128,
        active_workers: 1,
        segments: Vec::new(),
        last_error: None,
        file_missing: false,
        options: DownloadOptions::default(),
        adaptive_concurrency_cap: None,
    }
}

#[test]
fn tray_toggle_window_does_not_hide_parent_while_modal_is_open() -> anyhow::Result<()> {
    crate::run_on_gtk_thread(|| {
        let app = Application::builder()
            .flags(ApplicationFlags::NON_UNIQUE)
            .build();
        let endpoint = DaemonEndpoint {
            port: 1,
            config_dir: PathBuf::from("/tmp/lindm-test-e08"),
            daemon_bin: None,
        };
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let ctrl = UiController::new(&app, endpoint, rt);
        assert_eq!(ctrl.window.width_request(), NARROW_RAIL_BREAKPOINT);
        ctrl.window.present();
        ctrl.open_add_url_dialog(None);
        assert!(ctrl.active_modal_window().is_some());

        ctrl.handle_tray_command(TrayCommand::ToggleWindow);
        assert!(
            ctrl.window.is_visible(),
            "Tray ToggleWindow must not hide main window while a modal dialog is open"
        );

        if let Some(dlg) = ctrl.add_url_dialog.borrow_mut().take() {
            dlg.destroy();
        }
        ctrl.handle_tray_command(TrayCommand::ToggleWindow);
        assert!(
            !ctrl.window.is_visible(),
            "Tray ToggleWindow should hide main window when no modal is open"
        );

        ctrl.window.destroy();
        Ok(())
    })
}

fn collect_descendants(root: &gtk4::Widget, out: &mut Vec<gtk4::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(w) = child {
        collect_descendants(&w, out);
        child = w.next_sibling();
    }
}

#[test]
fn completion_notification_suppressed_when_dialog_enabled_and_app_active() {
    assert!(!should_send_completion_notification(true, true));
    assert!(should_send_completion_notification(true, false));
    assert!(should_send_completion_notification(false, true));
    assert!(should_send_completion_notification(false, false));
}

#[test]
fn batch_outcomes_sync_open_progress_windows() -> anyhow::Result<()> {
    crate::run_on_gtk_thread(|| {
        let app = Application::builder()
            .flags(ApplicationFlags::NON_UNIQUE)
            .build();
        let endpoint = DaemonEndpoint {
            port: 1,
            config_dir: PathBuf::from("/tmp/lindm-test-e02"),
            daemon_bin: None,
        };
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let ctrl = UiController::new(&app, endpoint, rt);
        let mut item = sample_download_item("dl-queued");
        item.status = PersistedStatus::Queued;
        ctrl.model.borrow_mut().upsert_item(item.clone());
        ctrl.open_or_focus_progress_window("dl-queued");
        let btn_before = ctrl
            .progress_windows
            .borrow()
            .get("dl-queued")
            .and_then(|s| s.pause_resume_btn.label())
            .map(|s| s.to_string());
        assert_eq!(btn_before.as_deref(), Some("Pause"));

        let mut paused = item;
        paused.status = PersistedStatus::Paused;
        ctrl.apply_item_batch_outcomes(Ok(vec![Ok(paused)]), "Paused", "", "Paused");

        let btn_after = ctrl
            .progress_windows
            .borrow()
            .get("dl-queued")
            .and_then(|s| s.pause_resume_btn.label())
            .map(|s| s.to_string());
        assert_eq!(
            btn_after.as_deref(),
            Some("Resume"),
            "batch pause must sync open Progress Window button to Resume"
        );
        ctrl.close_progress_window("dl-queued");
        ctrl.window.destroy();
        Ok(())
    })
}

#[test]
fn completion_dialog_wraps_200_char_spaceless_path_and_sets_default_open_file() -> anyhow::Result<()>
{
    crate::run_on_gtk_thread(|| {
        let app = Application::builder()
            .flags(ApplicationFlags::NON_UNIQUE)
            .build();
        let parent = Window::builder().application(&app).build();
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let mut item = sample_download_item("dl-longpath");
        item.status = PersistedStatus::Completed;
        let long_segment = "a".repeat(200);
        item.dest_path = PathBuf::from(format!("/tmp/{long_segment}/archive.tar.gz"));

        let dialog = show_completion_dialog(&app, &parent, &item, rt, || {});
        assert!(
            dialog.application().is_some(),
            "Completion dialog must be attached to GtkApplication"
        );
        let mut widgets = Vec::new();
        collect_descendants(dialog.upcast_ref::<gtk4::Widget>(), &mut widgets);

        let detail_lbl = widgets
            .iter()
            .filter_map(|w| w.downcast_ref::<Label>())
            .find(|lbl| lbl.text().contains(&long_segment))
            .ok_or_else(|| anyhow::anyhow!("expected completion detail label"))?;
        assert_eq!(detail_lbl.wrap_mode(), gtk4::pango::WrapMode::WordChar);
        assert_eq!(detail_lbl.max_width_chars(), 52);

        let (_, natural) = dialog.preferred_size();
        assert!(
            natural.width() <= 680,
            "completion dialog natural width {} exceeded bounded wrap width on 200-char spaceless path",
            natural.width()
        );

        let default_btn = dialog
            .default_widget()
            .and_downcast::<Button>()
            .ok_or_else(|| {
                anyhow::anyhow!("expected default widget button in Completion Dialog")
            })?;
        assert_eq!(default_btn.label().as_deref(), Some("Open File"));

        dialog.destroy();
        parent.destroy();
        Ok(())
    })
}

#[test]
fn list_view_keyboard_context_menu_and_row_focus_detection() -> anyhow::Result<()> {
    crate::run_on_gtk_thread(|| {
        let app = Application::builder()
            .flags(ApplicationFlags::NON_UNIQUE)
            .build();
        let endpoint = DaemonEndpoint {
            port: 1,
            config_dir: PathBuf::from("/tmp/lindm-test-e04-e05"),
            daemon_bin: None,
        };
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let ctrl = UiController::new(&app, endpoint, rt);
        ctrl.model
            .borrow_mut()
            .upsert_item(sample_download_item("dl-1"));
        ctrl.rebuild_or_update_table();
        ctrl.window.present();
        let ctx = glib::MainContext::default();
        for _ in 0..10 {
            if !ctx.pending() {
                break;
            }
            ctx.iteration(false);
        }

        let mut descendants = Vec::new();
        collect_descendants(
            ctrl.list_view.upcast_ref::<gtk4::Widget>(),
            &mut descendants,
        );
        if let Some(row_widget) = descendants.iter().find(|w| w.css_name() == "row") {
            assert!(
                is_focus_inside_list_row(row_widget, &ctrl.list_view),
                "list row widget must be recognized as inside a list row"
            );
        }

        ctrl.selection_model.select_item(0, true);
        let opened_pos = Rc::new(Cell::new(None::<u32>));
        let opened_cb = opened_pos.clone();
        *ctrl.context_menu_cb.borrow_mut() = Some(Rc::new(move |pos, _x, _y| {
            opened_cb.set(Some(pos));
        }));
        assert!(ctrl.open_context_menu_for_selection());
        assert_eq!(opened_pos.get(), Some(0));

        ctrl.window.destroy();
        Ok(())
    })
}

#[test]
fn properties_dialog_labels_cancel_for_editable_close_for_readonly_and_wires_enter(
) -> anyhow::Result<()> {
    crate::run_on_gtk_thread(|| {
        let app = Application::builder()
            .flags(ApplicationFlags::NON_UNIQUE)
            .build();
        let endpoint = DaemonEndpoint {
            port: 1,
            config_dir: PathBuf::from("/tmp/lindm-test-e07"),
            daemon_bin: None,
        };
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let ctrl = UiController::new(&app, endpoint, rt);

        let mut paused = sample_download_item("dl-paused");
        paused.status = PersistedStatus::Paused;
        let mut completed = sample_download_item("dl-done");
        completed.status = PersistedStatus::Completed;
        ctrl.model.borrow_mut().upsert_item(paused);
        ctrl.model.borrow_mut().upsert_item(completed);

        ctrl.open_properties_dialog("dl-paused");
        let dlg_paused = ctrl
            .properties_dialog
            .borrow()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("expected paused properties dialog"))?;
        let mut widgets = Vec::new();
        collect_descendants(dlg_paused.upcast_ref::<gtk4::Widget>(), &mut widgets);
        let btn_labels: Vec<String> = widgets
            .iter()
            .filter_map(|w| w.downcast_ref::<Button>())
            .filter_map(|b| b.label().map(|s| s.to_string()))
            .collect();
        assert!(btn_labels.iter().any(|l| l == "Cancel"));
        assert!(btn_labels.iter().any(|l| l == "Save"));
        assert!(!btn_labels.iter().any(|l| l == "OK"));

        let url_entry = widgets
            .iter()
            .filter_map(|w| w.downcast_ref::<Entry>())
            .find(|e| e.is_editable())
            .ok_or_else(|| anyhow::anyhow!("expected editable url entry"))?;
        url_entry.set_text("https://mirror.example.com/archive.tar.gz");
        url_entry.emit_activate();
        let err_visible = widgets
            .iter()
            .filter_map(|w| w.downcast_ref::<Label>())
            .any(|l| {
                l.has_css_class("lindm-status-error")
                    && l.is_visible()
                    && l.text().contains("Not connected")
            });
        assert!(
            err_visible,
            "pressing Enter in editable URL entry must trigger the Save handler"
        );
        dlg_paused.close();
        *ctrl.properties_dialog.borrow_mut() = None;

        ctrl.open_properties_dialog("dl-done");
        let dlg_done = ctrl
            .properties_dialog
            .borrow()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("expected completed properties dialog"))?;
        let mut done_widgets = Vec::new();
        collect_descendants(dlg_done.upcast_ref::<gtk4::Widget>(), &mut done_widgets);
        let done_labels: Vec<String> = done_widgets
            .iter()
            .filter_map(|w| w.downcast_ref::<Button>())
            .filter_map(|b| b.label().map(|s| s.to_string()))
            .collect();
        assert!(done_labels.iter().any(|l| l == "Close"));
        assert!(!done_labels.iter().any(|l| l == "OK"));
        assert!(!done_labels.iter().any(|l| l == "Save"));

        dlg_done.destroy();
        ctrl.window.destroy();
        Ok(())
    })
}

#[test]
fn startup_keeps_connecting_state_until_initial_downloads_loaded() -> anyhow::Result<()> {
    crate::run_on_gtk_thread(|| {
        let dir = tempfile::tempdir()?;
        let endpoint = DaemonEndpoint {
            port: 47291,
            config_dir: dir.path().to_path_buf(),
            daemon_bin: None,
        };
        let app = Application::builder()
            .flags(ApplicationFlags::NON_UNIQUE)
            .build();
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let ctrl = UiController::new(&app, endpoint.clone(), rt);

        let fake_client = DaemonClient::with_token(endpoint, "a".repeat(64))?;
        *ctrl.client.borrow_mut() = Some(fake_client);
        ctrl.update_search_and_empty_state();
        assert_eq!(
            ctrl.empty_label.text().as_str(),
            "Connecting to LinDM...",
            "must not flash 'No downloads yet' before initial DownloadsLoaded arrives"
        );

        ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(Vec::new()));
        assert!(
            ctrl.empty_label.text().contains("No downloads yet"),
            "expected empty state after DownloadsLoaded([]), got {:?}",
            ctrl.empty_label.text()
        );

        ctrl.window.destroy();
        Ok(())
    })
}

#[test]
fn priority3_inline_progress_contextual_status_and_empty_state_isolation() -> anyhow::Result<()> {
    crate::run_on_gtk_thread(|| {
        let dir = tempfile::tempdir()?;
        let endpoint = DaemonEndpoint {
            port: 47291,
            config_dir: dir.path().to_path_buf(),
            daemon_bin: None,
        };
        let app = Application::builder()
            .flags(ApplicationFlags::NON_UNIQUE)
            .build();
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let ctrl = UiController::new(&app, endpoint, rt);
        ctrl.window.present();

        // Connecting state: compact header connecting pill visible; no disconnected banner or active speed.
        assert!(ctrl.header_connecting_box.is_visible());
        assert!(!ctrl.conn_revealer.reveals_child());
        assert!(!ctrl.empty_action_btn.is_visible());
        assert!(!ctrl.header_throughput_box.is_visible());
        assert!(!ctrl.toast_revealer.reveals_child());

        // Disconnected state: contextual warning banner reveals with Retry button; connecting pill hides.
        ctrl.set_connection_disconnected("connection refused");
        assert!(!ctrl.header_connecting_box.is_visible());
        assert!(ctrl.conn_revealer.reveals_child());
        assert!(ctrl.conn_error_label.text().contains("Disconnected"));
        assert!(ctrl.conn_retry_btn.is_sensitive());
        assert!(!ctrl.empty_action_btn.is_visible());

        // Connected & idle: silent chrome (no connecting pill, no disconnected banner, no toast, no speed).
        ctrl.set_connection_connected();
        ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(Vec::new()));
        assert!(!ctrl.header_connecting_box.is_visible());
        assert!(!ctrl.conn_revealer.reveals_child());
        assert!(!ctrl.toast_revealer.reveals_child());
        assert!(!ctrl.header_throughput_box.is_visible());
        assert!(ctrl.empty_hints_box.is_visible());
        assert!(ctrl.empty_action_btn.is_visible());
        assert!(!ctrl.empty_action_btn.has_css_class("lindm-primary-btn"));

        // Active download: contextual throughput pill appears in workspace header.
        let mut active = sample_download_item("dl-active");
        active.speed_bps = 1_500_000;
        let mut done = sample_download_item("dl-done");
        done.status = PersistedStatus::Completed;
        done.speed_bps = 0;
        ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(vec![active, done]));
        assert!(ctrl.header_throughput_box.is_visible());
        assert!(ctrl.header_speed_label.text().starts_with("↓ "));
        assert_eq!(ctrl.header_active_label.text().as_str(), "· 1 active");

        // Reduced-motion toggle disables transitions cleanly.
        ctrl.sync_animations(false);
        assert_eq!(
            ctrl.workspace_stack.transition_type(),
            StackTransitionType::None
        );
        assert_eq!(ctrl.search_revealer.transition_duration(), 0);
        ctrl.sync_animations(true);
        assert_eq!(
            ctrl.workspace_stack.transition_type(),
            StackTransitionType::Crossfade
        );
        assert_eq!(
            ctrl.search_revealer.transition_duration(),
            REVEALER_TRANSITION_MS
        );

        ctrl.window.destroy();
        Ok(())
    })
}

#[test]
fn progress_window_and_remove_dialog_refine_hierarchy_p3_rules_and_copy() -> anyhow::Result<()> {
    // 1. Strict P3 determinate progress helper never infers verification progress.
    let mut verifying_view = DownloadView::from_item(sample_download_item("dl-ver"));
    verifying_view.verifying = true;
    assert_eq!(progress_window_determinate_fraction(&verifying_view), None);

    let mut zero_item = sample_download_item("dl-zero");
    zero_item.total_bytes = Some(0);
    assert_eq!(
        progress_window_determinate_fraction(&DownloadView::from_item(zero_item)),
        None
    );

    // 2. Remove consequence copy matches verified daemon behavior across all modes.
    let (safe_copy, safe_danger) =
        remove_consequence_copy(RemoveMode::RemoveFromList, 1, 1, 1, false);
    assert!(!safe_danger);
    assert!(safe_copy.contains("will be kept"));

    let (inc_copy, inc_danger) = remove_consequence_copy(RemoveMode::RemoveFromList, 1, 0, 0, true);
    assert!(inc_danger);
    assert!(inc_copy.contains(".part"));

    let (del_copy, del_danger) =
        remove_consequence_copy(RemoveMode::DeleteFileKeepHistory, 2, 1, 1, true);
    assert!(del_danger);
    assert!(del_copy.contains("File missing") && del_copy.contains("not affected"));

    // 3. Live GTK4 Progress Window & Remove Download dialog structure checks.
    crate::run_on_gtk_thread(|| {
        let dir = tempfile::tempdir()?;
        let endpoint = DaemonEndpoint {
            port: 47292,
            config_dir: dir.path().to_path_buf(),
            daemon_bin: None,
        };
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let app = Application::builder()
            .flags(ApplicationFlags::NON_UNIQUE)
            .build();
        let ctrl = UiController::new(&app, endpoint, rt);

        let mut item = sample_download_item("dl-prog-gtk");
        item.filename = "debian-12.9.0-amd64-netinst.iso".to_string();
        item.total_bytes = Some(664_000_000);
        item.downloaded_bytes = 332_000_000;
        item.speed_bps = 14_800_000;
        item.segments = vec![
            SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                end_byte: 331_999_999,
                written_byte: 332_000_000,
                completed: true,
            },
            SegmentSnapshot {
                segment_id: 1,
                start_byte: 332_000_000,
                end_byte: 663_999_999,
                written_byte: 452_000_000,
                completed: false,
            },
        ];
        let segments = item.segments.clone();
        ctrl.model.borrow_mut().upsert_item(item);
        let _ = ctrl
            .model
            .borrow_mut()
            .apply_progress(&lindm_client::ProgressFrame {
                download_id: "dl-prog-gtk".to_string(),
                status: "downloading".to_string(),
                downloaded_bytes: 332_000_000,
                total_bytes: Some(664_000_000),
                total_speed_bps: 14_800_000,
                eta_seconds: Some(80),
                segments,
                last_error: None,
                file_missing: false,
                adaptive_concurrency_cap: None,
            });
        ctrl.open_or_focus_progress_window("dl-prog-gtk");

        let state = ctrl
            .progress_windows
            .borrow()
            .get("dl-prog-gtk")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("expected open progress window"))?;
        assert_eq!(state.status_badge.text().as_str(), "Downloading");
        assert_eq!(state.percent_label.text().as_str(), "50.0%");
        assert_eq!(
            state.eta_label.text().as_str(),
            "1 min 20 sec",
            "Remaining value must omit redundant 'remaining' suffix"
        );
        assert_eq!(state.segments_title_label.text().as_str(), "Segments: 2");
        assert!(state.segment_strip.is_visible());
        assert!(state.pause_resume_btn.has_css_class("lindm-primary-btn"));

        // Independent screen-aware resizable taskbar window: no transient_for, not modal, maximize omitted.
        assert!(state.window.transient_for().is_none());
        assert!(!state.window.is_modal());
        assert!(!state.window.hides_on_close());
        assert!(state.window.is_decorated());
        assert!(
            state.window.is_resizable(),
            "progress window must be user-resizable via set_resizable(true)"
        );
        assert_eq!(
            state.window.size_request(),
            (PROGRESS_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_MIN_HEIGHT),
            "progress window must enforce a safe non-clipping minimum size"
        );
        let default_w = state.window.default_width();
        let default_h = state.window.default_height();
        assert!(
            (PROGRESS_WINDOW_MIN_WIDTH..=720).contains(&default_w),
            "progress window default width {default_w} out of screen-aware bounds"
        );
        assert!(
            (PROGRESS_WINDOW_MIN_HEIGHT..=480).contains(&default_h),
            "progress window default height {default_h} out of screen-aware bounds"
        );
        let titlebar = state
            .window
            .titlebar()
            .and_downcast::<gtk4::HeaderBar>()
            .ok_or_else(|| anyhow::anyhow!("progress window must use a HeaderBar titlebar"))?;
        let layout = titlebar
            .decoration_layout()
            .map(|s| s.to_string())
            .unwrap_or_default();
        assert!(
            !layout.to_ascii_lowercase().contains("maximize"),
            "progress window HeaderBar must omit maximize from decoration_layout, got '{layout}'"
        );
        assert!(
            layout.contains("minimize") && layout.contains("close"),
            "progress window HeaderBar must preserve minimize and close buttons, got '{layout}'"
        );
        assert_eq!(
            strip_maximize_from_decoration_layout(Some(":minimize,maximize,close")),
            ":minimize,close"
        );
        assert_eq!(
            strip_maximize_from_decoration_layout(Some("close,maximize,minimize:")),
            "close,minimize:"
        );
        assert_eq!(
            strip_maximize_from_decoration_layout(None),
            ":minimize,close"
        );

        // 3-tab switcher present, zero Details expander arrow/revealer.
        let tab_labels: Vec<String> = state
            .tab_buttons
            .iter()
            .filter_map(|b| b.label().map(|s| s.to_string()))
            .collect();
        assert_eq!(tab_labels, vec!["Download", "Options", "Connections"]);
        assert_eq!(
            state.tab_stack.visible_child_name().as_deref(),
            Some("download")
        );

        // Download tab must be top-aligned directly on single surface with zero outer ScrolledWindow.
        let dl_page = state
            .tab_stack
            .child_by_name("download")
            .ok_or_else(|| anyhow::anyhow!("expected download stack page"))?;
        assert!(
            dl_page.downcast_ref::<ScrolledWindow>().is_none(),
            "Download tab must not be wrapped in a ScrolledWindow"
        );
        assert_eq!(
            dl_page.valign(),
            Align::Start,
            "Download tab content must be top-aligned"
        );
        let mut dl_widgets = Vec::new();
        collect_descendants(&dl_page, &mut dl_widgets);
        assert!(
            !dl_widgets
                .iter()
                .any(|w| w.downcast_ref::<ScrolledWindow>().is_some()),
            "Download tab must contain zero ScrolledWindow descendants"
        );
        assert!(
            dl_widgets
                .iter()
                .any(|w| w.has_css_class("lindm-progress-divider")),
            "Download tab should use subtle single-surface hairline separator"
        );
        for card_class in [
            "lindm-url-row",
            "lindm-progress-card",
            "lindm-segments-card",
        ] {
            assert!(
                !dl_widgets.iter().any(|w| w.has_css_class(card_class)),
                "Download tab must not use stacked card class {card_class}"
            );
        }

        // Connections tab retains internal ScrolledWindow for the live segment list.
        let conn_page = state
            .tab_stack
            .child_by_name("connections")
            .ok_or_else(|| anyhow::anyhow!("expected connections stack page"))?;
        let mut conn_widgets = Vec::new();
        collect_descendants(&conn_page, &mut conn_widgets);
        assert!(
            conn_widgets
                .iter()
                .any(|w| w.downcast_ref::<ScrolledWindow>().is_some()),
            "Connections tab must keep an internal ScrolledWindow for segment rows"
        );

        let mut prog_widgets = Vec::new();
        collect_descendants(state.window.upcast_ref::<gtk4::Widget>(), &mut prog_widgets);
        assert!(
            !prog_widgets
                .iter()
                .any(|w| w.downcast_ref::<Revealer>().is_some()),
            "Details expander revealer must be removed from progress window"
        );
        assert!(
            !prog_widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Label>())
                .any(|l| l.text().as_str() == "Details"),
            "Details expander label must be removed from progress window"
        );

        let cancel_btn = prog_widgets
            .iter()
            .filter_map(|w| w.downcast_ref::<Button>())
            .find(|b| b.label().as_deref() == Some("Cancel Download"))
            .ok_or_else(|| anyhow::anyhow!("expected Cancel Download button"))?;
        assert!(cancel_btn.has_css_class("lindm-danger-subtle"));
        assert!(!cancel_btn.has_css_class("lindm-primary-btn"));

        // Verify switching tabs to Options and Connections and fluid layout (no rigid 544px narrow box).
        state.tab_buttons[1].set_active(true);
        assert_eq!(
            state.tab_stack.visible_child_name().as_deref(),
            Some("options")
        );
        state.tab_buttons[2].set_active(true);
        assert_eq!(
            state.tab_stack.visible_child_name().as_deref(),
            Some("connections")
        );
        assert_eq!(state.conn_rows.borrow().len(), 2);
        state.tab_buttons[0].set_active(true);
        assert_eq!(
            state.tab_stack.visible_child_name().as_deref(),
            Some("download")
        );

        // Closing progress window keeps download in model; activating row reopens it cleanly.
        ctrl.close_progress_window("dl-prog-gtk");
        assert!(!ctrl.progress_windows.borrow().contains_key("dl-prog-gtk"));
        ctrl.rebuild_or_update_table();
        ctrl.list_view.emit_by_name::<()>("activate", &[&0u32]);
        assert!(
            ctrl.progress_windows.borrow().contains_key("dl-prog-gtk"),
            "double-clicking active download row must reopen closed progress window"
        );
        ctrl.close_progress_window("dl-prog-gtk");

        // Open Remove Download dialog for incomplete item and verify danger confirm button.
        *ctrl.selected_ids.borrow_mut() = vec!["dl-prog-gtk".to_string()];
        ctrl.open_delete_confirm_dialog(RemoveMode::RemoveFromList);
        let dlg = ctrl
            .delete_dialog
            .borrow()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("expected open remove dialog"))?;
        assert_eq!(dlg.title().as_deref(), Some("Remove Download"));
        let mut dlg_widgets = Vec::new();
        collect_descendants(dlg.upcast_ref::<gtk4::Widget>(), &mut dlg_widgets);
        let confirm_btn = dlg_widgets
            .iter()
            .filter_map(|w| w.downcast_ref::<Button>())
            .find(|b| b.label().as_deref() == Some("Remove from list"))
            .ok_or_else(|| anyhow::anyhow!("expected Remove from list confirm button"))?;
        assert!(
            confirm_btn.has_css_class("destructive-action"),
            "removing an incomplete download must style confirm button as destructive"
        );
        dlg.destroy();
        ctrl.window.destroy();
        Ok(())
    })
}
