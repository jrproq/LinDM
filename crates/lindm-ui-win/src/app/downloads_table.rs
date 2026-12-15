use super::*;

impl MainWindowApp {
    pub(super) fn render_downloads_view(&mut self, ctx: &egui::Context) {
        let palette = self.palette;
        let visible_ids = self.visible_ids();
        let total_downloads = self.model.len();
        let mut click_event: Option<(String, bool, bool)> = None;
        let mut double_click_id: Option<String> = None;
        let mut context_pause: Option<Vec<String>> = None;
        let mut context_resume: Option<Vec<String>> = None;
        let mut context_delete: Option<(Vec<String>, RemoveMode)> = None;
        let mut context_redownload: Option<String> = None;
        let mut context_properties: Option<String> = None;
        let mut open_add_clicked = false;
        let mut reset_filter_clicked = false;
        let mut copied_url: Option<String> = None;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(palette.canvas.to_color32())
                    .inner_margin(egui::Margin::ZERO),
            )
            .show(ctx, |ui| {
                if visible_ids.is_empty() {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(40.0);
                            if total_downloads == 0 {
                                ui.label(
                                    egui::RichText::new("No downloads yet")
                                        .size(18.0)
                                        .strong(),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new(
                                        "Click + Add URL or press Ctrl+N to start a download, or press Ctrl+V with a URL copied.",
                                    )
                                    .color(palette.text_muted.to_color32()),
                                );
                                ui.add_space(14.0);
                                if ui.add(primary_button("+ Add URL", &palette)).clicked() {
                                    open_add_clicked = true;
                                }
                            } else {
                                ui.label(
                                    egui::RichText::new("No matching downloads")
                                        .size(18.0)
                                        .strong(),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new(
                                        "No downloads match the current status tab or search query.",
                                    )
                                    .color(palette.text_muted.to_color32()),
                                );
                                ui.add_space(14.0);
                                if ui.add(secondary_button("Show All Downloads")).clicked() {
                                    reset_filter_clicked = true;
                                }
                            }
                        });
                    });
                    return;
                }

                ui.spacing_mut().item_spacing.y = 0.0;
                let scroll_reserve = if ui.style().spacing.scroll.floating {
                    0.0
                } else {
                    ui.style().spacing.scroll.bar_width + ui.style().spacing.scroll.bar_outer_margin
                };
                let table_w = ui.available_width();
                let (header_rect, _) =
                    ui.allocate_exact_size(egui::vec2(table_w, 30.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(header_rect, 0.0, palette.chrome.to_color32());
                ui.painter().line_segment(
                    [
                        egui::pos2(header_rect.left(), header_rect.bottom()),
                        egui::pos2(header_rect.right(), header_rect.bottom()),
                    ],
                    egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
                );

                let header_inner = egui::Rect::from_min_max(
                    egui::pos2(header_rect.left() + TABLE_PAD_X, header_rect.top()),
                    egui::pos2(
                        (header_rect.right() - TABLE_PAD_X - scroll_reserve)
                            .max(header_rect.left() + TABLE_PAD_X),
                        header_rect.bottom(),
                    ),
                );
                let header_cols = TableColumnLayout::compute(header_inner.width());
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.filename),
                    "Filename",
                    egui::Align::Min,
                    &palette,
                );
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.size),
                    "Size",
                    egui::Align::Max,
                    &palette,
                );
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.progress),
                    "Progress",
                    egui::Align::Min,
                    &palette,
                );
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.speed),
                    "Speed",
                    egui::Align::Max,
                    &palette,
                );
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.eta),
                    "ETA",
                    egui::Align::Max,
                    &palette,
                );
                header_cell(
                    ui,
                    column_rect(header_inner, header_cols.conns),
                    "Conns",
                    egui::Align::Max,
                    &palette,
                );

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (idx, id) in visible_ids.iter().enumerate() {
                            let Some(view) = self.model.get(id) else {
                                continue;
                            };
                            let is_selected = self.selection.is_selected(id);
                            let has_error = view.item.status == PersistedStatus::Failed
                                && view.item.last_error.is_some();
                            let row_h = if has_error { 48.0 } else { 36.0 };

                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), row_h),
                                egui::Sense::click(),
                            );

                            let row_bg = if is_selected {
                                palette.row_selected.to_color32()
                            } else if row_resp.hovered() {
                                palette.row_hover.to_color32()
                            } else if idx % 2 == 1 {
                                palette.row_alt.to_color32()
                            } else {
                                palette.canvas.to_color32()
                            };

                            ui.painter().rect_filled(row_rect, 0.0, row_bg);
                            ui.painter().line_segment(
                                [
                                    egui::pos2(row_rect.left(), row_rect.bottom()),
                                    egui::pos2(row_rect.right(), row_rect.bottom()),
                                ],
                                egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
                            );

                            let inner_rect = egui::Rect::from_min_max(
                                egui::pos2(row_rect.left() + TABLE_PAD_X, row_rect.top() + 5.0),
                                egui::pos2(
                                    (row_rect.right() - TABLE_PAD_X)
                                        .max(row_rect.left() + TABLE_PAD_X),
                                    row_rect.bottom() - 5.0,
                                ),
                            );
                            let cols = TableColumnLayout::compute(inner_rect.width());

                            let name_rect = column_rect(inner_rect, cols.filename);
                            let name_layout = if has_error {
                                egui::Layout::top_down(egui::Align::Min)
                            } else {
                                egui::Layout::left_to_right(egui::Align::Center)
                            };
                            let mut name_ui = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(name_rect)
                                    .layout(name_layout),
                            );
                            name_ui.set_clip_rect(name_rect.intersect(ui.clip_rect()));
                            name_ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&view.item.filename).strong(),
                                )
                                .truncate()
                                .selectable(false),
                            );
                            if has_error {
                                if let Some(err) = &view.item.last_error {
                                    name_ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(err)
                                                .small()
                                                .color(palette.error.to_color32()),
                                        )
                                        .truncate()
                                        .selectable(false),
                                    );
                                }
                            }

                            let size_text = match view.item.total_bytes {
                                Some(total) => format!(
                                    "{} / {}",
                                    format_bytes(view.item.downloaded_bytes),
                                    format_bytes(total)
                                ),
                                None => format_bytes(view.item.downloaded_bytes),
                            };
                            mono_cell(
                                ui,
                                column_rect(inner_rect, cols.size),
                                &size_text,
                                egui::Align::Max,
                                palette.text.to_color32(),
                            );

                            render_progress_cell(
                                ui,
                                column_rect(inner_rect, cols.progress),
                                view,
                                &palette,
                            );

                            let speed_text = format_speed(view.speed_bps);
                            let speed_color = if view.speed_bps > 0 {
                                palette.text.to_color32()
                            } else {
                                palette.text_muted.to_color32()
                            };
                            mono_cell(
                                ui,
                                column_rect(inner_rect, cols.speed),
                                &speed_text,
                                egui::Align::Max,
                                speed_color,
                            );

                            let eta_text = format_eta(view.eta_seconds);
                            let eta_color = if view.eta_seconds.is_some() {
                                palette.text.to_color32()
                            } else {
                                palette.text_muted.to_color32()
                            };
                            mono_cell(
                                ui,
                                column_rect(inner_rect, cols.eta),
                                &eta_text,
                                egui::Align::Max,
                                eta_color,
                            );

                            let conns_text = format_conns(view);
                            mono_cell(
                                ui,
                                column_rect(inner_rect, cols.conns),
                                &conns_text,
                                egui::Align::Max,
                                palette.text_muted.to_color32(),
                            );

                            if row_resp.double_clicked() {
                                double_click_id = Some(id.clone());
                            } else if row_resp.clicked() {
                                let (ctrl, shift) =
                                    ctx.input(|i| (i.modifiers.command, i.modifiers.shift));
                                click_event = Some((id.clone(), ctrl, shift));
                            }

                            let hover_path = view.item.dest_path.to_string_lossy().into_owned();
                            let status = view.item.status;
                            let file_missing = view.item.file_missing;
                            let url = view.item.url.clone();
                            let dest_path = view.item.dest_path.clone();
                            let row_id = id.clone();

                            row_resp
                                .on_hover_text(hover_path)
                                .context_menu(|ui| {
                                    if is_pausable_status(status) && ui.button("Pause").clicked() {
                                        context_pause = Some(vec![row_id.clone()]);
                                        ui.close_menu();
                                    }
                                    if is_resumable_status(status) && ui.button("Resume").clicked()
                                    {
                                        context_resume = Some(vec![row_id.clone()]);
                                        ui.close_menu();
                                    }
                                    if status == PersistedStatus::Completed
                                        && ui
                                            .add_enabled(!file_missing, egui::Button::new("Open File"))
                                            .clicked()
                                    {
                                        open_file(&dest_path);
                                        ui.close_menu();
                                    }
                                    if ui.button("Open Folder").clicked() {
                                        open_folder(&dest_path);
                                        ui.close_menu();
                                    }
                                    if ui.button("Copy URL").clicked() {
                                        copied_url = Some(url.clone());
                                        ui.close_menu();
                                    }
                                    if status == PersistedStatus::Completed
                                        && ui.button("Redownload").clicked()
                                    {
                                        context_redownload = Some(row_id.clone());
                                        ui.close_menu();
                                    }
                                    if ui.button("Properties").clicked() {
                                        context_properties = Some(row_id.clone());
                                        ui.close_menu();
                                    }
                                    ui.separator();
                                    if ui.button("Remove from list").clicked() {
                                        context_delete =
                                            Some((vec![row_id.clone()], RemoveMode::RemoveFromList));
                                        ui.close_menu();
                                    }
                                    if status == PersistedStatus::Completed && !file_missing {
                                        if ui.button("Delete file (keep in history)").clicked() {
                                            context_delete = Some((
                                                vec![row_id.clone()],
                                                RemoveMode::DeleteFileKeepHistory,
                                            ));
                                            ui.close_menu();
                                        }
                                        if ui.button("Remove from list & delete file").clicked() {
                                            context_delete = Some((
                                                vec![row_id.clone()],
                                                RemoveMode::RemoveAndDeleteFile,
                                            ));
                                            ui.close_menu();
                                        }
                                    }
                                });
                        }
                    });
            });

        if let Some((id, ctrl, shift)) = click_event {
            self.selection.click_row(&id, &visible_ids, ctrl, shift);
        }
        if let Some(id) = double_click_id.or(context_properties) {
            self.selection.select_single(&id);
            self.open_properties_modal(&id);
        }
        if let Some(ids) = context_pause {
            self.run_batch_pause(ctx, ids);
        }
        if let Some(ids) = context_resume {
            self.run_batch_resume(ctx, ids);
        }
        if let Some(id) = context_redownload {
            self.run_redownload(ctx, &id);
        }
        if let Some((ids, mode)) = context_delete {
            if let Some(first) = ids.first() {
                if !self.selection.is_selected(first) {
                    self.selection.select_single(first);
                }
            }
            let target_ids = self.selection.ids_in_order(&visible_ids);
            self.open_remove_modal_for_ids(
                if target_ids.is_empty() {
                    ids
                } else {
                    target_ids
                },
                mode,
            );
        }
        if let Some(url) = copied_url {
            ctx.copy_text(url);
            self.status_text = "URL copied to clipboard".to_string();
        }
        if open_add_clicked {
            self.open_add_url_modal(None);
        }
        if reset_filter_clicked {
            self.filter_tab = FilterTab::All;
            self.search_query.clear();
            self.search_open = false;
        }
    }
}

fn column_rect(inner: egui::Rect, span: ColumnSpan) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(inner.left() + span.x, inner.top()),
        egui::vec2(span.width, inner.height()),
    )
}

fn aligned_cell(ui: &mut egui::Ui, rect: egui::Rect, align: egui::Align, text: egui::RichText) {
    let layout = if align == egui::Align::Max {
        egui::Layout::right_to_left(egui::Align::Center)
    } else {
        egui::Layout::left_to_right(egui::Align::Center)
    };
    let mut cell_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout));
    cell_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    cell_ui.add(egui::Label::new(text).truncate().selectable(false));
}

fn header_cell(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    text: &str,
    align: egui::Align,
    palette: &ThemePalette,
) {
    aligned_cell(
        ui,
        rect,
        align,
        egui::RichText::new(text)
            .small()
            .strong()
            .color(palette.text_muted.to_color32()),
    );
}

fn mono_cell(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    text: &str,
    align: egui::Align,
    color: egui::Color32,
) {
    aligned_cell(
        ui,
        rect,
        align,
        egui::RichText::new(text).monospace().color(color),
    );
}

fn render_progress_cell(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    view: &DownloadView,
    palette: &ThemePalette,
) {
    let gap = 6.0;
    let label_w = 84.0;
    let bar_w = (rect.width() - label_w - gap).max(48.0);
    let label_text = format_status_label(view);
    let indeterminate = view.item.status == PersistedStatus::Downloading
        && view.item.total_bytes.is_none()
        && !view.verifying;

    let clip = rect.intersect(ui.clip_rect());
    let bar_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + bar_w * 0.5, rect.center().y),
        egui::vec2(bar_w, 7.0),
    );
    let painter = ui.painter().with_clip_rect(clip);
    let radius = egui::CornerRadius::same(3);
    painter.rect_filled(bar_rect, radius, palette.progress_track.to_color32());

    let fill_color = match view.item.status {
        PersistedStatus::Completed if view.item.file_missing => palette.warning_border.to_color32(),
        PersistedStatus::Completed => palette.success.to_color32(),
        PersistedStatus::Failed => palette.error.to_color32(),
        PersistedStatus::Downloading | PersistedStatus::Queued => palette.accent.to_color32(),
        PersistedStatus::Paused => palette.text_muted.to_color32(),
    };

    if indeterminate {
        let t = (ui.input(|i| i.time) as f32 * 0.75) % 1.0;
        let seg_w = bar_rect.width() * 0.34;
        let travel = bar_rect.width() - seg_w;
        let offset = if t < 0.5 {
            (t * 2.0) * travel
        } else {
            (1.0 - (t - 0.5) * 2.0) * travel
        };
        let fill_rect = egui::Rect::from_min_size(
            egui::pos2(bar_rect.left() + offset, bar_rect.top()),
            egui::vec2(seg_w, bar_rect.height()),
        );
        painter.rect_filled(fill_rect, radius, fill_color);
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    } else {
        let frac = view.progress_fraction().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
        if frac > 0.0 {
            let fill_rect = egui::Rect::from_min_size(
                bar_rect.min,
                egui::vec2(bar_rect.width() * frac, bar_rect.height()),
            );
            painter.rect_filled(fill_rect, radius, fill_color);
        }
    }

    let label_color = match view.item.status {
        PersistedStatus::Failed => palette.error.to_color32(),
        PersistedStatus::Completed if view.item.file_missing => palette.warning_border.to_color32(),
        PersistedStatus::Completed => palette.success.to_color32(),
        _ => palette.text_muted.to_color32(),
    };
    let label_rect =
        egui::Rect::from_min_max(egui::pos2(rect.left() + bar_w + gap, rect.top()), rect.max);
    mono_cell(ui, label_rect, &label_text, egui::Align::Max, label_color);
}
