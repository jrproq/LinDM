use lindm_client::{
    format_row_metadata as format_row_metadata_shared, format_row_primary_metric,
    format_row_size_slot, format_table_size, DownloadTableModel, DownloadView, RemoveMode,
    RowMetadataTone, SelectionSummary,
};
use lindm_core::PersistedStatus;

use crate::state::{ConnectionState, SelectionState, TableViewState, TRANSFER_ROW_HEIGHT};
use crate::theme::egui_theme::{animate_value_motion, ghost_action_button, secondary_button};
use crate::theme::ThemePalette;

use super::{
    can_handle_global_activation_key, paint_file_type_glyph, paint_folder_glyph, paint_keycap,
    paint_more_glyph, paint_pause_glyph, paint_play_glyph, paint_row_icon_button_at,
    DownloadsTableActions,
};

fn format_row_metadata(view: &DownloadView, palette: &ThemePalette) -> (String, egui::Color32) {
    let (text, tone) = format_row_metadata_shared(view);
    let color = match tone {
        RowMetadataTone::Muted => palette.text_muted.to_color32(),
        RowMetadataTone::Complete => palette.success.to_color32(),
        RowMetadataTone::Warning => palette.warning_text.to_color32(),
        RowMetadataTone::Error => palette.error.to_color32(),
    };
    (text, color)
}

#[allow(clippy::too_many_arguments)]
pub fn render_downloads_table(
    ctx: &egui::Context,
    model: &DownloadTableModel,
    visible_ids: &[String],
    selection: &mut SelectionState,
    table_state: &mut TableViewState,
    connection_state: &ConnectionState,
    palette: &ThemePalette,
    allow_keyboard_nav: bool,
) -> DownloadsTableActions {
    let mut actions = DownloadsTableActions::default();
    let total_downloads = model.len();

    let mut keyboard_scrolled_id: Option<String> = None;
    if allow_keyboard_nav && !visible_ids.is_empty() && !ctx.wants_keyboard_input() {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) {
            keyboard_scrolled_id = selection.move_selection(visible_ids, 1);
        } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)) {
            keyboard_scrolled_id = selection.move_selection(visible_ids, -1);
        } else if can_handle_global_activation_key(ctx)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
        {
            if let Some(id) = selection.primary_selected(visible_ids) {
                actions.activate_id = Some(id);
            }
        }
    }

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(palette.canvas.to_color32())
                .inner_margin(egui::Margin::ZERO),
        )
        .show(ctx, |ui| {
            if visible_ids.is_empty() {
                let (badge_kind, title, subtitle, cta_kind) = if total_downloads == 0 {
                    match connection_state {
                        ConnectionState::Disconnected(reason) => (
                            EmptyBadgeKind::Offline,
                            "Cannot reach LinDM service".to_string(),
                            reason.clone(),
                            EmptyCtaKind::None,
                        ),
                        ConnectionState::Connecting => (
                            EmptyBadgeKind::Download,
                            "Connecting to LinDM...".to_string(),
                            "Loading your download list from the background service.".to_string(),
                            EmptyCtaKind::None,
                        ),
                        ConnectionState::Connected if !model.is_initialized() => (
                            EmptyBadgeKind::Download,
                            "Connecting to LinDM...".to_string(),
                            "Loading your download list from the background service.".to_string(),
                            EmptyCtaKind::None,
                        ),
                        ConnectionState::Connected if table_state.search_active => (
                            EmptyBadgeKind::Search,
                            "No matching downloads".to_string(),
                            "No downloads match your search query.".to_string(),
                            EmptyCtaKind::ClearSearch,
                        ),
                        ConnectionState::Connected => (
                            EmptyBadgeKind::Download,
                            "No downloads yet".to_string(),
                            "Add a link from the sidebar or paste a URL from your clipboard."
                                .to_string(),
                            EmptyCtaKind::AddUrl,
                        ),
                    }
                } else if table_state.search_active {
                    (
                        EmptyBadgeKind::Search,
                        "No matching downloads".to_string(),
                        "No downloads match your search query.".to_string(),
                        EmptyCtaKind::ClearSearch,
                    )
                } else {
                    (
                        EmptyBadgeKind::Download,
                        format!(
                            "No {} downloads",
                            table_state.queue_filter.label().to_ascii_lowercase()
                        ),
                        "Switch back to All Downloads to view your queue.".to_string(),
                        EmptyCtaKind::ResetFilter,
                    )
                };

                // Restrained, balanced centered Empty State (no competing orange primary CTA)
                let avail_h = ui.available_height();
                let est_content_h = match cta_kind {
                    EmptyCtaKind::AddUrl => 190.0,
                    EmptyCtaKind::ClearSearch | EmptyCtaKind::ResetFilter => 150.0,
                    EmptyCtaKind::None => 115.0,
                };
                let top_pad = ((avail_h - est_content_h) * 0.44).max(24.0);
                let block_w = (ui.available_width() - 48.0).clamp(240.0, 440.0);
                ui.vertical_centered(|ui| {
                    ui.add_space(top_pad);
                    ui.set_max_width(block_w);
                    paint_empty_state_icon(ui, badge_kind, palette);
                    ui.add_space(12.0);
                    ui.label(egui::RichText::new(title).heading().strong());
                    if !subtitle.is_empty() {
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(subtitle)
                                    .color(palette.text_muted.to_color32()),
                            )
                            .wrap(),
                        );
                    }
                    match cta_kind {
                        EmptyCtaKind::AddUrl => {
                            ui.add_space(12.0);
                            // Verified keyboard shortcuts (Ctrl+N and Ctrl+V)
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let hint_row_w = 240.0;
                                let pad = ((ui.available_width() - hint_row_w) * 0.5).max(0.0);
                                ui.add_space(pad);
                                paint_keycap(ui, "Ctrl+N", palette);
                                ui.label(
                                    egui::RichText::new("Add URL")
                                        .small()
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.label(
                                    egui::RichText::new("·")
                                        .small()
                                        .color(palette.text_muted.to_color32()),
                                );
                                paint_keycap(ui, "Ctrl+V", palette);
                                ui.label(
                                    egui::RichText::new("Paste link")
                                        .small()
                                        .color(palette.text_muted.to_color32()),
                                );
                            });
                            ui.add_space(14.0);
                            if ui
                                .add(ghost_action_button("Add download URL...", palette))
                                .on_hover_text("Add download URL (Ctrl+N)")
                                .clicked()
                            {
                                actions.open_add_clicked = true;
                            }
                        }
                        EmptyCtaKind::ClearSearch => {
                            ui.add_space(14.0);
                            if ui.add(secondary_button("Clear Search")).clicked() {
                                actions.reset_search_clicked = true;
                            }
                        }
                        EmptyCtaKind::ResetFilter => {
                            ui.add_space(14.0);
                            if ui.add(secondary_button("Show All Downloads")).clicked() {
                                actions.reset_filter_clicked = true;
                            }
                        }
                        EmptyCtaKind::None => {}
                    }
                });
                return;
            }

            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            let mut rendered_range = 0..0;

            egui::ScrollArea::vertical()
                .id_salt("downloads_list_scroll")
                .auto_shrink([false, false])
                .show_rows(
                    ui,
                    TRANSFER_ROW_HEIGHT,
                    visible_ids.len(),
                    |ui, row_range| {
                        ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                        rendered_range = row_range.clone();

                        if let Some(target_id) = &keyboard_scrolled_id {
                            if let Some(target_idx) =
                                visible_ids.iter().position(|id| id == target_id)
                            {
                                if !row_range.contains(&target_idx) {
                                    let offset_rows = target_idx as f32 - row_range.start as f32;
                                    let target_y =
                                        ui.cursor().top() + offset_rows * TRANSFER_ROW_HEIGHT;
                                    ui.scroll_to_rect(
                                        egui::Rect::from_x_y_ranges(
                                            ui.clip_rect().x_range(),
                                            target_y..=(target_y + TRANSFER_ROW_HEIGHT),
                                        ),
                                        Some(egui::Align::Center),
                                    );
                                }
                            }
                        }

                        let row_w = ui.available_width().max(200.0);

                        for idx in row_range {
                            let Some(id) = visible_ids.get(idx) else {
                                continue;
                            };
                            let Some(view) = model.get(id) else {
                                continue;
                            };
                            let is_selected = selection.is_selected(id);

                            ui.push_id(id, |ui| {
                                let (row_rect, _) = ui.allocate_exact_size(
                                    egui::vec2(row_w, TRANSFER_ROW_HEIGHT),
                                    egui::Sense::hover(),
                                );
                                if keyboard_scrolled_id.as_deref() == Some(id.as_str()) {
                                    ui.scroll_to_rect(
                                        egui::Rect::from_x_y_ranges(
                                            ui.clip_rect().x_range(),
                                            row_rect.top()..=row_rect.bottom(),
                                        ),
                                        Some(egui::Align::Center),
                                    );
                                }

                                // Reserve right area for 2 quick action buttons (28px each + 4px gap + 14px margin)
                                let actions_w = 72.0_f32;
                                let main_click_rect = egui::Rect::from_min_max(
                                    row_rect.min,
                                    egui::pos2(
                                        (row_rect.right() - actions_w).max(row_rect.left() + 80.0),
                                        row_rect.bottom(),
                                    ),
                                );
                                let row_resp = ui.interact(
                                    main_click_rect,
                                    ui.id().with("row_main"),
                                    egui::Sense::click(),
                                );

                                let pointer_over_row = ctx.input(|i| {
                                    i.pointer.hover_pos().is_some_and(|p| row_rect.contains(p))
                                });
                                let row_bg = if is_selected {
                                    palette.row_selected.to_color32()
                                } else if row_resp.hovered() || pointer_over_row {
                                    palette.row_hover.to_color32()
                                } else {
                                    palette.canvas.to_color32()
                                };

                                ui.painter().rect_filled(row_rect, 0.0, row_bg);
                                if is_selected {
                                    let accent_bar = egui::Rect::from_min_size(
                                        row_rect.min,
                                        egui::vec2(3.0, row_rect.height()),
                                    );
                                    ui.painter().rect_filled(
                                        accent_bar,
                                        0.0,
                                        palette.accent_indicator.to_color32(),
                                    );
                                }
                                if row_resp.has_focus() {
                                    ui.painter().rect_stroke(
                                        row_rect.shrink(1.0),
                                        0.0,
                                        egui::Stroke::new(
                                            1.5_f32,
                                            ui.visuals().selection.stroke.color,
                                        ),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                ui.painter().line_segment(
                                    [
                                        egui::pos2(row_rect.left(), row_rect.bottom()),
                                        egui::pos2(row_rect.right(), row_rect.bottom()),
                                    ],
                                    egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
                                );

                                // Left lighter file-type tonal icon box (28x28)
                                let icon_box = egui::Rect::from_min_size(
                                    egui::pos2(row_rect.left() + 18.0, row_rect.center().y - 14.0),
                                    egui::vec2(28.0, 28.0),
                                );
                                let icon_bg = if ui.visuals().dark_mode {
                                    palette.surface.to_color32()
                                } else {
                                    palette.surface_hover.to_color32()
                                };
                                ui.painter().rect_filled(
                                    icon_box,
                                    egui::CornerRadius::same(6),
                                    icon_bg,
                                );
                                paint_file_type_glyph(
                                    ui.painter(),
                                    icon_box.shrink(6.0),
                                    &view.item.filename,
                                    if is_selected {
                                        palette.text.to_color32()
                                    } else {
                                        palette.text_muted.to_color32()
                                    },
                                );

                                // Fixed 3-tier slot geometry (ZERO vertical or horizontal jumping across states)
                                let center_left = icon_box.right() + 12.0;
                                let center_right =
                                    (row_rect.right() - actions_w - 10.0).max(center_left + 40.0);
                                let center_w = (center_right - center_left).max(40.0);
                                let progress_frac = view.inline_progress_fraction();

                                // Tier 1 (fixed Y): Filename (left) | Downloaded/Total size (right, tabular)
                                let top_y = row_rect.top() + 14.0;
                                let size_text = format_row_size_slot(view);
                                let size_font = egui::TextStyle::Monospace.resolve(ui.style());
                                let size_color = palette.text_muted.to_color32();
                                let size_galley = ui
                                    .fonts(|f| f.layout_no_wrap(size_text, size_font, size_color));
                                let size_w = size_galley.size().x.min(center_w * 0.44);

                                let name_w = (center_w - size_w - 12.0).max(24.0);
                                let name_font = egui::TextStyle::Body.resolve(ui.style());
                                let mut name_job = egui::text::LayoutJob::single_section(
                                    view.item.filename.clone(),
                                    egui::TextFormat {
                                        font_id: name_font,
                                        color: palette.text.to_color32(),
                                        ..Default::default()
                                    },
                                );
                                name_job.wrap = egui::text::TextWrapping {
                                    max_width: name_w,
                                    max_rows: 1,
                                    break_anywhere: true,
                                    overflow_character: Some('…'),
                                };
                                let name_galley = ui.fonts(|f| f.layout_job(name_job));
                                let name_h = name_galley.size().y;
                                let name_rect = egui::Rect::from_min_size(
                                    egui::pos2(center_left, top_y),
                                    egui::vec2(name_w, name_h),
                                );
                                ui.painter().galley(
                                    name_rect.min,
                                    name_galley,
                                    palette.text.to_color32(),
                                );

                                let size_x = (center_right - size_galley.size().x)
                                    .max(name_rect.right() + 6.0);
                                let size_y = top_y + (name_h - size_galley.size().y) * 0.5;
                                ui.painter().galley(
                                    egui::pos2(size_x, size_y),
                                    size_galley,
                                    size_color,
                                );

                                // Tier 2 (fixed Y): Slim 4px P3 progress track ONLY when inline_progress_fraction() is Some
                                let bar_y = row_rect.top() + 42.0;
                                if let Some(frac) = progress_frac {
                                    let animated_frac = animate_value_motion(
                                        ctx,
                                        ui.id().with("row_progress_fill"),
                                        frac as f32,
                                        0.13,
                                    );
                                    let bar_h = 4.0_f32;
                                    let bar_rect = egui::Rect::from_min_size(
                                        egui::pos2(center_left, bar_y),
                                        egui::vec2(center_w, bar_h),
                                    )
                                    .intersect(ui.clip_rect());
                                    if bar_rect.width() > 1.0 && bar_rect.height() > 0.5 {
                                        let track_color = if is_selected {
                                            palette.progress_track_selected.to_color32()
                                        } else {
                                            palette.progress_track.to_color32()
                                        };
                                        let fill_color =
                                            if view.item.status == PersistedStatus::Paused {
                                                palette.progress_paused.to_color32()
                                            } else {
                                                palette.accent_indicator.to_color32()
                                            };
                                        let radius = egui::CornerRadius::same(2);
                                        ui.painter().rect_filled(bar_rect, radius, track_color);
                                        let fill_w = (bar_rect.width() * animated_frac)
                                            .clamp(0.0, bar_rect.width());
                                        if fill_w > 0.5 {
                                            let fill_rect = egui::Rect::from_min_size(
                                                bar_rect.min,
                                                egui::vec2(fill_w, bar_rect.height()),
                                            );
                                            ui.painter().rect_filled(fill_rect, radius, fill_color);
                                        }
                                    }
                                }

                                // Tier 3 (fixed Y): Status + source host (left) | Active speed & ETA or date (right, tabular)
                                let meta_y = row_rect.top() + 56.0;
                                let (metric_text, metric_active) = format_row_primary_metric(view);
                                let metric_font = egui::TextStyle::Monospace.resolve(ui.style());
                                let metric_color = if metric_active {
                                    palette.accent_link.to_color32()
                                } else {
                                    palette.text_muted.to_color32()
                                };
                                let metric_galley = ui.fonts(|f| {
                                    f.layout_no_wrap(metric_text, metric_font, metric_color)
                                });
                                let metric_w = metric_galley.size().x.min(center_w * 0.44);

                                let (meta_text, meta_color) = format_row_metadata(view, palette);
                                let meta_font = egui::TextStyle::Small.resolve(ui.style());
                                let meta_w = (center_w - metric_w - 12.0).max(24.0);
                                let mut meta_job = egui::text::LayoutJob::single_section(
                                    meta_text.clone(),
                                    egui::TextFormat {
                                        font_id: meta_font,
                                        color: meta_color,
                                        ..Default::default()
                                    },
                                );
                                meta_job.wrap = egui::text::TextWrapping {
                                    max_width: meta_w,
                                    max_rows: 1,
                                    break_anywhere: true,
                                    overflow_character: Some('…'),
                                };
                                let meta_galley = ui.fonts(|f| f.layout_job(meta_job));
                                let meta_h = meta_galley.size().y;
                                ui.painter().galley(
                                    egui::pos2(center_left, meta_y),
                                    meta_galley,
                                    meta_color,
                                );

                                let metric_x = (center_right - metric_galley.size().x)
                                    .max(center_left + meta_w + 6.0);
                                let metric_y = meta_y + (meta_h - metric_galley.size().y) * 0.5;
                                ui.painter().galley(
                                    egui::pos2(metric_x, metric_y),
                                    metric_galley,
                                    metric_color,
                                );

                                // Right-aligned consistent actions: Primary contextual action + Overflow menu
                                let btn_size = 28.0_f32;
                                let btn_y = row_rect.center().y - btn_size * 0.5;
                                let more_rect = egui::Rect::from_min_size(
                                    egui::pos2(row_rect.right() - 14.0 - btn_size, btn_y),
                                    egui::vec2(btn_size, btn_size),
                                );
                                let primary_rect = egui::Rect::from_min_size(
                                    egui::pos2(more_rect.left() - 4.0 - btn_size, btn_y),
                                    egui::vec2(btn_size, btn_size),
                                );

                                match view.item.status {
                                    PersistedStatus::Downloading | PersistedStatus::Queued => {
                                        let lbl = format!("Pause {}", view.item.filename);
                                        let resp = paint_row_icon_button_at(
                                            ui,
                                            primary_rect,
                                            ui.id().with("row_pause"),
                                            &lbl,
                                            true,
                                            palette,
                                            paint_pause_glyph,
                                        )
                                        .on_hover_text("Pause");
                                        if resp.clicked() {
                                            actions.row_pause_id = Some(id.clone());
                                        }
                                    }
                                    PersistedStatus::Paused | PersistedStatus::Failed => {
                                        let lbl = format!("Resume {}", view.item.filename);
                                        let resp = paint_row_icon_button_at(
                                            ui,
                                            primary_rect,
                                            ui.id().with("row_resume"),
                                            &lbl,
                                            true,
                                            palette,
                                            paint_play_glyph,
                                        )
                                        .on_hover_text("Resume");
                                        if resp.clicked() {
                                            actions.row_resume_id = Some(id.clone());
                                        }
                                    }
                                    PersistedStatus::Completed => {
                                        let lbl = format!("Open Folder {}", view.item.filename);
                                        let enabled = !view.item.file_missing;
                                        let resp = paint_row_icon_button_at(
                                            ui,
                                            primary_rect,
                                            ui.id().with("row_open_folder"),
                                            &lbl,
                                            enabled,
                                            palette,
                                            paint_folder_glyph,
                                        )
                                        .on_hover_text("Open Folder");
                                        if enabled && resp.clicked() {
                                            actions.open_folder = Some(view.item.dest_path.clone());
                                        }
                                    }
                                }

                                let more_lbl = format!("More actions {}", view.item.filename);
                                let more_popup_id = ui.make_persistent_id(("row_more_menu", id));
                                let more_resp = paint_row_icon_button_at(
                                    ui,
                                    more_rect,
                                    ui.id().with("row_more"),
                                    &more_lbl,
                                    true,
                                    palette,
                                    paint_more_glyph,
                                )
                                .on_hover_text("More actions");
                                if more_resp.clicked() {
                                    ui.memory_mut(|m| m.toggle_popup(more_popup_id));
                                }
                                egui::popup_below_widget(
                                    ui,
                                    more_popup_id,
                                    &more_resp,
                                    egui::PopupCloseBehavior::CloseOnClick,
                                    |ui| {
                                        ui.set_min_width(180.0);
                                        render_row_menu_items(
                                            ui,
                                            id,
                                            view,
                                            is_selected,
                                            selection,
                                            visible_ids,
                                            model,
                                            &mut actions,
                                        );
                                    },
                                );

                                // Accessible row label & keyboard/pointer interactions
                                let size_text = format_table_size(view);
                                row_resp.widget_info(|| {
                                    egui::WidgetInfo::selected(
                                        egui::WidgetType::SelectableLabel,
                                        true,
                                        is_selected,
                                        format!(
                                            "{}, {}, {}",
                                            view.item.filename, size_text, meta_text
                                        ),
                                    )
                                });

                                let row_enter = allow_keyboard_nav
                                    && row_resp.has_focus()
                                    && ctx.input_mut(|i| {
                                        i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                                    });
                                let row_space = !row_enter
                                    && allow_keyboard_nav
                                    && row_resp.has_focus()
                                    && ctx.input_mut(|i| {
                                        i.consume_key(egui::Modifiers::NONE, egui::Key::Space)
                                    });

                                if row_enter || row_resp.double_clicked() {
                                    actions.activate_id = Some(id.clone());
                                } else if row_space {
                                    actions.toggle_pause_id = Some(id.clone());
                                } else if row_resp.clicked() {
                                    let (ctrl, shift) =
                                        ctx.input(|i| (i.modifiers.command, i.modifiers.shift));
                                    actions.click_event = Some((id.clone(), ctrl, shift));
                                }

                                let hover_tip = if !row_resp.hovered() {
                                    None
                                } else if view.item.status == PersistedStatus::Failed {
                                    view.item
                                        .last_error
                                        .as_ref()
                                        .map(|err| format!("Error: {err}"))
                                } else if ctx.input(|i| {
                                    i.pointer
                                        .hover_pos()
                                        .is_some_and(|pos| name_rect.contains(pos))
                                }) {
                                    let font_id = egui::TextStyle::Body.resolve(ui.style());
                                    let full_w = ui.fonts(|f| {
                                        f.layout_no_wrap(
                                            view.item.filename.clone(),
                                            font_id,
                                            egui::Color32::WHITE,
                                        )
                                        .size()
                                        .x
                                    });
                                    (full_w > name_rect.width() + 0.5)
                                        .then(|| view.item.filename.clone())
                                } else {
                                    None
                                };

                                let row_resp = if let Some(tip) = hover_tip {
                                    row_resp.on_hover_text(tip)
                                } else {
                                    row_resp
                                };
                                row_resp.context_menu(|ui| {
                                    render_row_menu_items(
                                        ui,
                                        id,
                                        view,
                                        is_selected,
                                        selection,
                                        visible_ids,
                                        model,
                                        &mut actions,
                                    );
                                });
                            });
                        }
                    },
                );

            table_state.visible_row_range = rendered_range;
        });

    actions
}

#[derive(Clone, Copy)]
enum EmptyBadgeKind {
    Download,
    Search,
    Offline,
}

#[derive(Clone, Copy)]
enum EmptyCtaKind {
    None,
    AddUrl,
    ClearSearch,
    ResetFilter,
}

fn paint_empty_state_icon(ui: &mut egui::Ui, kind: EmptyBadgeKind, palette: &ThemePalette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
    let fg = match kind {
        EmptyBadgeKind::Offline => palette.error.to_color32(),
        EmptyBadgeKind::Download | EmptyBadgeKind::Search => palette.text_muted.to_color32(),
    };
    let painter = ui.painter();
    let c = rect.center();
    let stroke = egui::Stroke::new(2.0_f32, fg);
    match kind {
        EmptyBadgeKind::Download => {
            painter.line_segment(
                [egui::pos2(c.x, c.y - 10.0), egui::pos2(c.x, c.y + 4.0)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(c.x - 5.5, c.y - 1.0), egui::pos2(c.x, c.y + 4.5)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(c.x + 5.5, c.y - 1.0), egui::pos2(c.x, c.y + 4.5)],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - 9.0, c.y + 10.0),
                    egui::pos2(c.x + 9.0, c.y + 10.0),
                ],
                stroke,
            );
        }
        EmptyBadgeKind::Search => {
            painter.circle_stroke(egui::pos2(c.x - 2.0, c.y - 2.0), 7.5, stroke);
            painter.line_segment(
                [
                    egui::pos2(c.x + 3.5, c.y + 3.5),
                    egui::pos2(c.x + 9.5, c.y + 9.5),
                ],
                stroke,
            );
        }
        EmptyBadgeKind::Offline => {
            painter.circle_stroke(c, 9.5, stroke);
            painter.line_segment(
                [
                    egui::pos2(c.x - 6.0, c.y - 6.0),
                    egui::pos2(c.x + 6.0, c.y + 6.0),
                ],
                stroke,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_row_menu_items(
    ui: &mut egui::Ui,
    id: &str,
    view: &DownloadView,
    is_selected: bool,
    selection: &SelectionState,
    visible_ids: &[String],
    model: &DownloadTableModel,
    actions: &mut DownloadsTableActions,
) {
    let menu_summary = if is_selected && selection.len() > 1 {
        let views: Vec<&DownloadView> = visible_ids
            .iter()
            .filter(|vid| selection.is_selected(vid))
            .filter_map(|vid| model.get(vid))
            .collect();
        if views.is_empty() {
            SelectionSummary::from_views(&[view])
        } else {
            SelectionSummary::from_views(&views)
        }
    } else {
        SelectionSummary::from_views(&[view])
    };
    let single_row = menu_summary.total == 1;
    let status = view.item.status;
    let file_missing = view.item.file_missing;
    if single_row
        && status != PersistedStatus::Completed
        && ui.button("Show Progress Window").clicked()
    {
        actions.context_show_progress = Some(id.to_string());
        ui.close_menu();
    }
    if menu_summary.pausable > 0 && ui.button("Pause").clicked() {
        actions.context_pause = Some(vec![id.to_string()]);
        ui.close_menu();
    }
    if menu_summary.resumable > 0 && ui.button("Resume").clicked() {
        actions.context_resume = Some(vec![id.to_string()]);
        ui.close_menu();
    }
    if single_row
        && status == PersistedStatus::Completed
        && ui
            .add_enabled(!file_missing, egui::Button::new("Open File"))
            .on_disabled_hover_text("Downloaded file is no longer on disk")
            .clicked()
    {
        actions.open_file = Some(view.item.dest_path.clone());
        ui.close_menu();
    }
    if single_row && ui.button("Open Folder").clicked() {
        actions.open_folder = Some(view.item.dest_path.clone());
        ui.close_menu();
    }
    if single_row && ui.button("Copy URL").clicked() {
        actions.copied_url = Some(view.item.url.clone());
        ui.close_menu();
    }
    if menu_summary.single_redownloadable && ui.button("Redownload").clicked() {
        actions.context_redownload = Some(id.to_string());
        ui.close_menu();
    }
    if single_row && ui.button("Properties").clicked() {
        actions.context_properties = Some(id.to_string());
        ui.close_menu();
    }
    ui.separator();
    if ui.button("Remove from list").clicked() {
        actions.context_delete = Some((vec![id.to_string()], RemoveMode::RemoveFromList));
        ui.close_menu();
    }
    if menu_summary.completed_present > 0 {
        if ui.button("Delete file (keep in history)").clicked() {
            actions.context_delete =
                Some((vec![id.to_string()], RemoveMode::DeleteFileKeepHistory));
            ui.close_menu();
        }
        if ui.button("Remove from list & delete file").clicked() {
            actions.context_delete = Some((vec![id.to_string()], RemoveMode::RemoveAndDeleteFile));
            ui.close_menu();
        }
    }
}
