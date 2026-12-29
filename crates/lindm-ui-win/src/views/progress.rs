use std::time::Duration;

use lindm_client::{
    format_bytes, format_bytes_precise, format_eta_verbose, format_speed, format_speed_precise,
    is_pausable_status, middle_truncate, palette, progress_window_determinate_fraction,
    segment_bar_slices, segment_fraction, DownloadView,
};
use lindm_core::{PersistedStatus, Settings, MAX_CONNECTIONS, MIN_CONNECTIONS};

use crate::state::{
    ProgressTab, ProgressUiState, ProxyOverrideChoice, PROGRESS_BODY_MARGIN, PROGRESS_BODY_PAD_Y,
    PROGRESS_FOOTER_PAD_Y, PROGRESS_MAIN_BAR_H, PROGRESS_SECTION_GAP_MAIN,
    PROGRESS_SECTION_GAP_SEGMENTS, PROGRESS_SEGMENTS_BAR_H,
};
use crate::theme::egui_theme::{
    add_destructive_button, add_primary_button_enabled, add_subtle_danger_button,
    add_toggle_switch, hint_text, is_reduced_motion, secondary_button, status_pill_colors,
};
use crate::theme::ThemePalette;

use super::{
    paint_check_glyph, paint_copy_glyph, paint_icon_action_button, right_aligned_buttons,
    ProgressActions,
};

fn segment_active_color(is_dark: bool) -> egui::Color32 {
    let (r, g, b) = palette::hex_rgb_u8(if is_dark {
        palette::DARK_SEGMENT_ACTIVE
    } else {
        palette::LIGHT_SEGMENT_ACTIVE
    });
    egui::Color32::from_rgb(r, g, b)
}

fn render_progress_tab_button(
    ui: &mut egui::Ui,
    selected: bool,
    label: &str,
    palette: &ThemePalette,
) -> egui::Response {
    let text_color = if selected {
        palette.text.to_color32()
    } else {
        palette.text_muted.to_color32()
    };
    let fill = if selected {
        palette.surface_active.to_color32()
    } else {
        egui::Color32::TRANSPARENT
    };
    let mut text = egui::RichText::new(label).small().color(text_color);
    if selected {
        text = text.strong();
    }
    let btn = egui::Button::new(text)
        .fill(fill)
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(5))
        .min_size(egui::vec2(0.0, 26.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[allow(clippy::too_many_arguments)]
pub fn render_progress_contents(
    vp_ctx: &egui::Context,
    view: &DownloadView,
    ui_state: &mut ProgressUiState,
    global_settings: &Settings,
    palette: &ThemePalette,
    id: &str,
    cancelling: bool,
) -> ProgressActions {
    let mut actions = ProgressActions::default();
    let confirm_cancel_id = egui::Id::new(("progress_confirm_cancel", id));
    let mut confirming_cancel: bool = vp_ctx
        .data(|d| d.get_temp(confirm_cancel_id))
        .unwrap_or(false);
    if cancelling {
        confirming_cancel = false;
    }

    if !cancelling {
        if vp_ctx.input(|i| i.viewport().close_requested()) {
            actions.close = true;
            return actions;
        }
        if vp_ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            if confirming_cancel {
                confirming_cancel = false;
                vp_ctx.data_mut(|d| d.remove::<bool>(confirm_cancel_id));
            } else {
                actions.close = true;
                return actions;
            }
        }
    }

    let is_dark = vp_ctx.style().visuals.dark_mode;

    // Top Segmented Tab Strip: Download | Options | Connections
    egui::TopBottomPanel::top(egui::Id::new(("progress_tabs_header", id)))
        .frame(
            egui::Frame::NONE
                .fill(palette.chrome.to_color32())
                .inner_margin(egui::Margin::symmetric(PROGRESS_BODY_MARGIN, 9)),
        )
        .show_separator_line(true)
        .show(vp_ctx, |ui| {
            let seg_bg = if is_dark {
                palette.input_bg.to_color32()
            } else {
                palette.row_selected.to_color32()
            };
            egui::Frame::NONE
                .fill(seg_bg)
                .corner_radius(egui::CornerRadius::same(7))
                .inner_margin(egui::Margin::same(2))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        for tab in ProgressTab::ALL {
                            let selected = ui_state.active_tab == tab;
                            if render_progress_tab_button(ui, selected, tab.label(), palette)
                                .clicked()
                            {
                                ui_state.active_tab = tab;
                            }
                        }
                    });
                });
        });

    // Bottom Pinned Action Bar (Fluid Full Width)
    egui::TopBottomPanel::bottom(egui::Id::new(("progress_footer", id)))
        .frame(
            egui::Frame::NONE
                .fill(palette.chrome.to_color32())
                .inner_margin(egui::Margin::symmetric(
                    PROGRESS_BODY_MARGIN,
                    PROGRESS_FOOTER_PAD_Y,
                )),
        )
        .show_separator_line(true)
        .show(vp_ctx, |ui| {
            let is_active = is_pausable_status(view.item.status);
            let is_completed = view.item.status == PersistedStatus::Completed;
            let toggle_label = if is_completed {
                "Completed"
            } else if is_active {
                "Pause"
            } else {
                "Resume"
            };
            if confirming_cancel {
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new("Cancel download and delete partial data?")
                            .color(palette.error.to_color32()),
                    );
                    ui.add_space(8.0);
                    right_aligned_buttons(ui, &["Keep Downloading", "Confirm Cancel"], |ui| {
                        if ui.add(secondary_button("Keep Downloading")).clicked() {
                            vp_ctx.data_mut(|d| d.remove::<bool>(confirm_cancel_id));
                        }
                        if add_destructive_button(ui, "Confirm Cancel", palette).clicked() {
                            vp_ctx.data_mut(|d| d.remove::<bool>(confirm_cancel_id));
                            actions.cancel = true;
                        }
                    });
                });
            } else if cancelling {
                egui::Sides::new().show(
                    ui,
                    |ui| {
                        ui.label(
                            egui::RichText::new("Cancelling download...")
                                .color(palette.text_muted.to_color32()),
                        );
                    },
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let _ = ui.add_enabled(false, secondary_button(toggle_label));
                        let _ = ui.add_enabled(false, secondary_button("Close"));
                        let _ = add_subtle_danger_button(ui, false, "Cancel Download", palette);
                    },
                );
            } else {
                egui::Sides::new().show(
                    ui,
                    |ui| {
                        if add_subtle_danger_button(ui, true, "Cancel Download", palette)
                            .on_hover_text("Abort download and remove partial data")
                            .clicked()
                        {
                            vp_ctx.data_mut(|d| d.insert_temp(confirm_cancel_id, true));
                        }
                    },
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if add_primary_button_enabled(ui, !is_completed, toggle_label, palette)
                            .clicked()
                        {
                            if is_active {
                                actions.pause = true;
                            } else {
                                actions.resume = true;
                            }
                        }
                        if ui
                            .add(secondary_button("Close"))
                            .on_hover_text("Close this window without stopping the download")
                            .clicked()
                        {
                            actions.close = true;
                        }
                    },
                );
            }
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(palette.canvas.to_color32())
                .inner_margin(egui::Margin::symmetric(
                    PROGRESS_BODY_MARGIN,
                    PROGRESS_BODY_PAD_Y,
                )),
        )
        .show(vp_ctx, |ui| match ui_state.active_tab {
            ProgressTab::Download => {
                render_progress_download_tab(vp_ctx, ui, view, palette, is_dark, id, &mut actions);
            }
            ProgressTab::Options => {
                render_progress_options_tab(
                    ui,
                    view,
                    ui_state,
                    global_settings,
                    palette,
                    id,
                    &mut actions,
                );
            }
            ProgressTab::Connections => {
                render_progress_connections_tab(
                    ui,
                    view,
                    ui_state,
                    global_settings,
                    palette,
                    is_dark,
                    id,
                    &mut actions,
                );
            }
        });

    actions
}

fn progress_hairline(ui: &mut egui::Ui, palette: &ThemePalette) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 1.0), egui::Sense::hover());
    ui.painter().line_segment(
        [
            egui::pos2(rect.left(), rect.center().y),
            egui::pos2(rect.right(), rect.center().y),
        ],
        egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
    );
}

#[allow(clippy::too_many_arguments)]
fn render_progress_download_tab(
    vp_ctx: &egui::Context,
    ui: &mut egui::Ui,
    view: &DownloadView,
    palette: &ThemePalette,
    is_dark: bool,
    id: &str,
    actions: &mut ProgressActions,
) {
    let copy_state_id = egui::Id::new(("progress_copied_until", id));
    let now = vp_ctx.input(|i| i.time);
    let copied_until: Option<f64> = vp_ctx.data(|d| d.get_temp(copy_state_id));
    let show_copied = match copied_until {
        Some(until) if now < until => {
            vp_ctx.request_repaint_after(Duration::from_secs_f64((until - now).max(0.05)));
            true
        }
        Some(_) => {
            vp_ctx.data_mut(|d| d.remove::<f64>(copy_state_id));
            false
        }
        None => false,
    };

    // Use exact explicit vertical spacing so the compact single-surface rhythm matches our height budget.
    ui.spacing_mut().item_spacing.y = 0.0;

    // 1. Identity & URL block (compact, borderless, top-aligned, no outer ScrollArea)
    let (pill_bg, pill_fg, pill_text) =
        status_pill_colors(palette, is_dark, view.item.status, view.verifying);
    let row_w = ui.available_width();
    let pill_w = 96.0_f32;
    let title_w = (row_w - pill_w - 10.0).max(120.0);
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(title_w, 24.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let max_chars = ((title_w / 7.5).round() as usize).clamp(28, 140);
                let display_name = middle_truncate(&view.item.filename, max_chars);
                let resp = ui.add(
                    egui::Label::new(
                        egui::RichText::new(display_name)
                            .size(16.0)
                            .strong()
                            .color(palette.text.to_color32()),
                    )
                    .truncate(),
                );
                resp.on_hover_text(&view.item.filename);
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            egui::Frame::NONE
                .fill(pill_bg)
                .corner_radius(egui::CornerRadius::same(12))
                .inner_margin(egui::Margin::symmetric(9, 2))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(pill_text)
                            .small()
                            .strong()
                            .color(pill_fg),
                    );
                });
        });
    });

    if view.item.status == PersistedStatus::Failed {
        if let Some(err) = view.item.last_error.as_deref().filter(|s| !s.is_empty()) {
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(err)
                        .small()
                        .color(palette.error.to_color32()),
                )
                .wrap(),
            );
        }
    }

    ui.add_space(4.0);
    let url_w = (ui.available_width() - 34.0).max(100.0);
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(url_w, 26.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&view.item.url)
                            .small()
                            .color(palette.text_muted.to_color32()),
                    )
                    .truncate(),
                )
                .on_hover_text(&view.item.url);
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let copy_a11y = if show_copied { "Copied" } else { "Copy URL" };
            let copy_tip = if show_copied {
                "URL copied"
            } else {
                "Copy download URL"
            };
            let btn = paint_icon_action_button(
                ui,
                egui::Id::new(("progress_copy_url_btn", id)),
                26.0,
                copy_a11y,
                show_copied,
                palette,
                |painter, rect, color| {
                    if show_copied {
                        paint_check_glyph(painter, rect, palette.success.to_color32());
                    } else {
                        paint_copy_glyph(painter, rect, color);
                    }
                },
            )
            .on_hover_text(copy_tip);
            if btn.clicked() {
                actions.copied_url = Some(view.item.url.clone());
                vp_ctx.data_mut(|d| d.insert_temp(copy_state_id, now + 2.0));
                vp_ctx.request_repaint();
            }
        });
    });

    ui.add_space(14.0);
    progress_hairline(ui, palette);
    ui.add_space(14.0);

    // 2. Compact progress summary and four-column metrics directly on the unified canvas
    let det_frac = progress_window_determinate_fraction(view);
    let transferred_text = match view.item.total_bytes.filter(|&t| t > 0) {
        Some(total) => format!(
            "{} of {}",
            format_bytes_precise(view.item.downloaded_bytes),
            format_bytes_precise(total)
        ),
        None => format_bytes_precise(view.item.downloaded_bytes),
    };

    egui::Sides::new().show(
        ui,
        |ui| {
            ui.label(
                egui::RichText::new(&transferred_text)
                    .monospace()
                    .strong()
                    .color(palette.text.to_color32()),
            );
        },
        |ui| {
            if let Some(frac) = det_frac {
                ui.label(
                    egui::RichText::new(format!("{:.1}%", (frac * 100.0).clamp(0.0, 100.0)))
                        .monospace()
                        .strong()
                        .color(palette.text.to_color32()),
                );
            }
        },
    );

    ui.add_space(14.0);
    let col_w = ((ui.available_width() - 42.0) * 0.25).max(80.0);
    let speed_active = view.item.status == PersistedStatus::Downloading && view.speed_bps > 0;
    let speed_text = if speed_active {
        format_speed_precise(view.speed_bps)
    } else {
        "-".to_string()
    };
    let speed_color = if speed_active {
        palette.accent_link.to_color32()
    } else {
        palette.text.to_color32()
    };
    let eta_text = if view.item.status == PersistedStatus::Downloading {
        format_eta_verbose(view.eta_seconds)
    } else {
        "-".to_string()
    };
    let resumable_text = if view.item.resumable { "Yes" } else { "No" };
    let conn_text = format!("{} active", view.active_connections());

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        let cols = [
            ("Speed", speed_text.as_str(), speed_color),
            ("Remaining", eta_text.as_str(), palette.text.to_color32()),
            ("Resumable", resumable_text, palette.text.to_color32()),
            ("Connections", conn_text.as_str(), palette.text.to_color32()),
        ];
        for (label, value, val_color) in cols {
            ui.allocate_ui_with_layout(
                egui::vec2(col_w, 38.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.label(
                        egui::RichText::new(label)
                            .small()
                            .color(palette.text_muted.to_color32()),
                    );
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(value)
                                .monospace()
                                .strong()
                                .color(val_color),
                        )
                        .truncate(),
                    );
                },
            );
        }
    });

    // 3. Overall Progress bar directly on the unified canvas
    ui.add_space(PROGRESS_SECTION_GAP_MAIN);
    let bar_w = ui.available_width();
    let (bar_rect, _) =
        ui.allocate_exact_size(egui::vec2(bar_w, PROGRESS_MAIN_BAR_H), egui::Sense::hover());
    let bar_radius = egui::CornerRadius::same(6);
    ui.painter()
        .rect_filled(bar_rect, bar_radius, palette.progress_track.to_color32());
    let fill_color = match view.item.status {
        PersistedStatus::Paused => palette.progress_paused.to_color32(),
        PersistedStatus::Completed => palette.success.to_color32(),
        _ => palette.accent_indicator.to_color32(),
    };
    if let Some(frac) = det_frac {
        let fill_w = (bar_rect.width() * frac as f32).clamp(0.0, bar_rect.width());
        if fill_w > 0.0 {
            let fill_rect =
                egui::Rect::from_min_size(bar_rect.min, egui::vec2(fill_w, bar_rect.height()));
            ui.painter().rect_filled(fill_rect, bar_radius, fill_color);
        }
    } else if is_pausable_status(view.item.status) || view.verifying {
        let reduced = is_reduced_motion(vp_ctx);
        let t = if reduced {
            0.375_f32
        } else {
            (vp_ctx.input(|i| i.time) * 0.6).fract() as f32
        };
        let seg_w = bar_rect.width() * 0.25;
        let x = bar_rect.left() + (bar_rect.width() - seg_w) * t;
        let pulse_rect = egui::Rect::from_min_size(
            egui::pos2(x, bar_rect.top()),
            egui::vec2(seg_w, bar_rect.height()),
        );
        ui.painter().rect_filled(pulse_rect, bar_radius, fill_color);
        if !reduced {
            vp_ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    // 4. Unified Segments visualization directly beneath the overall progress bar
    ui.add_space(PROGRESS_SECTION_GAP_SEGMENTS);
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
        let done_cnt = slices.iter().filter(|s| s.completed).count();
        let summary = if view.item.status == PersistedStatus::Downloading {
            format!(
                "{} active · {done_cnt}/{} done",
                view.active_connections(),
                slices.len()
            )
        } else if view.item.resumable {
            format!("{done_cnt}/{} done · Resumable", slices.len())
        } else {
            format!("{done_cnt}/{} done", slices.len())
        };
        (format!("Segments: {}", slices.len()), summary)
    };

    egui::Sides::new().show(
        ui,
        |ui| {
            ui.label(
                egui::RichText::new(&seg_title)
                    .small()
                    .strong()
                    .monospace()
                    .color(palette.text.to_color32()),
            );
        },
        |ui| {
            ui.label(
                egui::RichText::new(&seg_summary)
                    .small()
                    .monospace()
                    .color(palette.text_muted.to_color32()),
            );
        },
    );
    ui.add_space(8.0);
    let strip_w = ui.available_width();
    let (strip_rect, strip_resp) = ui.allocate_exact_size(
        egui::vec2(strip_w, PROGRESS_SEGMENTS_BAR_H),
        egui::Sense::hover(),
    );
    strip_resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::ProgressIndicator,
            true,
            "Download segments bar",
        )
    });
    let strip_radius = egui::CornerRadius::same(5);
    ui.painter().rect_filled(
        strip_rect,
        strip_radius,
        palette.progress_track.to_color32(),
    );
    let active_seg_color = segment_active_color(is_dark);
    if slices.is_empty() {
        if is_pausable_status(view.item.status) || view.verifying {
            let band_w = (strip_rect.width() * 0.28)
                .max(24.0)
                .min(strip_rect.width());
            let band_x = strip_rect.left() + (strip_rect.width() - band_w) * 0.5;
            ui.painter().rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2(band_x, strip_rect.top()),
                    egui::vec2(band_w, strip_rect.height()),
                ),
                strip_radius,
                active_seg_color.linear_multiply(0.65),
            );
        }
    } else {
        let divider_color = if is_dark {
            palette.canvas.to_color32()
        } else {
            egui::Color32::WHITE
        };
        let total_slices = slices.len();
        for (i, slice) in slices.into_iter().enumerate() {
            let x0 = strip_rect.left() + slice.start_frac as f32 * strip_rect.width();
            let fill_w = slice.fill_frac as f32 * strip_rect.width();
            let seg_color = if slice.completed {
                palette.success.to_color32()
            } else if view.item.status == PersistedStatus::Paused {
                palette.progress_paused.to_color32()
            } else {
                active_seg_color
            };
            if fill_w > 0.0 {
                let radius = egui::CornerRadius {
                    nw: if i == 0 { 5 } else { 0 },
                    sw: if i == 0 { 5 } else { 0 },
                    ne: if i + 1 == total_slices && (slice.fill_frac - slice.span_frac).abs() < 1e-4
                    {
                        5
                    } else {
                        0
                    },
                    se: if i + 1 == total_slices && (slice.fill_frac - slice.span_frac).abs() < 1e-4
                    {
                        5
                    } else {
                        0
                    },
                };
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(x0, strip_rect.top()),
                        egui::vec2(fill_w, strip_rect.height()),
                    ),
                    radius,
                    seg_color,
                );
            }
            if i > 0 {
                ui.painter().line_segment(
                    [
                        egui::pos2(x0, strip_rect.top()),
                        egui::pos2(x0, strip_rect.bottom()),
                    ],
                    egui::Stroke::new(1.2_f32, divider_color),
                );
            }
        }
    }
    ui.painter().rect_stroke(
        strip_rect,
        strip_radius,
        egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
        egui::StrokeKind::Inside,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_progress_options_tab(
    ui: &mut egui::Ui,
    view: &DownloadView,
    ui_state: &mut ProgressUiState,
    global_settings: &Settings,
    palette: &ThemePalette,
    id: &str,
    actions: &mut ProgressActions,
) {
    egui::ScrollArea::vertical()
        .id_salt(("progress_options_scroll", id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // 1. Speed limit for this download (single-surface row)
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new("Speed limit for this download")
                            .strong()
                            .color(palette.text.to_color32()),
                    );
                    let hint = if global_settings.general.bandwidth_limit_kbps > 0 {
                        format!(
                            "0 or off inherits global limit ({} KB/s). Applies live.",
                            global_settings.general.bandwidth_limit_kbps
                        )
                    } else {
                        "0 or off inherits global limit (Unlimited). Applies live.".to_string()
                    };
                    ui.label(
                        egui::RichText::new(hint)
                            .small()
                            .color(palette.text_muted.to_color32()),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new("KB/s")
                            .small()
                            .color(palette.text_muted.to_color32()),
                    );
                    let drag = ui.add_enabled(
                        ui_state.speed_limit_enabled,
                        egui::DragValue::new(&mut ui_state.speed_limit_kbps)
                            .range(0..=1_000_000)
                            .speed(32.0),
                    );
                    if drag.changed() {
                        ui_state.options_dirty = true;
                        ui_state.options_feedback = None;
                    }
                    if add_toggle_switch(
                        ui,
                        &mut ui_state.speed_limit_enabled,
                        "Enable speed limit",
                        true,
                        palette,
                    )
                    .changed()
                    {
                        if ui_state.speed_limit_enabled && ui_state.speed_limit_kbps == 0 {
                            ui_state.speed_limit_kbps = 512;
                        }
                        ui_state.options_dirty = true;
                        ui_state.options_feedback = None;
                    }
                });
            });

            ui.add_space(3.0);
            progress_hairline(ui, palette);
            ui.add_space(3.0);

            // 2. Proxy / SOCKS override
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new("Proxy override")
                            .strong()
                            .color(palette.text.to_color32()),
                    );
                    let note = if view.item.status == PersistedStatus::Downloading {
                        "Applies on next reconnect or resume."
                    } else {
                        "Applies when starting or resuming this download."
                    };
                    ui.label(
                        egui::RichText::new(note)
                            .small()
                            .color(palette.text_muted.to_color32()),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    egui::ComboBox::from_id_salt(("progress_proxy_mode", id))
                        .selected_text(ui_state.proxy_choice.label())
                        .show_ui(ui, |ui| {
                            for choice in ProxyOverrideChoice::ALL {
                                if ui
                                    .selectable_value(
                                        &mut ui_state.proxy_choice,
                                        choice,
                                        choice.label(),
                                    )
                                    .changed()
                                {
                                    ui_state.options_dirty = true;
                                    ui_state.options_feedback = None;
                                }
                            }
                        });
                });
            });

            let needs_addr = matches!(
                ui_state.proxy_choice,
                ProxyOverrideChoice::Http | ProxyOverrideChoice::Socks5
            );
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Host")
                        .small()
                        .color(palette.text_muted.to_color32()),
                );
                let host_w = (ui.available_width() - 120.0).max(120.0);
                let host_resp = ui.add_enabled(
                    needs_addr,
                    egui::TextEdit::singleline(&mut ui_state.proxy_host)
                        .desired_width(host_w)
                        .hint_text(hint_text("127.0.0.1 or proxy.local", palette)),
                );
                if host_resp.changed() {
                    ui_state.options_dirty = true;
                    ui_state.options_feedback = None;
                }
                ui.label(
                    egui::RichText::new("Port")
                        .small()
                        .color(palette.text_muted.to_color32()),
                );
                let port_resp = ui.add_enabled(
                    needs_addr,
                    egui::DragValue::new(&mut ui_state.proxy_port).range(1..=65535),
                );
                if port_resp.changed() {
                    ui_state.options_dirty = true;
                    ui_state.options_feedback = None;
                }
            });

            ui.add_space(3.0);
            progress_hairline(ui, palette);
            ui.add_space(3.0);

            // 3. Save location & completion behavior
            let dest_text = view.item.dest_path.to_string_lossy().into_owned();
            ui.horizontal(|ui| {
                let text_w = (ui.available_width() - 110.0).max(120.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(text_w, 34.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.label(
                            egui::RichText::new("Save location")
                                .strong()
                                .color(palette.text.to_color32()),
                        );
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&dest_text)
                                    .small()
                                    .color(palette.text_muted.to_color32()),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&dest_text);
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(secondary_button("Open Folder")).clicked() {
                        actions.open_folder = Some(view.item.dest_path.clone());
                    }
                });
            });

            ui.add_space(4.0);
            if ui
                .checkbox(
                    &mut ui_state.open_folder_on_complete,
                    "Open destination folder when download completes",
                )
                .changed()
            {
                ui_state.options_dirty = true;
                ui_state.options_feedback = None;
            }

            ui.add_space(8.0);
            let options_feedback = ui_state.options_feedback.clone();
            egui::Sides::new().show(
                ui,
                |ui| {
                    if let Some((ref msg, is_err)) = options_feedback {
                        let color = if is_err {
                            palette.error.to_color32()
                        } else {
                            palette.success.to_color32()
                        };
                        ui.label(egui::RichText::new(msg).small().color(color));
                    }
                },
                |ui| {
                    if add_primary_button_enabled(
                        ui,
                        !ui_state.saving_options,
                        "Apply Options",
                        palette,
                    )
                    .clicked()
                    {
                        match ui_state.build_options_from_options_tab(&view.item.options) {
                            Ok(next_opts) => {
                                let proxy_changed_active = next_opts.proxy
                                    != view.item.options.proxy
                                    && view.item.status == PersistedStatus::Downloading;
                                let msg = if proxy_changed_active {
                                    "Saved. Proxy change applies on next resume."
                                } else {
                                    "Options saved."
                                };
                                actions.save_options = Some((next_opts, false, msg));
                            }
                            Err(err) => {
                                ui_state.options_feedback = Some((err, true));
                            }
                        }
                    }
                },
            );
        });
}

#[allow(clippy::too_many_arguments)]
fn render_progress_connections_tab(
    ui: &mut egui::Ui,
    view: &DownloadView,
    ui_state: &mut ProgressUiState,
    global_settings: &Settings,
    palette: &ThemePalette,
    is_dark: bool,
    id: &str,
    actions: &mut ProgressActions,
) {
    // 1. Max Connections Override Bar (flat single-surface header)
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                egui::RichText::new("Max connections")
                    .strong()
                    .color(palette.text.to_color32()),
            );
            let glob_lbl = format!(
                "Use global default ({})",
                global_settings.general.max_connections
            );
            if ui
                .checkbox(&mut ui_state.use_global_connections, glob_lbl)
                .changed()
            {
                ui_state.connections_dirty = true;
                ui_state.connections_feedback = None;
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if add_primary_button_enabled(ui, !ui_state.saving_options, "Apply", palette).clicked()
            {
                match ui_state.build_options_from_connections_tab(&view.item.options) {
                    Ok(next_opts) => {
                        let msg = if view.item.status == PersistedStatus::Downloading {
                            "Connection limit updated live."
                        } else {
                            "Connection limit saved."
                        };
                        actions.save_options = Some((next_opts, true, msg));
                    }
                    Err(err) => {
                        ui_state.connections_feedback = Some((err, true));
                    }
                }
            }
            let drag = ui.add_enabled(
                !ui_state.use_global_connections,
                egui::DragValue::new(&mut ui_state.max_connections)
                    .range(MIN_CONNECTIONS..=MAX_CONNECTIONS),
            );
            if drag.changed() {
                ui_state.connections_dirty = true;
                ui_state.connections_feedback = None;
            }
        });
    });

    if let Some((ref msg, is_err)) = ui_state.connections_feedback {
        ui.add_space(4.0);
        let color = if is_err {
            palette.error.to_color32()
        } else {
            palette.success.to_color32()
        };
        ui.label(egui::RichText::new(msg).small().color(color));
    }

    if let Some(cap) = view.item.adaptive_concurrency_cap {
        ui.add_space(6.0);
        egui::Frame::NONE
            .fill(palette.info_bg.to_color32())
            .stroke(egui::Stroke::new(
                1.0_f32,
                palette.warning_text.to_color32(),
            ))
            .corner_radius(egui::CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    egui::RichText::new(format!(
                        "Adaptive limit active: mirror rate-limited concurrency to {cap} connections."
                    ))
                    .small()
                    .color(palette.warning_text.to_color32()),
                );
            });
    }

    ui.add_space(8.0);
    progress_hairline(ui, palette);

    // 2. Live Per-Connection Breakdown Table (Flat Header + Internal Scroll)
    let mut sorted_segs = view.item.segments.clone();
    sorted_segs.sort_by_key(|s| (s.start_byte, s.segment_id));

    egui::Frame::NONE
        .fill(palette.table_header.to_color32())
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            let w = ui.available_width();
            let bar_w = (w - 434.0).max(48.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let hdr = |ui: &mut egui::Ui, label: &str, width: f32| {
                    ui.add_sized(
                        [width, 16.0],
                        egui::Label::new(
                            egui::RichText::new(label)
                                .small()
                                .strong()
                                .color(palette.text_muted.to_color32()),
                        ),
                    );
                };
                hdr(ui, "Conn", 52.0);
                hdr(ui, "Byte Range", 118.0);
                hdr(ui, "Progress", bar_w);
                hdr(ui, "Downloaded", 118.0);
                hdr(ui, "Speed", 68.0);
                hdr(ui, "Status", 48.0);
            });
        });
    progress_hairline(ui, palette);

    let list_h = ui.available_height().max(96.0);
    egui::ScrollArea::vertical()
        .id_salt(("progress_conns_scroll", id))
        .max_height(list_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if sorted_segs.is_empty() {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("Single-stream transfer (no parallel segments).")
                            .small()
                            .color(palette.text_muted.to_color32()),
                    );
                });
                return;
            }
            let active_seg_color = segment_active_color(is_dark);
            for seg in &sorted_segs {
                let span = seg.end_byte.saturating_sub(seg.start_byte);
                let done = seg.written_byte.saturating_sub(seg.start_byte);
                let frac = if span > 0 {
                    segment_fraction(seg) as f32
                } else if seg.completed {
                    1.0
                } else {
                    0.0
                };
                let range_str = if span > 0 {
                    format!(
                        "{} - {}",
                        format_bytes(seg.start_byte),
                        format_bytes(seg.end_byte)
                    )
                } else {
                    "Stream".to_string()
                };
                let dl_str = if span > 0 {
                    format!("{} / {}", format_bytes(done), format_bytes(span))
                } else {
                    format_bytes(done)
                };
                let seg_speed = view
                    .segment_speeds
                    .get(&seg.segment_id)
                    .copied()
                    .unwrap_or(0);
                let speed_str = if view.item.status == PersistedStatus::Downloading
                    && !seg.completed
                    && seg_speed > 0
                {
                    format_speed(seg_speed)
                } else {
                    "-".to_string()
                };
                let status_str = if seg.completed {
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

                egui::Frame::NONE
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        let w = ui.available_width();
                        let bar_w = (w - 434.0).max(48.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.add_sized(
                                [52.0, 18.0],
                                egui::Label::new(
                                    egui::RichText::new(format!("Conn #{}", seg.segment_id + 1))
                                        .small()
                                        .monospace()
                                        .color(palette.text.to_color32()),
                                )
                                .truncate(),
                            );
                            ui.add_sized(
                                [118.0, 18.0],
                                egui::Label::new(
                                    egui::RichText::new(range_str)
                                        .small()
                                        .monospace()
                                        .color(palette.text_muted.to_color32()),
                                )
                                .truncate(),
                            );
                            let (b_rect, _) = ui
                                .allocate_exact_size(egui::vec2(bar_w, 6.0), egui::Sense::hover());
                            let r = egui::CornerRadius::same(3);
                            ui.painter().rect_filled(
                                b_rect,
                                r,
                                palette.progress_track.to_color32(),
                            );
                            let fill_w = (b_rect.width() * frac).clamp(0.0, b_rect.width());
                            if fill_w > 0.0 {
                                let col = if seg.completed {
                                    palette.success.to_color32()
                                } else {
                                    active_seg_color
                                };
                                ui.painter().rect_filled(
                                    egui::Rect::from_min_size(
                                        b_rect.min,
                                        egui::vec2(fill_w, b_rect.height()),
                                    ),
                                    r,
                                    col,
                                );
                            }
                            ui.add_sized(
                                [118.0, 18.0],
                                egui::Label::new(
                                    egui::RichText::new(dl_str)
                                        .small()
                                        .monospace()
                                        .color(palette.text.to_color32()),
                                )
                                .truncate(),
                            );
                            ui.add_sized(
                                [68.0, 18.0],
                                egui::Label::new(
                                    egui::RichText::new(speed_str)
                                        .small()
                                        .monospace()
                                        .color(palette.text_muted.to_color32()),
                                )
                                .truncate(),
                            );
                            ui.add_sized(
                                [48.0, 18.0],
                                egui::Label::new(
                                    egui::RichText::new(status_str)
                                        .small()
                                        .color(palette.text.to_color32()),
                                )
                                .truncate(),
                            );
                        });
                    });
                progress_hairline(ui, palette);
            }
        });
}
