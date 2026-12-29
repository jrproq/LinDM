use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, ApplicationWindow, Box as GtkBox, Button, CallbackAction, CheckButton, DrawingArea,
    DropDown, Entry, HeaderBar, Label, Orientation, PolicyType, ProgressBar, ScrolledWindow,
    Separator, Shortcut, ShortcutController, ShortcutScope, ShortcutTrigger, SpinButton, Stack,
    StackTransitionType, StringList, Switch, ToggleButton, Window, WindowGroup,
};
use lindm_client::{
    compute_progress_window_size, format_bytes, format_bytes_precise, format_eta_verbose,
    format_progress_window_title, format_speed, format_speed_precise, is_pausable_status, palette,
    parent_folder, progress_window_determinate_fraction, segment_bar_slices, segment_fraction,
    DownloadOptions, DownloadView,
};
use lindm_core::{
    PersistedStatus, ProxyMode, ProxySettings, SegmentSnapshot, Settings, MAX_CONNECTIONS,
    MIN_CONNECTIONS,
};

use super::css::attach_dark_class_sync;
use super::rows::{
    set_css_class_state, set_fraction_if_changed, set_label_if_changed, set_visible_if_changed,
};
use super::{
    animations_enabled, bring_window_to_front, copy_to_clipboard, isolate_window_in_group,
    open_path_async, spawn_rt_local, UiController, APP_ICON_NAME, PROGRESS_WINDOW_MIN_HEIGHT,
    PROGRESS_WINDOW_MIN_WIDTH, STACK_TRANSITION_MS,
};

/// Removes `maximize` from a GTK decoration layout string while preserving the user's button side.
pub fn strip_maximize_from_decoration_layout(layout: Option<&str>) -> String {
    let filter_side = |side: &str| -> String {
        side.split(',')
            .map(str::trim)
            .filter(|tok| !tok.is_empty() && !tok.eq_ignore_ascii_case("maximize"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let Some(raw) = layout.map(str::trim).filter(|s| !s.is_empty()) else {
        return ":minimize,close".to_string();
    };
    let (left, right) = match raw.split_once(':') {
        Some((l, r)) => (filter_side(l), filter_side(r)),
        None => (String::new(), filter_side(raw)),
    };
    if left.is_empty() && right.is_empty() {
        ":minimize,close".to_string()
    } else {
        format!("{left}:{right}")
    }
}

fn active_monitor_size(main_window: &ApplicationWindow) -> Option<(u32, u32)> {
    let display = gdk::Display::default()?;
    let monitor = main_window
        .surface()
        .and_then(|surface| display.monitor_at_surface(&surface))
        .or_else(|| {
            display
                .monitors()
                .item(0)
                .and_then(|obj| obj.downcast::<gdk::Monitor>().ok())
        })?;
    let geom = monitor.geometry();
    if geom.width() > 0 && geom.height() > 0 {
        Some((geom.width() as u32, geom.height() as u32))
    } else {
        None
    }
}

pub(super) struct ProgressConnRow {
    container: GtkBox,
    id_label: Label,
    range_label: Label,
    progress_bar: ProgressBar,
    downloaded_label: Label,
    speed_label: Label,
    status_label: Label,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ProgressSegmentsRenderData {
    segments: Vec<SegmentSnapshot>,
    total_bytes: Option<u64>,
    status: PersistedStatus,
    verifying: bool,
}

#[derive(Clone)]
pub(super) struct ProgressWindowState {
    pub(super) window: Window,
    _window_group: WindowGroup,
    pub(super) tab_stack: Stack,
    #[cfg(test)]
    pub(super) tab_buttons: [ToggleButton; 3],
    filename_label: Label,
    pub(super) status_badge: Label,
    error_detail_label: Label,
    url_label: Label,
    downloaded_label: Label,
    pub(super) percent_label: Label,
    speed_label: Label,
    pub(super) eta_label: Label,
    resumable_label: Label,
    connections_label: Label,
    progress_bar: ProgressBar,
    pub(super) segments_title_label: Label,
    segments_summary_label: Label,
    pub(super) segment_strip: DrawingArea,
    segments_data: Rc<RefCell<ProgressSegmentsRenderData>>,
    opt_speed_enable: Switch,
    opt_speed_spin: SpinButton,
    opt_speed_hint: Label,
    opt_proxy_dropdown: DropDown,
    opt_proxy_host: Entry,
    opt_proxy_port: SpinButton,
    opt_proxy_note: Label,
    opt_dest_label: Label,
    opt_open_folder_check: CheckButton,
    opt_apply_btn: Button,
    opt_feedback_label: Label,
    options_dirty: Rc<Cell<bool>>,
    options_syncing: Rc<Cell<bool>>,
    conn_use_global_check: CheckButton,
    conn_max_spin: SpinButton,
    conn_apply_btn: Button,
    conn_feedback_label: Label,
    conn_dirty: Rc<Cell<bool>>,
    conn_syncing: Rc<Cell<bool>>,
    adaptive_notice_box: GtkBox,
    adaptive_notice_label: Label,
    conn_list_box: GtkBox,
    conn_empty_label: Label,
    pub(super) conn_rows: Rc<RefCell<Vec<ProgressConnRow>>>,
    pub(super) pause_resume_btn: Button,
    pub(super) action_error_label: Label,
    pub(super) rpc_in_flight: Rc<Cell<bool>>,
    options_in_flight: Rc<Cell<bool>>,
    pub(super) current_status: Rc<Cell<PersistedStatus>>,
    current_dest_path: Rc<RefCell<PathBuf>>,
    current_options: Rc<RefCell<DownloadOptions>>,
}

impl UiController {
    pub(super) fn open_or_focus_progress_window(self: &Rc<Self>, id: &str) {
        if let Some(existing) = self.progress_windows.borrow().get(id).cloned() {
            let settings_snapshot = self.settings.borrow().clone();
            if let Some(view) = self.model.borrow().get(id) {
                apply_view_to_progress_window(&existing, view, &settings_snapshot);
            }
            bring_window_to_front(&existing.window);
            return;
        }
        let Some(view) = self.model.borrow().get(id).cloned() else {
            return;
        };
        let settings_snapshot = self.settings.borrow().clone();

        let (default_w, default_h) =
            compute_progress_window_size(active_monitor_size(&self.window));
        // Independent top-level taskbar utility window: resizable, no transient_for, maximize omitted.
        let win = Window::builder()
            .application(&self.app)
            .title(format_progress_window_title(&view))
            .icon_name(APP_ICON_NAME)
            .decorated(true)
            .modal(false)
            .hide_on_close(false)
            .default_width(default_w as i32)
            .default_height(default_h as i32)
            .resizable(true)
            .build();
        win.set_size_request(PROGRESS_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_MIN_HEIGHT);
        attach_dark_class_sync(&win);
        let window_group = isolate_window_in_group(&win);

        let header_bar = HeaderBar::new();
        header_bar.set_show_title_buttons(true);
        let system_layout = gtk4::Settings::default()
            .and_then(|s| s.gtk_decoration_layout())
            .map(|g| g.to_string());
        let layout_no_max = strip_maximize_from_decoration_layout(system_layout.as_deref());
        header_bar.set_decoration_layout(Some(&layout_no_max));
        header_bar.add_css_class("lindm-progress-titlebar");
        win.set_titlebar(Some(&header_bar));

        let root = GtkBox::new(Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);

        // Top Segmented Tab Strip: Download | Options | Connections
        let tab_header = GtkBox::new(Orientation::Horizontal, 0);
        tab_header.add_css_class("lindm-progress-header");
        tab_header.set_hexpand(true);

        let tab_bar = GtkBox::new(Orientation::Horizontal, 2);
        tab_bar.add_css_class("lindm-segmented");
        tab_bar.set_halign(Align::Start);

        let tab_specs = [
            ("download", "Download"),
            ("options", "Options"),
            ("connections", "Connections"),
        ];
        let tab_buttons: [ToggleButton; 3] = tab_specs.map(|(_, label)| {
            let btn = ToggleButton::with_label(label);
            btn.add_css_class("flat");
            btn.add_css_class("lindm-seg-btn");
            tab_bar.append(&btn);
            btn
        });
        for i in 1..tab_buttons.len() {
            tab_buttons[i].set_group(Some(&tab_buttons[0]));
        }
        tab_buttons[0].set_active(true);
        tab_header.append(&tab_bar);
        root.append(&tab_header);

        let tab_stack = Stack::new();
        tab_stack.set_hexpand(true);
        tab_stack.set_vexpand(true);
        tab_stack.set_vhomogeneous(true);
        if animations_enabled() {
            tab_stack.set_transition_type(StackTransitionType::Crossfade);
            tab_stack.set_transition_duration(STACK_TRANSITION_MS);
        } else {
            tab_stack.set_transition_type(StackTransitionType::None);
            tab_stack.set_transition_duration(0);
        }

        // ==================== TAB 1: DOWNLOAD (SINGLE SEAMLESS SURFACE, NO SCROLL) ====================
        let dl_body = GtkBox::new(Orientation::Vertical, 0);
        dl_body.set_hexpand(true);
        dl_body.set_vexpand(true);
        dl_body.set_halign(Align::Fill);
        dl_body.set_valign(Align::Start);
        dl_body.set_margin_top(20);
        dl_body.set_margin_bottom(20);
        dl_body.set_margin_start(22);
        dl_body.set_margin_end(22);

        // 1. Identity & URL block (compact, borderless)
        let title_row = GtkBox::new(Orientation::Horizontal, 10);
        title_row.set_valign(Align::Center);
        title_row.set_hexpand(true);
        let filename_label = Label::new(Some(&view.item.filename));
        filename_label.set_halign(Align::Start);
        filename_label.set_hexpand(true);
        filename_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        filename_label.set_tooltip_text(Some(&view.item.filename));
        filename_label.add_css_class("lindm-progress-title");
        let status_badge = Label::new(None);
        status_badge.set_halign(Align::End);
        status_badge.set_valign(Align::Center);
        status_badge.add_css_class("lindm-status-pill");
        title_row.append(&filename_label);
        title_row.append(&status_badge);
        dl_body.append(&title_row);

        let error_detail_label = Label::new(None);
        error_detail_label.set_halign(Align::Start);
        error_detail_label.set_margin_top(4);
        error_detail_label.set_wrap(true);
        error_detail_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        error_detail_label.add_css_class("lindm-status-error");
        error_detail_label.add_css_class("lindm-row-meta");
        error_detail_label.set_visible(false);
        dl_body.append(&error_detail_label);

        let url_row = GtkBox::new(Orientation::Horizontal, 6);
        url_row.set_hexpand(true);
        url_row.set_valign(Align::Center);
        url_row.set_margin_top(4);
        let url_label = Label::new(Some(&view.item.url));
        url_label.set_halign(Align::Start);
        url_label.set_hexpand(true);
        url_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        url_label.set_tooltip_text(Some(&view.item.url));
        url_label.add_css_class("dim-label");
        url_label.add_css_class("lindm-row-meta");
        let copy_url_btn = Button::from_icon_name("edit-copy-symbolic");
        copy_url_btn.add_css_class("flat");
        copy_url_btn.add_css_class("lindm-row-action-btn");
        copy_url_btn.set_tooltip_text(Some("Copy download URL"));
        copy_url_btn.update_property(&[gtk4::accessible::Property::Label("Copy URL")]);
        url_row.append(&url_label);
        url_row.append(&copy_url_btn);
        dl_body.append(&url_row);

        let identity_sep = Separator::new(Orientation::Horizontal);
        identity_sep.add_css_class("lindm-progress-divider");
        identity_sep.set_margin_top(14);
        identity_sep.set_margin_bottom(14);
        dl_body.append(&identity_sep);

        // 2. Compact progress summary and four-column metrics
        let progress_header = GtkBox::new(Orientation::Horizontal, 8);
        progress_header.set_hexpand(true);
        let downloaded_label = Label::new(None);
        downloaded_label.set_halign(Align::Start);
        downloaded_label.set_hexpand(true);
        downloaded_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        downloaded_label.add_css_class("lindm-numeric");
        downloaded_label.add_css_class("lindm-metric-primary");
        let percent_label = Label::new(None);
        percent_label.set_halign(Align::End);
        percent_label.add_css_class("lindm-numeric");
        percent_label.add_css_class("lindm-metric-pct");
        progress_header.append(&downloaded_label);
        progress_header.append(&percent_label);
        dl_body.append(&progress_header);

        let metrics_strip = GtkBox::new(Orientation::Horizontal, 14);
        metrics_strip.set_homogeneous(true);
        metrics_strip.set_hexpand(true);
        metrics_strip.set_margin_top(14);

        let make_metric_col = |title: &str| -> (GtkBox, Label) {
            let col = GtkBox::new(Orientation::Vertical, 2);
            let title_lbl = Label::new(Some(title));
            title_lbl.set_halign(Align::Start);
            title_lbl.add_css_class("dim-label");
            title_lbl.add_css_class("lindm-metric-label");
            let val_lbl = Label::new(None);
            val_lbl.set_halign(Align::Start);
            val_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            val_lbl.add_css_class("lindm-numeric");
            val_lbl.add_css_class("lindm-metric-value");
            col.append(&title_lbl);
            col.append(&val_lbl);
            (col, val_lbl)
        };
        let (speed_col, speed_label) = make_metric_col("Speed");
        let (eta_col, eta_label) = make_metric_col("Remaining");
        let (resumable_col, resumable_label) = make_metric_col("Resumable");
        let (conn_col, connections_label) = make_metric_col("Connections");

        metrics_strip.append(&speed_col);
        metrics_strip.append(&eta_col);
        metrics_strip.append(&resumable_col);
        metrics_strip.append(&conn_col);
        dl_body.append(&metrics_strip);

        // 3. Overall Progress bar directly on the unified canvas
        let progress_bar = ProgressBar::new();
        progress_bar.add_css_class("lindm-progress-main");
        progress_bar.set_hexpand(true);
        progress_bar.set_margin_top(16);
        dl_body.append(&progress_bar);

        // 4. Unified Segments visualization directly beneath the overall progress bar
        let seg_header = GtkBox::new(Orientation::Horizontal, 8);
        seg_header.set_hexpand(true);
        seg_header.set_margin_top(16);
        let segments_title_label = Label::new(Some("Segments: 1"));
        segments_title_label.set_halign(Align::Start);
        segments_title_label.set_hexpand(true);
        segments_title_label.add_css_class("lindm-metric-label");
        segments_title_label.add_css_class("lindm-numeric");
        let segments_summary_label = Label::new(None);
        segments_summary_label.set_halign(Align::End);
        segments_summary_label.add_css_class("dim-label");
        segments_summary_label.add_css_class("lindm-metric-label");
        segments_summary_label.add_css_class("lindm-numeric");
        seg_header.append(&segments_title_label);
        seg_header.append(&segments_summary_label);
        dl_body.append(&seg_header);

        let segments_data: Rc<RefCell<ProgressSegmentsRenderData>> =
            Rc::new(RefCell::new(ProgressSegmentsRenderData {
                segments: view.item.segments.clone(),
                total_bytes: view.item.total_bytes,
                status: view.item.status,
                verifying: view.verifying,
            }));
        let segment_strip = DrawingArea::new();
        segment_strip.set_content_height(10);
        segment_strip.set_hexpand(true);
        segment_strip.set_margin_top(8);
        segment_strip
            .update_property(&[gtk4::accessible::Property::Label("Download segments bar")]);
        let strip_data = segments_data.clone();
        segment_strip.set_draw_func(move |area, cr, width, height| {
            let data = strip_data.borrow();
            let w = f64::from(width.max(1));
            let h = f64::from(height.max(1));
            let r = (h * 0.5).min(5.0);
            let fg = area.color();
            let fg_r = f64::from(fg.red());
            let fg_g = f64::from(fg.green());
            let fg_b = f64::from(fg.blue());
            let is_dark = (0.2126 * fg_r + 0.7152 * fg_g + 0.0722 * fg_b) > 0.5;

            let rounded_rect_path =
                |cr: &gtk4::cairo::Context, x: f64, y: f64, rw: f64, rh: f64, rad: f64| {
                    let rad = rad.min(rw * 0.5).min(rh * 0.5).max(0.0);
                    cr.new_sub_path();
                    cr.arc(
                        x + rw - rad,
                        y + rad,
                        rad,
                        -std::f64::consts::FRAC_PI_2,
                        0.0,
                    );
                    cr.arc(
                        x + rw - rad,
                        y + rh - rad,
                        rad,
                        0.0,
                        std::f64::consts::FRAC_PI_2,
                    );
                    cr.arc(
                        x + rad,
                        y + rh - rad,
                        rad,
                        std::f64::consts::FRAC_PI_2,
                        std::f64::consts::PI,
                    );
                    cr.arc(
                        x + rad,
                        y + rad,
                        rad,
                        std::f64::consts::PI,
                        3.0 * std::f64::consts::FRAC_PI_2,
                    );
                    cr.close_path();
                };

            let _ = cr.save();
            rounded_rect_path(cr, 0.0, 0.0, w, h, r);
            cr.clip();

            // Track background matching LinDM obsidian / clean paper tokens.
            let (tr, tg, tb) = palette::hex_rgb_f64(if is_dark {
                palette::DARK_PROGRESS_TRACK
            } else {
                palette::LIGHT_PROGRESS_TRACK
            });
            cr.set_source_rgb(tr, tg, tb);
            cr.rectangle(0.0, 0.0, w, h);
            let _ = cr.fill();

            let (ar, ag, ab) = palette::hex_rgb_f64(if is_dark {
                palette::DARK_SEGMENT_ACTIVE
            } else {
                palette::LIGHT_SEGMENT_ACTIVE
            });
            let slices = segment_bar_slices(&data.segments, data.total_bytes);
            if slices.is_empty() {
                if is_pausable_status(data.status) || data.verifying {
                    // Honest indeterminate single-stream indicator (never fabricates splits).
                    cr.set_source_rgba(ar, ag, ab, 0.55);
                    let band_w = (w * 0.28).max(24.0).min(w);
                    let band_x = (w - band_w) * 0.5;
                    cr.rectangle(band_x, 0.0, band_w, h);
                    let _ = cr.fill();
                }
            } else {
                for (i, slice) in slices.iter().enumerate() {
                    let x0 = slice.start_frac * w;
                    let fill_w = slice.fill_frac * w;
                    if slice.completed {
                        let (sr, sg, sb) = palette::hex_rgb_f64(if is_dark {
                            palette::DARK_SUCCESS
                        } else {
                            palette::LIGHT_SUCCESS
                        });
                        cr.set_source_rgb(sr, sg, sb);
                    } else if data.status == PersistedStatus::Paused {
                        let (pr, pg, pb) = palette::hex_rgb_f64(if is_dark {
                            palette::DARK_PROGRESS_PAUSED
                        } else {
                            palette::LIGHT_PROGRESS_PAUSED
                        });
                        cr.set_source_rgb(pr, pg, pb);
                    } else {
                        // Cool steel-blue / crisp cobalt distinct from Signal Tangerine overall bar.
                        cr.set_source_rgb(ar, ag, ab);
                    }
                    if fill_w > 0.0 {
                        cr.rectangle(x0, 0.0, fill_w, h);
                        let _ = cr.fill();
                    }
                    if i > 0 {
                        let (dr, dg, db) = palette::hex_rgb_f64(if is_dark {
                            palette::DARK_CANVAS
                        } else {
                            palette::LIGHT_CANVAS
                        });
                        cr.set_source_rgba(dr, dg, db, 0.85);
                        cr.set_line_width(1.2);
                        cr.move_to(x0, 0.0);
                        cr.line_to(x0, h);
                        let _ = cr.stroke();
                    }
                }
            }

            let _ = cr.restore();

            rounded_rect_path(
                cr,
                0.5,
                0.5,
                (w - 1.0).max(0.0),
                (h - 1.0).max(0.0),
                (r - 0.5).max(0.0),
            );
            cr.set_source_rgba(fg_r, fg_g, fg_b, 0.18);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        });
        dl_body.append(&segment_strip);

        let action_error_label = Label::new(None);
        action_error_label.set_halign(Align::Start);
        action_error_label.set_margin_top(8);
        action_error_label.set_wrap(true);
        action_error_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        action_error_label.add_css_class("lindm-status-error");
        action_error_label.set_visible(false);
        dl_body.append(&action_error_label);

        tab_stack.add_named(&dl_body, Some("download"));

        // ==================== TAB 2: OPTIONS (SINGLE-SURFACE WITH HAIRLINES) ====================
        let opt_outer = GtkBox::new(Orientation::Vertical, 0);
        opt_outer.set_hexpand(true);
        opt_outer.set_halign(Align::Fill);
        opt_outer.set_valign(Align::Start);
        opt_outer.set_margin_top(10);
        opt_outer.set_margin_bottom(10);
        opt_outer.set_margin_start(22);
        opt_outer.set_margin_end(22);

        // Speed Limit Row
        let speed_row = GtkBox::new(Orientation::Horizontal, 12);
        speed_row.add_css_class("lindm-progress-opt-row");
        speed_row.set_hexpand(true);
        let speed_text_col = GtkBox::new(Orientation::Vertical, 2);
        speed_text_col.set_hexpand(true);
        let speed_row_title = Label::new(Some("Speed limit for this download"));
        speed_row_title.set_halign(Align::Start);
        speed_row_title.add_css_class("lindm-pref-title");
        let opt_speed_hint = Label::new(None);
        opt_speed_hint.set_halign(Align::Start);
        opt_speed_hint.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        opt_speed_hint.add_css_class("dim-label");
        opt_speed_hint.add_css_class("lindm-pref-desc");
        speed_text_col.append(&speed_row_title);
        speed_text_col.append(&opt_speed_hint);

        let speed_ctrl_box = GtkBox::new(Orientation::Horizontal, 8);
        speed_ctrl_box.set_valign(Align::Center);
        let opt_speed_enable = Switch::new();
        opt_speed_enable.add_css_class("lindm-switch");
        opt_speed_enable.set_valign(Align::Center);
        opt_speed_enable.update_property(&[gtk4::accessible::Property::Label(
            "Enable speed limit for this download",
        )]);
        let opt_speed_spin = SpinButton::with_range(0.0, 1_000_000.0, 64.0);
        opt_speed_spin.set_digits(0);
        opt_speed_spin.set_width_chars(7);
        opt_speed_spin.update_property(&[gtk4::accessible::Property::Label(
            "Download speed limit in KB/s",
        )]);
        let speed_unit = Label::new(Some("KB/s"));
        speed_unit.add_css_class("dim-label");
        speed_unit.add_css_class("lindm-row-meta");
        speed_ctrl_box.append(&opt_speed_enable);
        speed_ctrl_box.append(&opt_speed_spin);
        speed_ctrl_box.append(&speed_unit);

        speed_row.append(&speed_text_col);
        speed_row.append(&speed_ctrl_box);
        opt_outer.append(&speed_row);

        let opt_sep_1 = Separator::new(Orientation::Horizontal);
        opt_sep_1.add_css_class("lindm-progress-divider");
        opt_outer.append(&opt_sep_1);

        // Proxy / SOCKS Override Section
        let proxy_section = GtkBox::new(Orientation::Vertical, 5);
        proxy_section.add_css_class("lindm-progress-opt-row");
        proxy_section.set_hexpand(true);

        let proxy_mode_row = GtkBox::new(Orientation::Horizontal, 12);
        proxy_mode_row.set_hexpand(true);
        let proxy_mode_col = GtkBox::new(Orientation::Vertical, 2);
        proxy_mode_col.set_hexpand(true);
        let proxy_mode_title = Label::new(Some("Proxy override"));
        proxy_mode_title.set_halign(Align::Start);
        proxy_mode_title.add_css_class("lindm-pref-title");
        let opt_proxy_note = Label::new(Some("Applies on connect or next resume."));
        opt_proxy_note.set_halign(Align::Start);
        opt_proxy_note.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        opt_proxy_note.add_css_class("dim-label");
        opt_proxy_note.add_css_class("lindm-pref-desc");
        proxy_mode_col.append(&proxy_mode_title);
        proxy_mode_col.append(&opt_proxy_note);

        let opt_proxy_dropdown = DropDown::new(
            Some(StringList::new(&[
                "Inherit global",
                "Direct (no proxy)",
                "HTTP proxy",
                "SOCKS5 proxy",
            ])),
            gtk4::Expression::NONE,
        );
        opt_proxy_dropdown.set_valign(Align::Center);
        opt_proxy_dropdown.update_property(&[gtk4::accessible::Property::Label("Proxy mode")]);
        proxy_mode_row.append(&proxy_mode_col);
        proxy_mode_row.append(&opt_proxy_dropdown);
        proxy_section.append(&proxy_mode_row);

        let proxy_addr_row = GtkBox::new(Orientation::Horizontal, 8);
        proxy_addr_row.set_hexpand(true);
        let host_lbl = Label::new(Some("Host"));
        host_lbl.add_css_class("dim-label");
        host_lbl.add_css_class("lindm-row-meta");
        let opt_proxy_host = Entry::new();
        opt_proxy_host.set_hexpand(true);
        opt_proxy_host.set_placeholder_text(Some("127.0.0.1 or proxy.local"));
        opt_proxy_host.update_property(&[gtk4::accessible::Property::Label("Proxy host")]);
        let port_lbl = Label::new(Some("Port"));
        port_lbl.add_css_class("dim-label");
        port_lbl.add_css_class("lindm-row-meta");
        let opt_proxy_port = SpinButton::with_range(1.0, 65535.0, 1.0);
        opt_proxy_port.set_digits(0);
        opt_proxy_port.set_value(8080.0);
        opt_proxy_port.set_width_chars(6);
        opt_proxy_port.update_property(&[gtk4::accessible::Property::Label("Proxy port")]);
        proxy_addr_row.append(&host_lbl);
        proxy_addr_row.append(&opt_proxy_host);
        proxy_addr_row.append(&port_lbl);
        proxy_addr_row.append(&opt_proxy_port);
        proxy_section.append(&proxy_addr_row);
        opt_outer.append(&proxy_section);

        let opt_sep_2 = Separator::new(Orientation::Horizontal);
        opt_sep_2.add_css_class("lindm-progress-divider");
        opt_outer.append(&opt_sep_2);

        // Save Location & Completion Behavior Section
        let dest_section = GtkBox::new(Orientation::Vertical, 4);
        dest_section.add_css_class("lindm-progress-opt-row");
        dest_section.set_hexpand(true);

        let dest_row = GtkBox::new(Orientation::Horizontal, 12);
        dest_row.set_hexpand(true);
        let dest_col = GtkBox::new(Orientation::Vertical, 2);
        dest_col.set_hexpand(true);
        let dest_title = Label::new(Some("Save location"));
        dest_title.set_halign(Align::Start);
        dest_title.add_css_class("lindm-pref-title");
        let opt_dest_label = Label::new(Some(&view.item.dest_path.to_string_lossy()));
        opt_dest_label.set_halign(Align::Start);
        opt_dest_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        opt_dest_label.set_tooltip_text(Some(&view.item.dest_path.to_string_lossy()));
        opt_dest_label.add_css_class("dim-label");
        opt_dest_label.add_css_class("lindm-pref-desc");
        dest_col.append(&dest_title);
        dest_col.append(&opt_dest_label);
        let open_folder_btn = Button::with_label("Open Folder");
        open_folder_btn.set_valign(Align::Center);
        dest_row.append(&dest_col);
        dest_row.append(&open_folder_btn);
        dest_section.append(&dest_row);

        let opt_open_folder_check =
            CheckButton::with_label("Open destination folder when download completes");
        opt_open_folder_check.set_halign(Align::Start);
        dest_section.append(&opt_open_folder_check);
        opt_outer.append(&dest_section);

        let opt_save_row = GtkBox::new(Orientation::Horizontal, 10);
        opt_save_row.set_hexpand(true);
        opt_save_row.set_margin_top(4);
        let opt_feedback_slot = GtkBox::new(Orientation::Horizontal, 0);
        opt_feedback_slot.set_hexpand(true);
        let opt_feedback_label = Label::new(None);
        opt_feedback_label.set_halign(Align::Start);
        opt_feedback_label.set_hexpand(true);
        opt_feedback_label.set_wrap(true);
        opt_feedback_label.add_css_class("lindm-row-meta");
        opt_feedback_label.set_visible(false);
        opt_feedback_slot.append(&opt_feedback_label);
        let opt_apply_btn = Button::with_label("Apply Options");
        opt_apply_btn.add_css_class("suggested-action");
        opt_apply_btn.add_css_class("lindm-primary-btn");
        opt_save_row.append(&opt_feedback_slot);
        opt_save_row.append(&opt_apply_btn);
        opt_outer.append(&opt_save_row);

        let opt_scroller = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .child(&opt_outer)
            .build();
        tab_stack.add_named(&opt_scroller, Some("options"));

        // ==================== TAB 3: CONNECTIONS (FLAT HEADER + INTERNAL SCROLL) ====================
        let conn_page = GtkBox::new(Orientation::Vertical, 8);
        conn_page.set_hexpand(true);
        conn_page.set_vexpand(true);
        conn_page.set_valign(Align::Fill);
        conn_page.set_margin_top(12);
        conn_page.set_margin_bottom(10);
        conn_page.set_margin_start(22);
        conn_page.set_margin_end(22);

        let conn_ctrl_row = GtkBox::new(Orientation::Horizontal, 10);
        conn_ctrl_row.set_hexpand(true);
        let conn_ctrl_text = GtkBox::new(Orientation::Vertical, 2);
        conn_ctrl_text.set_hexpand(true);
        let conn_ctrl_title = Label::new(Some("Max connections"));
        conn_ctrl_title.set_halign(Align::Start);
        conn_ctrl_title.add_css_class("lindm-pref-title");
        let conn_use_global_check = CheckButton::with_label(&format!(
            "Use global default ({})",
            settings_snapshot.general.max_connections
        ));
        conn_use_global_check.set_halign(Align::Start);
        conn_ctrl_text.append(&conn_ctrl_title);
        conn_ctrl_text.append(&conn_use_global_check);

        let conn_max_spin =
            SpinButton::with_range(f64::from(MIN_CONNECTIONS), f64::from(MAX_CONNECTIONS), 1.0);
        conn_max_spin.set_digits(0);
        conn_max_spin.set_valign(Align::Center);
        conn_max_spin.set_width_chars(4);
        conn_max_spin.update_property(&[gtk4::accessible::Property::Label(
            "Max connections for this download",
        )]);
        let conn_apply_btn = Button::with_label("Apply");
        conn_apply_btn.set_valign(Align::Center);
        conn_apply_btn.add_css_class("suggested-action");
        conn_apply_btn.add_css_class("lindm-primary-btn");
        conn_ctrl_row.append(&conn_ctrl_text);
        conn_ctrl_row.append(&conn_max_spin);
        conn_ctrl_row.append(&conn_apply_btn);
        conn_page.append(&conn_ctrl_row);

        let conn_feedback_label = Label::new(None);
        conn_feedback_label.set_halign(Align::Start);
        conn_feedback_label.set_wrap(true);
        conn_feedback_label.add_css_class("lindm-row-meta");
        conn_feedback_label.set_visible(false);
        conn_page.append(&conn_feedback_label);

        let adaptive_notice_box = GtkBox::new(Orientation::Horizontal, 8);
        adaptive_notice_box.add_css_class("lindm-adaptive-notice");
        adaptive_notice_box.set_visible(false);
        let adaptive_notice_label = Label::new(None);
        adaptive_notice_label.set_halign(Align::Start);
        adaptive_notice_label.set_wrap(true);
        adaptive_notice_label.set_hexpand(true);
        adaptive_notice_box.append(&adaptive_notice_label);
        conn_page.append(&adaptive_notice_box);

        let conn_table = GtkBox::new(Orientation::Vertical, 0);
        conn_table.add_css_class("lindm-conn-table");
        conn_table.set_hexpand(true);
        conn_table.set_vexpand(true);

        let conn_header = GtkBox::new(Orientation::Horizontal, 8);
        conn_header.add_css_class("lindm-conn-header");
        conn_header.set_hexpand(true);
        let mk_hdr = |text: &str, width: i32, hexpand: bool, align: Align| {
            let l = Label::new(Some(text));
            l.set_halign(align);
            l.set_hexpand(hexpand);
            if width > 0 {
                l.set_width_request(width);
            }
            l
        };
        conn_header.append(&mk_hdr("Conn", 52, false, Align::Start));
        conn_header.append(&mk_hdr("Byte Range", 128, false, Align::Start));
        conn_header.append(&mk_hdr("Progress", 56, true, Align::Start));
        conn_header.append(&mk_hdr("Downloaded", 126, false, Align::End));
        conn_header.append(&mk_hdr("Speed", 68, false, Align::End));
        conn_header.append(&mk_hdr("Status", 48, false, Align::End));
        conn_table.append(&conn_header);

        let conn_list_box = GtkBox::new(Orientation::Vertical, 0);
        conn_list_box.set_hexpand(true);

        let conn_empty_label = Label::new(Some("Single-stream transfer (no parallel segments)."));
        conn_empty_label.set_halign(Align::Start);
        conn_empty_label.set_margin_top(12);
        conn_empty_label.set_margin_bottom(12);
        conn_empty_label.set_margin_start(8);
        conn_empty_label.set_margin_end(8);
        conn_empty_label.add_css_class("dim-label");
        conn_empty_label.add_css_class("lindm-row-meta");
        conn_list_box.append(&conn_empty_label);

        let conn_scroller = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .child(&conn_list_box)
            .build();
        conn_table.append(&conn_scroller);
        conn_page.append(&conn_table);

        tab_stack.add_named(&conn_page, Some("connections"));
        root.append(&tab_stack);

        // ==================== PINNED FOOTER (FULL WIDTH) ====================
        let footer_outer = GtkBox::new(Orientation::Vertical, 0);
        footer_outer.add_css_class("lindm-progress-footer");
        footer_outer.set_hexpand(true);

        let actions = GtkBox::new(Orientation::Horizontal, 8);
        actions.set_hexpand(true);
        let cancel_btn = Button::with_label("Cancel Download");
        cancel_btn.add_css_class("lindm-danger-subtle");
        cancel_btn.set_tooltip_text(Some("Abort download and remove partial data"));
        let action_spacer = GtkBox::new(Orientation::Horizontal, 0);
        action_spacer.set_hexpand(true);
        let close_btn = Button::with_label("Close");
        close_btn.set_tooltip_text(Some("Close this window without stopping the download"));
        let pause_resume_btn = Button::with_label("Pause");
        pause_resume_btn.add_css_class("suggested-action");
        pause_resume_btn.add_css_class("lindm-primary-btn");
        actions.append(&cancel_btn);
        actions.append(&action_spacer);
        actions.append(&close_btn);
        actions.append(&pause_resume_btn);
        footer_outer.append(&actions);

        let confirm_box = GtkBox::new(Orientation::Vertical, 8);
        confirm_box.set_visible(false);
        let confirm_warn = Label::new(Some("Cancel download and delete partial data?"));
        confirm_warn.set_halign(Align::Start);
        confirm_warn.set_wrap(true);
        confirm_warn.add_css_class("lindm-status-error");
        let confirm_actions = GtkBox::new(Orientation::Horizontal, 8);
        confirm_actions.set_halign(Align::End);
        let keep_btn = Button::with_label("Keep Downloading");
        let confirm_cancel_btn = Button::with_label("Confirm Cancel");
        confirm_cancel_btn.add_css_class("destructive-action");
        confirm_actions.append(&keep_btn);
        confirm_actions.append(&confirm_cancel_btn);
        confirm_box.append(&confirm_warn);
        confirm_box.append(&confirm_actions);
        footer_outer.append(&confirm_box);

        root.append(&footer_outer);
        win.set_child(Some(&root));

        let current_status = Rc::new(Cell::new(view.item.status));
        let rpc_in_flight = Rc::new(Cell::new(false));
        let options_in_flight = Rc::new(Cell::new(false));
        let options_dirty = Rc::new(Cell::new(false));
        let options_syncing = Rc::new(Cell::new(false));
        let conn_dirty = Rc::new(Cell::new(false));
        let conn_syncing = Rc::new(Cell::new(false));
        let current_dest_path = Rc::new(RefCell::new(view.item.dest_path.clone()));
        let current_options = Rc::new(RefCell::new(view.item.options.clone()));
        let conn_rows: Rc<RefCell<Vec<ProgressConnRow>>> = Rc::new(RefCell::new(Vec::new()));

        let state = ProgressWindowState {
            window: win.clone(),
            _window_group: window_group,
            tab_stack: tab_stack.clone(),
            #[cfg(test)]
            tab_buttons: tab_buttons.clone(),
            filename_label,
            status_badge,
            error_detail_label,
            url_label: url_label.clone(),
            downloaded_label,
            percent_label,
            speed_label,
            eta_label,
            resumable_label,
            connections_label,
            progress_bar,
            segments_title_label,
            segments_summary_label,
            segment_strip,
            segments_data,
            opt_speed_enable: opt_speed_enable.clone(),
            opt_speed_spin: opt_speed_spin.clone(),
            opt_speed_hint,
            opt_proxy_dropdown: opt_proxy_dropdown.clone(),
            opt_proxy_host: opt_proxy_host.clone(),
            opt_proxy_port: opt_proxy_port.clone(),
            opt_proxy_note,
            opt_dest_label,
            opt_open_folder_check: opt_open_folder_check.clone(),
            opt_apply_btn: opt_apply_btn.clone(),
            opt_feedback_label: opt_feedback_label.clone(),
            options_dirty: options_dirty.clone(),
            options_syncing: options_syncing.clone(),
            conn_use_global_check: conn_use_global_check.clone(),
            conn_max_spin: conn_max_spin.clone(),
            conn_apply_btn: conn_apply_btn.clone(),
            conn_feedback_label: conn_feedback_label.clone(),
            conn_dirty: conn_dirty.clone(),
            conn_syncing: conn_syncing.clone(),
            adaptive_notice_box,
            adaptive_notice_label,
            conn_list_box,
            conn_empty_label,
            conn_rows,
            pause_resume_btn: pause_resume_btn.clone(),
            action_error_label: action_error_label.clone(),
            rpc_in_flight: rpc_in_flight.clone(),
            options_in_flight: options_in_flight.clone(),
            current_status: current_status.clone(),
            current_dest_path: current_dest_path.clone(),
            current_options: current_options.clone(),
        };
        apply_view_to_progress_window(&state, &view, &settings_snapshot);

        // Tab switcher wiring
        for (idx, (page_name, _)) in tab_specs.iter().enumerate() {
            let stack_w = tab_stack.downgrade();
            let name = (*page_name).to_string();
            tab_buttons[idx].connect_toggled(move |btn| {
                if btn.is_active() {
                    if let Some(s) = stack_w.upgrade() {
                        s.set_visible_child_name(&name);
                    }
                }
            });
        }

        // Options tab interactive sensitivity & dirty tracking
        {
            let spin_w = opt_speed_spin.downgrade();
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_speed_enable.connect_state_set(move |_, active| {
                if let Some(sp) = spin_w.upgrade() {
                    sp.set_sensitive(active);
                    if active && sp.value() <= 0.0 {
                        sp.set_value(512.0);
                    }
                }
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
                glib::Propagation::Proceed
            });
        }
        {
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_speed_spin.connect_value_changed(move |_| {
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let host_w = opt_proxy_host.downgrade();
            let port_w = opt_proxy_port.downgrade();
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_proxy_dropdown.connect_selected_notify(move |dd| {
                let needs_addr = matches!(dd.selected(), 2 | 3);
                if let Some(h) = host_w.upgrade() {
                    h.set_sensitive(needs_addr);
                }
                if let Some(p) = port_w.upgrade() {
                    p.set_sensitive(needs_addr);
                }
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_proxy_host.connect_changed(move |_| {
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_proxy_port.connect_value_changed(move |_| {
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_open_folder_check.connect_toggled(move |_| {
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let rt = self.rt.clone();
            let dest_ref = current_dest_path.clone();
            open_folder_btn.connect_clicked(move |_| {
                let path = parent_folder(&dest_ref.borrow()).to_path_buf();
                open_path_async(&rt, path);
            });
        }
        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            let speed_sw = opt_speed_enable.downgrade();
            let speed_sp = opt_speed_spin.downgrade();
            let proxy_dd = opt_proxy_dropdown.downgrade();
            let proxy_h = opt_proxy_host.downgrade();
            let proxy_p = opt_proxy_port.downgrade();
            let open_chk = opt_open_folder_check.downgrade();
            let fb_w = opt_feedback_label.downgrade();
            let cur_opts = current_options.clone();
            let status_cell = current_status.clone();
            opt_apply_btn.connect_clicked(move |_| {
                let (Some(sw), Some(sp), Some(dd), Some(h), Some(p), Some(chk)) = (
                    speed_sw.upgrade(),
                    speed_sp.upgrade(),
                    proxy_dd.upgrade(),
                    proxy_h.upgrade(),
                    proxy_p.upgrade(),
                    open_chk.upgrade(),
                ) else {
                    return;
                };
                let bandwidth_limit_kbps = if sw.is_active() {
                    let val = sp.value().round().max(0.0) as u64;
                    (val > 0).then_some(val)
                } else {
                    None
                };
                let proxy = match dd.selected() {
                    1 => Some(ProxySettings {
                        mode: ProxyMode::None,
                        host: String::new(),
                        port: 0,
                        auth: None,
                    }),
                    2 => Some(ProxySettings {
                        mode: ProxyMode::Http,
                        host: h.text().trim().to_string(),
                        port: p.value().round().clamp(1.0, 65535.0) as u16,
                        auth: None,
                    }),
                    3 => Some(ProxySettings {
                        mode: ProxyMode::Socks5,
                        host: h.text().trim().to_string(),
                        port: p.value().round().clamp(1.0, 65535.0) as u16,
                        auth: None,
                    }),
                    _ => None,
                };
                let existing = cur_opts.borrow().clone();
                let next_opts = DownloadOptions {
                    bandwidth_limit_kbps,
                    max_connections: existing.max_connections,
                    proxy,
                    open_folder_on_complete: chk.is_active(),
                }
                .normalized();
                if let Err(err) = next_opts.validate() {
                    if let Some(fb) = fb_w.upgrade() {
                        fb.remove_css_class("lindm-status-complete");
                        fb.add_css_class("lindm-status-error");
                        fb.set_text(&err.to_string());
                        fb.set_visible(true);
                    }
                    return;
                }
                let proxy_changed_while_active = next_opts.proxy != existing.proxy
                    && status_cell.get() == PersistedStatus::Downloading;
                let success_msg = if proxy_changed_while_active {
                    "Saved. Proxy change applies on next resume."
                } else {
                    "Options saved."
                };
                ctrl.run_update_download_options(&dl_id, next_opts, false, success_msg);
            });
        }

        // Connections tab controls
        {
            let spin_w = conn_max_spin.downgrade();
            let dirty = conn_dirty.clone();
            let syncing = conn_syncing.clone();
            let fb_w = conn_feedback_label.downgrade();
            conn_use_global_check.connect_toggled(move |chk| {
                if let Some(sp) = spin_w.upgrade() {
                    sp.set_sensitive(!chk.is_active());
                }
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let dirty = conn_dirty.clone();
            let syncing = conn_syncing.clone();
            let fb_w = conn_feedback_label.downgrade();
            conn_max_spin.connect_value_changed(move |_| {
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            let use_glob_w = conn_use_global_check.downgrade();
            let spin_w = conn_max_spin.downgrade();
            let cur_opts = current_options.clone();
            let status_cell = current_status.clone();
            conn_apply_btn.connect_clicked(move |_| {
                let (Some(chk), Some(sp)) = (use_glob_w.upgrade(), spin_w.upgrade()) else {
                    return;
                };
                let max_connections = if chk.is_active() {
                    None
                } else {
                    Some(
                        sp.value()
                            .round()
                            .clamp(f64::from(MIN_CONNECTIONS), f64::from(MAX_CONNECTIONS))
                            as u8,
                    )
                };
                let mut next_opts = cur_opts.borrow().clone();
                next_opts.max_connections = max_connections;
                let success_msg = if status_cell.get() == PersistedStatus::Downloading {
                    "Connection limit updated live."
                } else {
                    "Connection limit saved."
                };
                ctrl.run_update_download_options(&dl_id, next_opts, true, success_msg);
            });
        }

        // Copy URL button
        {
            let url_lbl = url_label.downgrade();
            let ctrl = self.clone();
            copy_url_btn.connect_clicked(move |btn| {
                if let Some(lbl) = url_lbl.upgrade() {
                    if copy_to_clipboard(&lbl.text()) {
                        ctrl.set_transient_status("URL copied to clipboard");
                        btn.set_icon_name("object-select-symbolic");
                        btn.set_tooltip_text(Some("URL copied"));
                        btn.update_property(&[gtk4::accessible::Property::Label("Copied")]);
                        let btn_reset = btn.downgrade();
                        glib::timeout_add_local_once(Duration::from_secs(2), move || {
                            if let Some(b) = btn_reset.upgrade() {
                                b.set_icon_name("edit-copy-symbolic");
                                b.set_tooltip_text(Some("Copy download URL"));
                                b.update_property(&[gtk4::accessible::Property::Label("Copy URL")]);
                            }
                        });
                    }
                }
            });
        }

        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            let status_cell = current_status.clone();
            let in_flight = rpc_in_flight.clone();
            let err_lbl = action_error_label.downgrade();
            pause_resume_btn.connect_clicked(move |btn| {
                if in_flight.get() {
                    return;
                }
                in_flight.set(true);
                btn.set_sensitive(false);
                if let Some(lbl) = err_lbl.upgrade() {
                    lbl.set_text("");
                    lbl.set_visible(false);
                }
                let pause = is_pausable_status(status_cell.get());
                ctrl.run_single_pause_resume(&dl_id, pause);
            });
        }

        {
            let win_close = win.downgrade();
            close_btn.connect_clicked(move |_| {
                if let Some(w) = win_close.upgrade() {
                    w.close();
                }
            });
        }

        {
            let actions_w = actions.downgrade();
            let confirm_w = confirm_box.downgrade();
            let keep_w = keep_btn.downgrade();
            cancel_btn.connect_clicked(move |_| {
                if let Some(a) = actions_w.upgrade() {
                    a.set_visible(false);
                }
                if let Some(c) = confirm_w.upgrade() {
                    c.set_visible(true);
                }
                if let Some(k) = keep_w.upgrade() {
                    k.grab_focus();
                }
            });
        }

        {
            let actions_w = actions.downgrade();
            let confirm_w = confirm_box.downgrade();
            let pause_w = pause_resume_btn.downgrade();
            keep_btn.connect_clicked(move |_| {
                if let Some(c) = confirm_w.upgrade() {
                    c.set_visible(false);
                }
                if let Some(a) = actions_w.upgrade() {
                    a.set_visible(true);
                }
                if let Some(p) = pause_w.upgrade() {
                    p.grab_focus();
                }
            });
        }

        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            let win_cancel = win.downgrade();
            confirm_cancel_btn.connect_clicked(move |_| {
                if let Some(w) = win_cancel.upgrade() {
                    w.close();
                }
                ctrl.execute_delete_selected(vec![(dl_id.clone(), false)]);
            });
        }

        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            win.connect_close_request(move |_| {
                ctrl.progress_windows.borrow_mut().remove(&dl_id);
                glib::Propagation::Proceed
            });
        }

        {
            let sc = ShortcutController::new();
            sc.set_scope(ShortcutScope::Local);
            let dlg = win.downgrade();
            let confirm_w = confirm_box.downgrade();
            let actions_w = actions.downgrade();
            sc.add_shortcut(Shortcut::new(
                ShortcutTrigger::parse_string("Escape"),
                Some(CallbackAction::new(move |_, _| {
                    if let Some(c) = confirm_w.upgrade() {
                        if c.is_visible() {
                            c.set_visible(false);
                            if let Some(a) = actions_w.upgrade() {
                                a.set_visible(true);
                            }
                            return glib::Propagation::Stop;
                        }
                    }
                    if let Some(d) = dlg.upgrade() {
                        d.close();
                    }
                    glib::Propagation::Stop
                })),
            ));
            win.add_controller(sc);
        }
        self.progress_windows
            .borrow_mut()
            .insert(id.to_string(), state);
        bring_window_to_front(&win);
    }

    pub(super) fn update_progress_window(&self, id: &str) {
        let state = self.progress_windows.borrow().get(id).cloned();
        let Some(state) = state else {
            return;
        };
        let settings = self.settings.borrow();
        if let Some(view) = self.model.borrow().get(id) {
            apply_view_to_progress_window(&state, view, &settings);
        }
    }

    pub(super) fn sync_all_progress_windows(&self) {
        let open_ids: Vec<String> = self.progress_windows.borrow().keys().cloned().collect();
        let settings = self.settings.borrow();
        for id in open_ids {
            let view_opt = self.model.borrow().get(&id).cloned();
            match view_opt {
                Some(view) if view.item.status != PersistedStatus::Completed => {
                    if let Some(state) = self.progress_windows.borrow().get(&id).cloned() {
                        apply_view_to_progress_window(&state, &view, &settings);
                    }
                }
                _ => {
                    self.close_progress_window(&id);
                }
            }
        }
    }

    pub(super) fn run_update_download_options(
        self: &Rc<Self>,
        id: &str,
        options: DownloadOptions,
        from_connections_tab: bool,
        success_msg: &'static str,
    ) {
        let show_feedback = move |state: &ProgressWindowState, msg: &str, is_err: bool| {
            let lbl = if from_connections_tab {
                &state.conn_feedback_label
            } else {
                &state.opt_feedback_label
            };
            lbl.remove_css_class("lindm-status-error");
            lbl.remove_css_class("lindm-status-complete");
            lbl.add_css_class(if is_err {
                "lindm-status-error"
            } else {
                "lindm-status-complete"
            });
            lbl.set_text(msg);
            lbl.set_visible(true);
        };

        let Some(client) = self.client.borrow().clone() else {
            if let Some(state) = self.progress_windows.borrow().get(id).cloned() {
                show_feedback(&state, "Not connected to LinDM.", true);
            }
            return;
        };
        if let Some(state) = self.progress_windows.borrow().get(id).cloned() {
            if state.options_in_flight.get() {
                return;
            }
            state.options_in_flight.set(true);
            state.opt_apply_btn.set_sensitive(false);
            state.conn_apply_btn.set_sensitive(false);
        }
        let dl_id = id.to_string();
        let id_done = id.to_string();
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { client.update_download_options(&dl_id, &options).await },
            move |res| {
                let state_opt = ctrl.progress_windows.borrow().get(&id_done).cloned();
                if let Some(ref state) = state_opt {
                    state.options_in_flight.set(false);
                    state.opt_apply_btn.set_sensitive(true);
                    state.conn_apply_btn.set_sensitive(true);
                }
                match res {
                    Ok(Ok(item)) => {
                        let updated_id = item.id.clone();
                        let completed = ctrl.model.borrow_mut().upsert_item(item);
                        if let Some(ref state) = state_opt {
                            if from_connections_tab {
                                state.conn_dirty.set(false);
                            } else {
                                state.options_dirty.set(false);
                            }
                            show_feedback(state, success_msg, false);
                        }
                        ctrl.rebuild_or_update_table();
                        ctrl.update_progress_window(&updated_id);
                        if let Some(done) = completed {
                            ctrl.on_download_completed(&done);
                        }
                    }
                    Ok(Err(err)) => {
                        if let Some(ref state) = state_opt {
                            show_feedback(state, &format!("Save failed: {err}"), true);
                        }
                    }
                    Err(err) => {
                        if let Some(ref state) = state_opt {
                            show_feedback(state, &format!("Save task failed: {err}"), true);
                        }
                    }
                }
            },
        );
    }

    pub(super) fn close_progress_window(&self, id: &str) {
        let removed = self.progress_windows.borrow_mut().remove(id);
        if let Some(state) = removed {
            if state.window.is_realized() {
                state.window.close();
            } else {
                state.window.destroy();
            }
        }
    }
}

fn create_progress_conn_row() -> ProgressConnRow {
    let container = GtkBox::new(Orientation::Horizontal, 8);
    container.add_css_class("lindm-conn-row");
    container.set_hexpand(true);
    container.set_valign(Align::Center);

    let id_label = Label::new(None);
    id_label.set_halign(Align::Start);
    id_label.set_width_request(52);
    id_label.add_css_class("lindm-numeric");
    id_label.add_css_class("lindm-row-meta");

    let range_label = Label::new(None);
    range_label.set_halign(Align::Start);
    range_label.set_width_request(128);
    range_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    range_label.add_css_class("dim-label");
    range_label.add_css_class("lindm-numeric");
    range_label.add_css_class("lindm-row-meta");

    let progress_bar = ProgressBar::new();
    progress_bar.add_css_class("lindm-conn-progress");
    progress_bar.set_hexpand(true);
    progress_bar.set_valign(Align::Center);
    progress_bar.set_width_request(56);

    let downloaded_label = Label::new(None);
    downloaded_label.set_halign(Align::End);
    downloaded_label.set_width_request(126);
    downloaded_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    downloaded_label.add_css_class("lindm-numeric");
    downloaded_label.add_css_class("lindm-row-meta");

    let speed_label = Label::new(None);
    speed_label.set_halign(Align::End);
    speed_label.set_width_request(68);
    speed_label.add_css_class("lindm-numeric");
    speed_label.add_css_class("lindm-row-meta");

    let status_label = Label::new(None);
    status_label.set_halign(Align::End);
    status_label.set_width_request(48);
    status_label.add_css_class("lindm-row-meta");

    container.append(&id_label);
    container.append(&range_label);
    container.append(&progress_bar);
    container.append(&downloaded_label);
    container.append(&speed_label);
    container.append(&status_label);

    ProgressConnRow {
        container,
        id_label,
        range_label,
        progress_bar,
        downloaded_label,
        speed_label,
        status_label,
    }
}

fn apply_view_to_progress_window(
    state: &ProgressWindowState,
    view: &DownloadView,
    settings: &Settings,
) {
    let title = format_progress_window_title(view);
    if state.window.title().as_deref() != Some(title.as_str()) {
        state.window.set_title(Some(&title));
    }
    if state.filename_label.text().as_str() != view.item.filename {
        state.filename_label.set_text(&view.item.filename);
    }
    if state.filename_label.tooltip_text().as_deref() != Some(view.item.filename.as_str()) {
        state
            .filename_label
            .set_tooltip_text(Some(&view.item.filename));
    }
    if state.url_label.text().as_str() != view.item.url {
        state.url_label.set_text(&view.item.url);
    }
    if state.url_label.tooltip_text().as_deref() != Some(view.item.url.as_str()) {
        state.url_label.set_tooltip_text(Some(&view.item.url));
    }

    let (badge_text, badge_class) = if view.verifying {
        ("Verifying", "lindm-pill-downloading")
    } else {
        match view.item.status {
            PersistedStatus::Downloading => ("Downloading", "lindm-pill-downloading"),
            PersistedStatus::Queued => ("Queued", "lindm-pill-neutral"),
            PersistedStatus::Paused => ("Paused", "lindm-pill-neutral"),
            PersistedStatus::Completed => ("Completed", "lindm-pill-complete"),
            PersistedStatus::Failed => ("Failed", "lindm-pill-error"),
        }
    };
    set_label_if_changed(&state.status_badge, badge_text);
    for cls in [
        "lindm-pill-downloading",
        "lindm-pill-neutral",
        "lindm-pill-complete",
        "lindm-pill-error",
    ] {
        set_css_class_state(&state.status_badge, cls, cls == badge_class);
    }

    if view.item.status == PersistedStatus::Failed {
        if let Some(err) = view.item.last_error.as_deref().filter(|s| !s.is_empty()) {
            set_label_if_changed(&state.error_detail_label, err);
            set_visible_if_changed(&state.error_detail_label, true);
        } else {
            set_visible_if_changed(&state.error_detail_label, false);
        }
    } else {
        set_visible_if_changed(&state.error_detail_label, false);
    }

    let det_frac = progress_window_determinate_fraction(view);
    let transferred = match view.item.total_bytes.filter(|&t| t > 0) {
        Some(total) => format!(
            "{} of {}",
            format_bytes_precise(view.item.downloaded_bytes),
            format_bytes_precise(total)
        ),
        None => format_bytes_precise(view.item.downloaded_bytes),
    };
    set_label_if_changed(&state.downloaded_label, &transferred);

    if let Some(frac) = det_frac {
        set_label_if_changed(
            &state.percent_label,
            &format!("{:.1}%", (frac * 100.0).clamp(0.0, 100.0)),
        );
        set_visible_if_changed(&state.percent_label, true);
        set_fraction_if_changed(&state.progress_bar, frac);
    } else if is_pausable_status(view.item.status) || view.verifying {
        set_label_if_changed(&state.percent_label, "");
        set_visible_if_changed(&state.percent_label, false);
        state.progress_bar.pulse();
    } else {
        set_label_if_changed(&state.percent_label, "");
        set_visible_if_changed(&state.percent_label, false);
        set_fraction_if_changed(&state.progress_bar, 0.0);
    }
    set_css_class_state(
        &state.progress_bar,
        "lindm-inline-paused",
        view.item.status == PersistedStatus::Paused,
    );
    set_css_class_state(
        &state.progress_bar,
        "lindm-inline-complete",
        view.item.status == PersistedStatus::Completed,
    );

    let speed_active = view.item.status == PersistedStatus::Downloading && view.speed_bps > 0;
    set_css_class_state(&state.speed_label, "lindm-status-downloading", speed_active);
    let speed_text = if speed_active {
        format_speed_precise(view.speed_bps)
    } else {
        "-".to_string()
    };
    set_label_if_changed(&state.speed_label, &speed_text);

    let eta_text = if view.item.status == PersistedStatus::Downloading {
        format_eta_verbose(view.eta_seconds)
    } else {
        "-".to_string()
    };
    set_label_if_changed(&state.eta_label, &eta_text);
    set_label_if_changed(
        &state.resumable_label,
        if view.item.resumable { "Yes" } else { "No" },
    );
    set_label_if_changed(
        &state.connections_label,
        &format!("{} active", view.active_connections()),
    );

    // Unified single-line segments bar header & render payload
    let slices = segment_bar_slices(&view.item.segments, view.item.total_bytes);
    let (seg_title, seg_summary) = if slices.is_empty() {
        if view.item.total_bytes.filter(|&t| t > 0).is_none() {
            (
                "Segments: Single-stream".to_string(),
                "Unknown total size (indeterminate)".to_string(),
            )
        } else {
            (
                "Segments: 1".to_string(),
                if view.item.resumable {
                    "Single-stream · Resumable".to_string()
                } else {
                    "Single-stream".to_string()
                },
            )
        }
    } else {
        let active_cnt = view.active_connections();
        let done_cnt = slices.iter().filter(|s| s.completed).count();
        let summary = if view.item.status == PersistedStatus::Downloading {
            format!("{active_cnt} active · {done_cnt}/{} done", slices.len())
        } else if view.item.resumable {
            format!("{done_cnt}/{} done · Resumable", slices.len())
        } else {
            format!("{done_cnt}/{} done", slices.len())
        };
        (format!("Segments: {}", slices.len()), summary)
    };
    set_label_if_changed(&state.segments_title_label, &seg_title);
    set_label_if_changed(&state.segments_summary_label, &seg_summary);
    let next_render_data = ProgressSegmentsRenderData {
        segments: view.item.segments.clone(),
        total_bytes: view.item.total_bytes,
        status: view.item.status,
        verifying: view.verifying,
    };
    let mut seg_data = state.segments_data.borrow_mut();
    if *seg_data != next_render_data {
        *seg_data = next_render_data;
        drop(seg_data);
        state.segment_strip.queue_draw();
    }

    // Update destination path & Options tab (skip overwriting inputs while user is editing)
    *state.current_dest_path.borrow_mut() = view.item.dest_path.clone();
    *state.current_options.borrow_mut() = view.item.options.clone();
    let dest_str = view.item.dest_path.to_string_lossy();
    if state.opt_dest_label.text().as_str() != dest_str.as_ref() {
        state.opt_dest_label.set_text(&dest_str);
        state.opt_dest_label.set_tooltip_text(Some(&dest_str));
    }
    let global_speed_desc = if settings.general.bandwidth_limit_kbps > 0 {
        format!(
            "0 or off inherits global limit ({} KB/s). Applies live.",
            settings.general.bandwidth_limit_kbps
        )
    } else {
        "0 or off inherits global limit (Unlimited). Applies live.".to_string()
    };
    state.opt_speed_hint.set_text(&global_speed_desc);
    state
        .opt_proxy_note
        .set_text(if view.item.status == PersistedStatus::Downloading {
            "Applies on next reconnect or resume."
        } else {
            "Applies when starting or resuming this download."
        });

    if !state.options_dirty.get() {
        state.options_syncing.set(true);
        let limit = view.item.options.bandwidth_limit_kbps;
        state.opt_speed_enable.set_active(limit.is_some());
        state.opt_speed_spin.set_sensitive(limit.is_some());
        state.opt_speed_spin.set_value(limit.unwrap_or(0) as f64);

        let (dd_idx, host, port, needs_addr) = match &view.item.options.proxy {
            None => (0u32, "", 8080u16, false),
            Some(p) => match p.mode {
                ProxyMode::None => (1, "", 8080, false),
                ProxyMode::Http => (2, p.host.as_str(), p.port.max(1), true),
                ProxyMode::Socks5 => (3, p.host.as_str(), p.port.max(1), true),
            },
        };
        state.opt_proxy_dropdown.set_selected(dd_idx);
        if state.opt_proxy_host.text().as_str() != host {
            state.opt_proxy_host.set_text(host);
        }
        state.opt_proxy_port.set_value(f64::from(port));
        state.opt_proxy_host.set_sensitive(needs_addr);
        state.opt_proxy_port.set_sensitive(needs_addr);
        state
            .opt_open_folder_check
            .set_active(view.item.options.open_folder_on_complete);
        state.options_syncing.set(false);
    }

    // Connections tab controls & live per-connection rows
    state.conn_use_global_check.set_label(Some(&format!(
        "Use global default ({})",
        settings.general.max_connections
    )));
    if !state.conn_dirty.get() {
        state.conn_syncing.set(true);
        let override_conns = view.item.options.max_connections;
        state
            .conn_use_global_check
            .set_active(override_conns.is_none());
        state.conn_max_spin.set_sensitive(override_conns.is_some());
        state.conn_max_spin.set_value(f64::from(
            override_conns.unwrap_or(settings.general.max_connections),
        ));
        state.conn_syncing.set(false);
    }

    if let Some(cap) = view.item.adaptive_concurrency_cap {
        state.adaptive_notice_label.set_text(&format!(
            "Adaptive limit active: mirror rate-limited concurrency to {cap} connections."
        ));
        state.adaptive_notice_box.set_visible(true);
    } else {
        state.adaptive_notice_box.set_visible(false);
    }

    let mut sorted_segs = view.item.segments.clone();
    sorted_segs.sort_by_key(|s| (s.start_byte, s.segment_id));
    let mut rows = state.conn_rows.borrow_mut();
    if sorted_segs.is_empty() {
        state.conn_empty_label.set_visible(true);
        for row in rows.iter() {
            row.container.set_visible(false);
        }
    } else {
        state.conn_empty_label.set_visible(false);
        while rows.len() < sorted_segs.len() {
            let row = create_progress_conn_row();
            state.conn_list_box.append(&row.container);
            rows.push(row);
        }
        for (idx, seg) in sorted_segs.iter().enumerate() {
            let row = &rows[idx];
            row.container.set_visible(true);
            row.id_label
                .set_text(&format!("Conn #{}", seg.segment_id + 1));
            let span = seg.end_byte.saturating_sub(seg.start_byte);
            let done = seg.written_byte.saturating_sub(seg.start_byte);
            if span > 0 {
                row.range_label.set_text(&format!(
                    "{} - {}",
                    format_bytes(seg.start_byte),
                    format_bytes(seg.end_byte)
                ));
                row.downloaded_label.set_text(&format!(
                    "{} / {}",
                    format_bytes(done),
                    format_bytes(span)
                ));
                row.progress_bar.set_fraction(segment_fraction(seg));
            } else {
                row.range_label.set_text("Stream");
                row.downloaded_label.set_text(&format_bytes(done));
                row.progress_bar
                    .set_fraction(if seg.completed { 1.0 } else { 0.0 });
            }
            if seg.completed {
                row.progress_bar.add_css_class("lindm-conn-done");
            } else {
                row.progress_bar.remove_css_class("lindm-conn-done");
            }
            let seg_speed = view
                .segment_speeds
                .get(&seg.segment_id)
                .copied()
                .unwrap_or(0);
            if view.item.status == PersistedStatus::Downloading && !seg.completed && seg_speed > 0 {
                row.speed_label.set_text(&format_speed(seg_speed));
            } else {
                row.speed_label.set_text("-");
            }
            let seg_status = if seg.completed {
                "Done"
            } else {
                match view.item.status {
                    PersistedStatus::Downloading => {
                        if done > 0 || seg_speed > 0 {
                            "Active"
                        } else {
                            "Waiting"
                        }
                    }
                    PersistedStatus::Queued => "Queued",
                    PersistedStatus::Paused => "Paused",
                    PersistedStatus::Failed => "Failed",
                    PersistedStatus::Completed => "Done",
                }
            };
            row.status_label.set_text(seg_status);
        }
        for row in rows.iter().skip(sorted_segs.len()) {
            row.container.set_visible(false);
        }
    }

    state.current_status.set(view.item.status);
    let in_flight = state.rpc_in_flight.get();
    match view.item.status {
        PersistedStatus::Downloading | PersistedStatus::Queued => {
            state.pause_resume_btn.set_label("Pause");
            state.pause_resume_btn.set_sensitive(!in_flight);
        }
        PersistedStatus::Paused | PersistedStatus::Failed => {
            state.pause_resume_btn.set_label("Resume");
            state.pause_resume_btn.set_sensitive(!in_flight);
        }
        PersistedStatus::Completed => {
            state.pause_resume_btn.set_label("Completed");
            state.pause_resume_btn.set_sensitive(false);
        }
    }
}
