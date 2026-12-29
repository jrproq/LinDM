use lindm_client::{
    completion_dialog_subtitle, format_properties_file_size, format_properties_status,
    format_timestamp_local, middle_truncate, remove_consequence_copy, DownloadItem, RemoveMode,
};
use lindm_core::{validate_download_url, PersistedStatus};

use crate::state::{AddUrlModalState, PropertiesDraft};
use crate::theme::egui_theme::{
    add_destructive_button, add_primary_button, add_primary_button_enabled, dialog_callout_frame,
    dialog_notice_frame, hint_text, modal_width, pref_group_frame, secondary_button,
};
use crate::theme::ThemePalette;

use super::{
    paint_file_type_glyph, right_aligned_buttons, AddUrlModalAction, CompletionAction,
    PropertiesModalActions, RemoveModalState,
};

pub fn render_add_url_modal(
    ctx: &egui::Context,
    modal: &mut AddUrlModalState,
    palette: &ThemePalette,
) -> AddUrlModalAction {
    let mut submit = false;
    let mut cancel = false;
    let w = modal_width(ctx, 500.0);
    let opt_input_w = (w - 118.0).max(260.0);

    let resp = egui::Modal::new(egui::Id::new("add_url_modal")).show(ctx, |ui| {
        ui.set_width(w);
        ui.set_max_width(w);
        ui.label(egui::RichText::new("Add Download URL").heading().strong());
        ui.add_space(6.0);

        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
        let max_body_h = (ctx.screen_rect().height() - 132.0).max(110.0);
        egui::ScrollArea::vertical()
            .id_salt("add_url_body_scroll")
            .max_height(max_body_h)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.label(egui::RichText::new("URL").strong());
                ui.add_space(2.0);
                let url_resp = ui.add(
                    egui::TextEdit::singleline(&mut modal.url)
                        .desired_width(w)
                        .hint_text(hint_text("https://example.com/file.iso", palette)),
                );
                if modal.focus_url {
                    url_resp.request_focus();
                    modal.focus_url = false;
                }
                if url_resp.lost_focus() && enter_pressed {
                    submit = true;
                }

                ui.add_space(8.0);
                dialog_callout_frame(palette).show(ui, |ui| {
                    ui.set_width((w - 24.0).max(260.0));
                    egui::Grid::new("add_url_grid")
                        .num_columns(2)
                        .spacing([12.0, 6.0])
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new("Save as")
                                    .color(palette.text_muted.to_color32()),
                            );
                            let fn_resp = ui.add(
                                egui::TextEdit::singleline(&mut modal.filename)
                                    .desired_width(opt_input_w)
                                    .hint_text(hint_text("Optional filename override", palette)),
                            );
                            if fn_resp.lost_focus() && enter_pressed {
                                submit = true;
                            }
                            ui.end_row();

                            ui.label(
                                egui::RichText::new("Referer")
                                    .color(palette.text_muted.to_color32()),
                            );
                            let ref_resp = ui.add(
                                egui::TextEdit::singleline(&mut modal.referer)
                                    .desired_width(opt_input_w)
                                    .hint_text(hint_text("Optional HTTP Referer", palette)),
                            );
                            if ref_resp.lost_focus() && enter_pressed {
                                submit = true;
                            }
                            ui.end_row();

                            ui.label(
                                egui::RichText::new("Checksum")
                                    .color(palette.text_muted.to_color32()),
                            );
                            let csum_resp = ui.add(
                                egui::TextEdit::singleline(&mut modal.checksum)
                                    .desired_width(opt_input_w)
                                    .hint_text(hint_text(
                                        "Optional sha256:... or sha512:...",
                                        palette,
                                    )),
                            );
                            if csum_resp.lost_focus() && enter_pressed {
                                submit = true;
                            }
                            ui.end_row();
                        });
                });

                if let Some(err) = &modal.error {
                    ui.add_space(6.0);
                    ui.colored_label(palette.error.to_color32(), err);
                }
            });

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);
        right_aligned_buttons(ui, &["Cancel", "Download"], |ui| {
            if ui
                .add_enabled(!modal.submitting, secondary_button("Cancel"))
                .clicked()
            {
                cancel = true;
            }
            if add_primary_button_enabled(ui, !modal.submitting, "Download", palette).clicked() {
                submit = true;
            }
        });
    });

    if !modal.submitting && (cancel || resp.should_close()) {
        AddUrlModalAction::Cancel
    } else if submit && !modal.submitting {
        AddUrlModalAction::Submit
    } else {
        AddUrlModalAction::None
    }
}

pub fn render_quit_modal(
    ctx: &egui::Context,
    active_count: usize,
    palette: &ThemePalette,
) -> Option<bool> {
    let mut decision = None;
    let w = modal_width(ctx, 420.0);

    let resp = egui::Modal::new(egui::Id::new("confirm_quit_modal")).show(ctx, |ui| {
        ui.set_width(w);
        ui.set_max_width(w);
        let (heading, body) = if active_count == 0 {
            (
                "Quit LinDM",
                "All active downloads have finished. Quit LinDM now?".to_string(),
            )
        } else {
            let noun = if active_count == 1 {
                "download is"
            } else {
                "downloads are"
            };
            (
                "Active Downloads in Progress",
                format!(
                    "{active_count} active or queued {noun} in progress. Quit LinDM and pause active downloads?"
                ),
            )
        };
        ui.label(egui::RichText::new(heading).heading().strong());
        ui.add_space(6.0);
        ui.add(egui::Label::new(body).wrap());
        ui.add_space(12.0);
        ui.separator();
        ui.add_space(8.0);
        right_aligned_buttons(ui, &["Cancel", "Quit LinDM"], |ui| {
            if ui.add(secondary_button("Cancel")).clicked() {
                decision = Some(false);
            }
            if add_destructive_button(ui, "Quit LinDM", palette).clicked() {
                decision = Some(true);
            }
        });
    });

    if decision.is_none() && resp.should_close() {
        decision = Some(false);
    }
    decision
}

pub fn render_completion_modal(
    ctx: &egui::Context,
    item: &DownloadItem,
    never_show: &mut bool,
    palette: &ThemePalette,
) -> CompletionAction {
    let mut action = CompletionAction::None;
    let w = modal_width(ctx, 460.0);

    let resp = egui::Modal::new(egui::Id::new("completion_modal")).show(ctx, |ui| {
        ui.set_width(w);
        ui.set_max_width(w);
        ui.label(egui::RichText::new("Download Complete").heading().strong());
        ui.add_space(6.0);
        action = render_completion_modal_body(ui, item, never_show, palette);
    });

    if resp.should_close() && action == CompletionAction::None {
        action = CompletionAction::Close;
    }
    action
}

pub fn render_completion_window(
    ctx: &egui::Context,
    item: &DownloadItem,
    never_show: &mut bool,
    palette: &ThemePalette,
) -> CompletionAction {
    let mut action = CompletionAction::None;

    egui::TopBottomPanel::bottom("completion_footer")
        .frame(
            egui::Frame::NONE
                .fill(palette.chrome.to_color32())
                .inner_margin(egui::Margin::symmetric(14, 10)),
        )
        .show_separator_line(true)
        .show(ctx, |ui| {
            ui.checkbox(never_show, "Never show this again");
            ui.add_space(6.0);
            right_aligned_buttons(ui, &["Close", "Open Folder", "Open File"], |ui| {
                if ui.add(secondary_button("Close")).clicked() {
                    action = CompletionAction::Close;
                }
                if ui.add(secondary_button("Open Folder")).clicked() {
                    action = CompletionAction::OpenFolder;
                }
                if add_primary_button(ui, "Open File", palette).clicked() {
                    action = CompletionAction::OpenFile;
                }
            });
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(palette.canvas.to_color32())
                .inner_margin(egui::Margin::same(14)),
        )
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("completion_body_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    render_completion_header(ui, item, palette);
                });
        });

    action
}

pub fn render_completion_modal_body(
    ui: &mut egui::Ui,
    item: &DownloadItem,
    never_show: &mut bool,
    palette: &ThemePalette,
) -> CompletionAction {
    render_completion_header(ui, item, palette);
    ui.add_space(10.0);
    ui.checkbox(never_show, "Never show this again");
    ui.add_space(12.0);
    ui.separator();
    ui.add_space(8.0);
    let mut action = CompletionAction::None;
    right_aligned_buttons(ui, &["Close", "Open Folder", "Open File"], |ui| {
        if ui.add(secondary_button("Close")).clicked() {
            action = CompletionAction::Close;
        }
        if ui.add(secondary_button("Open Folder")).clicked() {
            action = CompletionAction::OpenFolder;
        }
        if add_primary_button(ui, "Open File", palette).clicked() {
            action = CompletionAction::OpenFile;
        }
    });
    action
}

fn render_completion_header(ui: &mut egui::Ui, item: &DownloadItem, palette: &ThemePalette) {
    let display_name = middle_truncate(&item.filename, 56);
    let name_resp = ui.add(egui::Label::new(egui::RichText::new(display_name).strong()).wrap());
    if item.filename.chars().count() > 56 {
        name_resp.on_hover_text(&item.filename);
    }
    ui.add_space(4.0);
    let full_subtitle = completion_dialog_subtitle(item);
    let display_subtitle = middle_truncate(&full_subtitle, 64);
    ui.add(
        egui::Label::new(
            egui::RichText::new(display_subtitle).color(palette.text_muted.to_color32()),
        )
        .wrap(),
    )
    .on_hover_text(full_subtitle);
}

pub fn render_properties_modal(
    ctx: &egui::Context,
    item: &DownloadItem,
    modal: &mut PropertiesDraft,
    palette: &ThemePalette,
) -> PropertiesModalActions {
    let mut actions = PropertiesModalActions::default();
    let url_editable = matches!(
        item.status,
        PersistedStatus::Paused | PersistedStatus::Failed
    );
    let dirty = modal.is_url_dirty();
    let validation_err = if url_editable && dirty {
        modal.validate_url().err()
    } else {
        None
    };
    let can_save = url_editable && dirty && validation_err.is_none() && !modal.saving;

    let screen = ctx.screen_rect();
    let modal_w = modal_width(ctx, 540.0);
    let max_scroll_h = (screen.height() - 160.0).max(120.0);
    let fallback_col1_w = (modal_w - 156.0).max(140.0);

    let resp = egui::Modal::new(egui::Id::new("properties_modal")).show(ctx, |ui| {
        ui.set_width(modal_w);
        ui.set_max_width(modal_w);
        ui.label(
            egui::RichText::new("Download Properties")
                .heading()
                .strong(),
        );
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(
                egui::RichText::new(middle_truncate(&item.filename, 60))
                    .color(palette.text_muted.to_color32()),
            )
            .wrap(),
        )
        .on_hover_text(&item.filename);
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);

        egui::ScrollArea::vertical()
            .id_salt("download_properties_scroll")
            .max_height(max_scroll_h)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                egui::Grid::new("download_properties_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        let col1_width = |ui: &egui::Ui| -> f32 {
                            let avail = ui.available_width();
                            if avail > 120.0 {
                                avail.min(fallback_col1_w)
                            } else {
                                fallback_col1_w
                            }
                        };

                        ui.label(
                            egui::RichText::new("File Size:")
                                .color(palette.text_muted.to_color32()),
                        );
                        ui.label(
                            egui::RichText::new(format_properties_file_size(item)).monospace(),
                        );
                        ui.end_row();

                        ui.label(
                            egui::RichText::new("Status:").color(palette.text_muted.to_color32()),
                        );
                        ui.vertical(|ui| {
                            let status_text = format_properties_status(item);
                            if item.status == PersistedStatus::Completed && item.file_missing {
                                ui.colored_label(palette.warning_text.to_color32(), status_text);
                            } else {
                                ui.label(status_text);
                            }
                            if item.status == PersistedStatus::Failed {
                                if let Some(err) = &item.last_error {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(err)
                                                .color(palette.error.to_color32()),
                                        )
                                        .wrap(),
                                    );
                                }
                            }
                        });
                        ui.end_row();

                        ui.label(
                            egui::RichText::new("Saved To:").color(palette.text_muted.to_color32()),
                        );
                        let saved_cell_w = col1_width(ui);
                        let saved_btn_reserve = if item.status == PersistedStatus::Completed {
                            200.0
                        } else {
                            110.0
                        };
                        ui.horizontal_wrapped(|ui| {
                            let saved_str = item.dest_path.to_string_lossy().into_owned();
                            let mut saved_ro = saved_str.as_str();
                            ui.add(
                                egui::TextEdit::singleline(&mut saved_ro)
                                    .desired_width(
                                        (saved_cell_w - saved_btn_reserve).clamp(96.0, 220.0),
                                    )
                                    .interactive(true),
                            );
                            if ui.add(secondary_button("Open Folder")).clicked() {
                                actions.open_folder = Some(item.dest_path.clone());
                            }
                            if item.status == PersistedStatus::Completed
                                && ui
                                    .add_enabled(!item.file_missing, secondary_button("Open File"))
                                    .on_disabled_hover_text("Downloaded file is no longer on disk")
                                    .clicked()
                            {
                                actions.open_file = Some(item.dest_path.clone());
                            }
                        });
                        ui.end_row();

                        if let Some(temp_path) = &item.temp_path {
                            ui.label(
                                egui::RichText::new("Temp Path:")
                                    .color(palette.text_muted.to_color32()),
                            );
                            let temp_cell_w = col1_width(ui);
                            let temp_str = temp_path.to_string_lossy().into_owned();
                            let mut temp_ro = temp_str.as_str();
                            ui.add(
                                egui::TextEdit::singleline(&mut temp_ro)
                                    .desired_width(temp_cell_w)
                                    .interactive(true),
                            );
                            ui.end_row();
                        }

                        ui.label(
                            egui::RichText::new("URL:").color(palette.text_muted.to_color32()),
                        );
                        let url_cell_w = col1_width(ui);
                        ui.horizontal(|ui| {
                            if url_editable {
                                let url_resp = ui.add(
                                    egui::TextEdit::singleline(&mut modal.url)
                                        .desired_width(url_cell_w),
                                );
                                if can_save
                                    && url_resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    actions.save = true;
                                }
                            } else {
                                let mut ro_url = item.url.as_str();
                                ui.add(
                                    egui::TextEdit::singleline(&mut ro_url)
                                        .desired_width((url_cell_w - 70.0).max(100.0))
                                        .interactive(true),
                                );
                                if ui.add(secondary_button("Copy")).clicked() {
                                    actions.copy_url = Some(item.url.clone());
                                }
                            }
                        });
                        ui.end_row();

                        if let Some(err) = validation_err.as_ref().or(modal.error.as_ref()) {
                            ui.label("");
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(err).color(palette.error.to_color32()),
                                )
                                .wrap(),
                            );
                            ui.end_row();
                        }

                        ui.label(
                            egui::RichText::new("Page URL:").color(palette.text_muted.to_color32()),
                        );
                        let referer_val = item
                            .referer
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let can_show_page = referer_val
                            .is_some_and(|ref_url| validate_download_url(ref_url).is_ok());
                        let ref_cell_w = col1_width(ui);
                        ui.horizontal(|ui| {
                            let mut ref_ro = referer_val.unwrap_or("-");
                            let ref_w = if can_show_page {
                                (ref_cell_w - 108.0).max(100.0)
                            } else {
                                ref_cell_w
                            };
                            ui.add(
                                egui::TextEdit::singleline(&mut ref_ro)
                                    .desired_width(ref_w)
                                    .interactive(true),
                            );
                            if can_show_page {
                                if let Some(ref_url) = referer_val {
                                    if ui.add(secondary_button("Show Page")).clicked() {
                                        actions.open_page = Some(ref_url.to_string());
                                    }
                                }
                            }
                        });
                        ui.end_row();

                        ui.label(
                            egui::RichText::new("Added On:").color(palette.text_muted.to_color32()),
                        );
                        ui.label(
                            egui::RichText::new(format_timestamp_local(item.created_at))
                                .monospace(),
                        );
                        ui.end_row();

                        ui.label(
                            egui::RichText::new("Last Try / Updated:")
                                .color(palette.text_muted.to_color32()),
                        );
                        ui.label(
                            egui::RichText::new(format_timestamp_local(item.updated_at))
                                .monospace(),
                        );
                        ui.end_row();
                    });
            });

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);
        let footer_labels: &[&str] = if url_editable {
            &["Cancel", "Save"]
        } else {
            &["Close"]
        };
        right_aligned_buttons(ui, footer_labels, |ui| {
            let dismiss_label = if url_editable { "Cancel" } else { "Close" };
            if ui.add(secondary_button(dismiss_label)).clicked() {
                actions.close = true;
            }
            if url_editable
                && add_primary_button_enabled(ui, can_save, "Save", palette)
                    .on_disabled_hover_text(if modal.saving {
                        "Saving URL..."
                    } else if validation_err.is_some() {
                        "Enter a valid HTTP or HTTPS URL"
                    } else {
                        "No changes to save"
                    })
                    .clicked()
            {
                actions.save = true;
            }
        });
    });

    if resp.should_close() {
        actions.close = true;
    }

    actions
}

/// Returns `Some(true)` on confirm, `Some(false)` on cancel/close, `None` while open.
pub fn render_remove_modal(
    ctx: &egui::Context,
    modal: &mut RemoveModalState,
    palette: &ThemePalette,
) -> Option<bool> {
    let mut decision = None;
    let count = modal.ids.len();
    let has_completed = !modal.completed_snapshot.is_empty();
    let summary_total = modal.summary.total.max(count);
    let completed_present = modal
        .summary
        .completed_present
        .max(modal.completed_snapshot.len());
    let completed_total = modal.summary.completed.max(completed_present);
    let has_incomplete = if modal.summary.total > 0 {
        modal.summary.pausable > 0 || modal.summary.resumable > 0
    } else {
        modal.completed_snapshot.len() < count
    };

    let title = match (modal.mode, count == 1) {
        (RemoveMode::RemoveFromList, true) => "Remove Download".to_string(),
        (RemoveMode::RemoveFromList, false) => format!("Remove {count} Downloads"),
        (RemoveMode::DeleteFileKeepHistory, true) => "Delete File".to_string(),
        (RemoveMode::DeleteFileKeepHistory, false) => {
            if completed_present == 1 {
                "Delete File".to_string()
            } else {
                format!("Delete {completed_present} Files")
            }
        }
        (RemoveMode::RemoveAndDeleteFile, true) => "Remove and Delete File".to_string(),
        (RemoveMode::RemoveAndDeleteFile, false) => format!("Remove and Delete {count} Downloads"),
    };
    let display_name = middle_truncate(&modal.first_filename, 46);
    let is_dark = ctx.style().visuals.dark_mode;
    let w = modal_width(ctx, 440.0);

    let resp = egui::Modal::new(egui::Id::new("remove_download_modal")).show(ctx, |ui| {
        ui.set_width(w);
        ui.set_max_width(w);
        ui.label(
            egui::RichText::new(&title)
                .heading()
                .strong()
                .color(palette.text.to_color32()),
        );
        ui.add_space(8.0);

        let body_max_h = (ctx.screen_rect().height() - 126.0).max(100.0);
        egui::ScrollArea::vertical()
            .id_salt("remove_modal_body_scroll")
            .max_height(body_max_h)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                // Prominent target callout
                dialog_callout_frame(palette).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if count == 1 {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let (icon_rect, _) = ui
                                .allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
                            ui.painter().rect_filled(
                                icon_rect,
                                egui::CornerRadius::same(6),
                                palette.elevated.to_color32(),
                            );
                            paint_file_type_glyph(
                                ui.painter(),
                                icon_rect.shrink(5.5),
                                &modal.first_filename,
                                palette.text_muted.to_color32(),
                            );
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                let name_resp = ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&display_name)
                                            .strong()
                                            .color(palette.text.to_color32()),
                                    )
                                    .truncate(),
                                );
                                if display_name != modal.first_filename {
                                    name_resp.on_hover_text(&modal.first_filename);
                                }
                                if !modal.first_status_subtitle.is_empty() {
                                    ui.label(
                                        egui::RichText::new(&modal.first_status_subtitle)
                                            .small()
                                            .color(palette.text_muted.to_color32()),
                                    );
                                }
                            });
                        });
                    } else {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(
                                egui::RichText::new(format!("{count} selected downloads"))
                                    .strong()
                                    .color(palette.text.to_color32()),
                            );
                            let parts: Vec<String> = [
                                (modal.summary.pausable, "active/queued"),
                                (modal.summary.resumable, "paused/failed"),
                                (modal.summary.completed, "completed"),
                            ]
                            .into_iter()
                            .filter(|(n, _)| *n > 0)
                            .map(|(n, label)| format!("{n} {label}"))
                            .collect();
                            if !parts.is_empty() {
                                ui.label(
                                    egui::RichText::new(parts.join(" · "))
                                        .small()
                                        .color(palette.text_muted.to_color32()),
                                );
                            }
                        });
                    }
                });

                if has_completed {
                    ui.add_space(8.0);
                    pref_group_frame(palette).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for (idx, mode) in [
                            RemoveMode::RemoveFromList,
                            RemoveMode::DeleteFileKeepHistory,
                            RemoveMode::RemoveAndDeleteFile,
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            if idx > 0 {
                                let sep_w = ui.available_width();
                                let (sep_rect, _) = ui.allocate_exact_size(
                                    egui::vec2(sep_w, 1.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().line_segment(
                                    [
                                        egui::pos2(sep_rect.left() + 10.0, sep_rect.center().y),
                                        egui::pos2(sep_rect.right() - 10.0, sep_rect.center().y),
                                    ],
                                    egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
                                );
                            }
                            egui::Frame::NONE
                                .inner_margin(egui::Margin::symmetric(10, 5))
                                .show(ui, |ui| {
                                    ui.radio_value(&mut modal.mode, mode, mode.option_label());
                                });
                        }
                    });
                }

                let (consequence, is_danger) = remove_consequence_copy(
                    modal.mode,
                    summary_total,
                    completed_total,
                    completed_present,
                    has_incomplete,
                );
                ui.add_space(8.0);
                dialog_notice_frame(palette, is_dark, is_danger).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let txt_color = if is_danger {
                        palette.error.to_color32()
                    } else {
                        palette.text_muted.to_color32()
                    };
                    ui.add(
                        egui::Label::new(egui::RichText::new(consequence).small().color(txt_color))
                            .wrap(),
                    );
                });
            });

        ui.add_space(10.0);
        let confirm_label = modal.mode.confirm_label();
        let confirm_destructive = modal.mode != RemoveMode::RemoveFromList || has_incomplete;
        right_aligned_buttons(ui, &["Cancel", confirm_label], |ui| {
            if ui.add(secondary_button("Cancel")).clicked() {
                decision = Some(false);
            }
            let confirm_resp = if confirm_destructive {
                add_destructive_button(ui, confirm_label, palette)
            } else {
                add_primary_button(ui, confirm_label, palette)
            };
            if confirm_resp.clicked() {
                decision = Some(true);
            }
        });
    });

    if decision.is_none() && resp.should_close() {
        decision = Some(false);
    }
    decision
}
