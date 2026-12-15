use super::*;

impl MainWindowApp {
    pub(super) fn render_modals(&mut self, ctx: &egui::Context) {
        let palette = self.palette;

        if self.add_modal.open {
            let mut open = self.add_modal.open;
            let mut submit = false;
            let mut cancel = false;
            egui::Window::new("Add Download URL")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .open(&mut open)
                .show(ctx, |ui| {
                    egui::Grid::new("add_url_grid")
                        .num_columns(2)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("URL:");
                            let url_resp = ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.url)
                                    .desired_width(380.0)
                                    .hint_text("https://example.com/file.iso"),
                            );
                            if self.add_modal.focus_url {
                                url_resp.request_focus();
                                self.add_modal.focus_url = false;
                            }
                            if url_resp.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter))
                            {
                                submit = true;
                            }
                            ui.end_row();

                            ui.label("Save as:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.filename)
                                    .desired_width(380.0)
                                    .hint_text("Optional filename override"),
                            );
                            ui.end_row();

                            ui.label("Referer:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.referer)
                                    .desired_width(380.0)
                                    .hint_text("Optional HTTP Referer"),
                            );
                            ui.end_row();

                            ui.label("Checksum:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.add_modal.checksum)
                                    .desired_width(380.0)
                                    .hint_text("Optional sha256:... or sha512:..."),
                            );
                            ui.end_row();
                        });

                    if let Some(err) = &self.add_modal.error {
                        ui.add_space(6.0);
                        ui.colored_label(palette.error.to_color32(), err);
                    }

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !self.add_modal.submitting,
                                primary_button("Download", &palette),
                            )
                            .clicked()
                        {
                            submit = true;
                        }
                        if ui.add(secondary_button("Cancel")).clicked() {
                            cancel = true;
                        }
                    });
                });
            if cancel {
                open = false;
            }
            self.add_modal.open = open;
            if submit && !self.add_modal.submitting {
                self.submit_add_url(ctx);
            }
        }

        if let Some(modal) = &mut self.remove_modal {
            let mut confirm = false;
            let mut cancel = false;
            let count = modal.ids.len();
            let title = if modal.mode == RemoveMode::DeleteFileKeepHistory {
                "Delete File"
            } else if count == 1 {
                "Remove Download"
            } else {
                "Remove Downloads"
            };
            let message = if count == 1 {
                format!("Manage \"{}\"?", modal.first_filename)
            } else {
                format!("Manage {count} selected downloads?")
            };
            let has_completed = !modal.completed_snapshot.is_empty();

            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.label(message);
                    if has_completed {
                        ui.add_space(8.0);
                        for mode in [
                            RemoveMode::RemoveFromList,
                            RemoveMode::DeleteFileKeepHistory,
                            RemoveMode::RemoveAndDeleteFile,
                        ] {
                            ui.radio_value(&mut modal.mode, mode, mode.option_label());
                        }
                        let warn = modal.mode.warning_text();
                        if !warn.is_empty() {
                            ui.add_space(4.0);
                            ui.colored_label(palette.error.to_color32(), warn);
                        }
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(primary_button(modal.mode.confirm_label(), &palette))
                            .clicked()
                        {
                            confirm = true;
                        }
                        if ui.add(secondary_button("Cancel")).clicked() {
                            cancel = true;
                        }
                    });
                });

            if confirm {
                if let Some(taken) = self.remove_modal.take() {
                    match taken.mode {
                        RemoveMode::RemoveFromList => {
                            self.run_batch_remove(ctx, taken.ids, false, taken.completed_snapshot);
                        }
                        RemoveMode::DeleteFileKeepHistory => {
                            let file_ids: Vec<String> = taken
                                .ids
                                .into_iter()
                                .filter(|id| taken.completed_snapshot.contains(id))
                                .collect();
                            self.run_batch_delete_files_only(ctx, file_ids);
                        }
                        RemoveMode::RemoveAndDeleteFile => {
                            self.run_batch_remove(ctx, taken.ids, true, taken.completed_snapshot);
                        }
                    }
                }
            } else if cancel {
                self.remove_modal = None;
            }
        }

        if let Some(front) = self.completion_popups.front_mut() {
            let mut open = true;
            let mut action = CompletionAction::None;
            let dest_path = front.item.dest_path.clone();

            egui::Window::new("Download Complete")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .open(&mut open)
                .show(ctx, |ui| {
                    action = render_completion_contents(
                        ui,
                        &front.item,
                        &mut front.never_show,
                        &palette,
                    );
                });

            if !open && action == CompletionAction::None {
                action = CompletionAction::Close;
            }
            if action != CompletionAction::None {
                if let Some(popped) = self.completion_popups.pop_front() {
                    if popped.never_show {
                        self.disable_completion_dialog(ctx);
                    }
                }
                match action {
                    CompletionAction::OpenFile => open_file(&dest_path),
                    CompletionAction::OpenFolder => open_folder(&dest_path),
                    CompletionAction::Close | CompletionAction::None => {}
                }
            }
        }

        if let Some(modal) = &mut self.properties_modal {
            let item_opt = self.model.get(&modal.download_id).map(|v| v.item.clone());
            if let Some(item) = item_opt {
                let mut open = true;
                let mut close_clicked = false;
                let mut save_clicked = false;
                let mut copy_url_text: Option<String> = None;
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

                egui::Window::new("Download Properties")
                    .collapsible(false)
                    .resizable(false)
                    .default_width(520.0)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .open(&mut open)
                    .show(ctx, |ui| {
                        ui.label(egui::RichText::new(&item.filename).strong().size(15.0));
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);

                        egui::Grid::new("download_properties_grid")
                            .num_columns(2)
                            .spacing([12.0, 8.0])
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new("File Size:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.label(
                                    egui::RichText::new(format_properties_file_size(&item))
                                        .monospace(),
                                );
                                ui.end_row();

                                ui.label(
                                    egui::RichText::new("Status:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.vertical(|ui| {
                                    let status_text = format_properties_status(&item);
                                    if item.status == PersistedStatus::Completed
                                        && item.file_missing
                                    {
                                        ui.colored_label(
                                            palette.warning_border.to_color32(),
                                            status_text,
                                        );
                                    } else {
                                        ui.label(status_text);
                                    }
                                    if item.status == PersistedStatus::Failed {
                                        if let Some(err) = &item.last_error {
                                            ui.colored_label(palette.error.to_color32(), err);
                                        }
                                    }
                                });
                                ui.end_row();

                                ui.label(
                                    egui::RichText::new("Saved To:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.horizontal(|ui| {
                                    let saved_str = item.dest_path.to_string_lossy().into_owned();
                                    let mut saved_ro = saved_str.as_str();
                                    ui.add(
                                        egui::TextEdit::singleline(&mut saved_ro)
                                            .desired_width(250.0)
                                            .interactive(true),
                                    );
                                    if ui.add(secondary_button("Open Folder")).clicked() {
                                        open_folder(&item.dest_path);
                                    }
                                    if item.status == PersistedStatus::Completed
                                        && ui
                                            .add_enabled(
                                                !item.file_missing,
                                                secondary_button("Open File"),
                                            )
                                            .clicked()
                                    {
                                        open_file(&item.dest_path);
                                    }
                                });
                                ui.end_row();

                                if let Some(temp_path) = &item.temp_path {
                                    ui.label(
                                        egui::RichText::new("Temp Path:")
                                            .color(palette.text_muted.to_color32()),
                                    );
                                    let temp_str = temp_path.to_string_lossy().into_owned();
                                    let mut temp_ro = temp_str.as_str();
                                    ui.add(
                                        egui::TextEdit::singleline(&mut temp_ro)
                                            .desired_width(360.0)
                                            .interactive(true),
                                    );
                                    ui.end_row();
                                }

                                ui.label(
                                    egui::RichText::new("URL:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.horizontal(|ui| {
                                    if url_editable {
                                        ui.add(
                                            egui::TextEdit::singleline(&mut modal.url)
                                                .desired_width(360.0),
                                        );
                                    } else {
                                        let mut ro_url = item.url.as_str();
                                        ui.add(
                                            egui::TextEdit::singleline(&mut ro_url)
                                                .desired_width(290.0)
                                                .interactive(true),
                                        );
                                        if ui.add(secondary_button("Copy")).clicked() {
                                            copy_url_text = Some(item.url.clone());
                                        }
                                    }
                                });
                                ui.end_row();

                                if let Some(err) = validation_err.as_ref().or(modal.error.as_ref())
                                {
                                    ui.label("");
                                    ui.colored_label(palette.error.to_color32(), err);
                                    ui.end_row();
                                }

                                ui.label(
                                    egui::RichText::new("Page URL:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                let referer_val = item
                                    .referer
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                ui.horizontal(|ui| {
                                    let mut ref_ro = referer_val.unwrap_or("-");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut ref_ro)
                                            .desired_width(270.0)
                                            .interactive(true),
                                    );
                                    if let Some(ref_url) = referer_val {
                                        if validate_download_url(ref_url).is_ok()
                                            && ui.add(secondary_button("Show Page")).clicked()
                                        {
                                            open_http_url(ref_url);
                                        }
                                    }
                                });
                                ui.end_row();

                                ui.label(
                                    egui::RichText::new("Added On:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.label(
                                    egui::RichText::new(format_timestamp_utc(item.created_at))
                                        .monospace(),
                                );
                                ui.end_row();

                                ui.label(
                                    egui::RichText::new("Last Try / Updated:")
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.label(
                                    egui::RichText::new(format_timestamp_utc(item.updated_at))
                                        .monospace(),
                                );
                                ui.end_row();
                            });

                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if url_editable {
                                let can_save = dirty && validation_err.is_none() && !modal.saving;
                                if ui
                                    .add_enabled(can_save, primary_button("Save", &palette))
                                    .clicked()
                                {
                                    save_clicked = true;
                                }
                            }
                            if ui.add(secondary_button("OK")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });

                if let Some(url) = copy_url_text {
                    ctx.copy_text(url);
                    self.status_text = "URL copied to clipboard".to_string();
                }
                if save_clicked {
                    self.submit_url_update(ctx);
                } else if !open || close_clicked {
                    self.properties_modal = None;
                }
            } else {
                self.properties_modal = None;
            }
        }

        if self.confirm_quit_active {
            let active_count = self.model.active_count();
            let mut confirm_quit = false;
            let mut cancel_quit = false;
            egui::Window::new("Active Downloads in Progress")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    let noun = if active_count == 1 {
                        "download is"
                    } else {
                        "downloads are"
                    };
                    ui.label(format!(
                        "{active_count} active {noun} currently running. Quit LinDM and pause active downloads?"
                    ));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.add(primary_button("Quit LinDM", &palette)).clicked() {
                            confirm_quit = true;
                        }
                        if ui.add(secondary_button("Cancel")).clicked() {
                            cancel_quit = true;
                        }
                    });
                });
            if confirm_quit {
                self.begin_shutdown_all(ctx);
            } else if cancel_quit {
                self.confirm_quit_active = false;
            }
        }
    }
}
