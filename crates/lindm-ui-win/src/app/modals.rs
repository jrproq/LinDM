use super::*;
use crate::views::{
    render_completion_modal_body, render_properties_modal, render_remove_modal, CompletionAction,
};

impl MainWindowApp {
    pub(super) fn render_modals(&mut self, ctx: &egui::Context) {
        let palette = self.palette;

        if self.add_modal.open {
            let mut submit = false;
            let mut cancel = false;
            let resp = egui::Modal::new(egui::Id::new("add_url_modal")).show(ctx, |ui| {
                ui.label(egui::RichText::new("Add Download URL").strong().size(15.0));
                ui.add_space(6.0);
                egui::Grid::new("add_url_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("URL:");
                        let url_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.add_modal.url)
                                .desired_width(380.0)
                                .hint_text(hint_text("https://example.com/file.iso", &palette)),
                        );
                        if self.add_modal.focus_url {
                            url_resp.request_focus();
                            self.add_modal.focus_url = false;
                        }
                        if url_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            submit = true;
                        }
                        ui.end_row();

                        ui.label("Save as:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.add_modal.filename)
                                .desired_width(380.0)
                                .hint_text(hint_text("Optional filename override", &palette)),
                        );
                        ui.end_row();

                        ui.label("Referer:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.add_modal.referer)
                                .desired_width(380.0)
                                .hint_text(hint_text("Optional HTTP Referer", &palette)),
                        );
                        ui.end_row();

                        ui.label("Checksum:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.add_modal.checksum)
                                .desired_width(380.0)
                                .hint_text(hint_text(
                                    "Optional sha256:... or sha512:...",
                                    &palette,
                                )),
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
            if cancel || resp.should_close() {
                self.add_modal.open = false;
            } else if submit && !self.add_modal.submitting {
                self.submit_add_url(ctx);
            }
        }

        if let Some(modal) = &mut self.remove_modal {
            match render_remove_modal(ctx, modal, &palette) {
                Some(true) => {
                    if let Some(taken) = self.remove_modal.take() {
                        match taken.mode {
                            RemoveMode::RemoveFromList => {
                                self.run_batch_remove(
                                    ctx,
                                    taken.ids,
                                    false,
                                    taken.completed_snapshot,
                                );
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
                                self.run_batch_remove(
                                    ctx,
                                    taken.ids,
                                    true,
                                    taken.completed_snapshot,
                                );
                            }
                        }
                    }
                }
                Some(false) => {
                    self.remove_modal = None;
                }
                None => {}
            }
        }

        if let Some(front) = self.completion_popups.front_mut() {
            let mut action = CompletionAction::None;
            let dest_path = front.item.dest_path.clone();

            let resp = egui::Modal::new(egui::Id::new("completion_modal")).show(ctx, |ui| {
                ui.set_min_width(360.0);
                ui.label(egui::RichText::new("Download Complete").strong().size(15.0));
                ui.add_space(6.0);
                action =
                    render_completion_modal_body(ui, &front.item, &mut front.never_show, &palette);
            });

            if resp.should_close() && action == CompletionAction::None {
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
                let actions = render_properties_modal(ctx, &item, modal, &palette);
                if let Some(path) = actions.open_folder {
                    open_folder(&path);
                }
                if let Some(path) = actions.open_file {
                    open_file(&path);
                }
                if let Some(page) = actions.open_page {
                    open_http_url(&page);
                }
                if let Some(url) = actions.copy_url {
                    ctx.copy_text(url);
                    self.status_text = "URL copied to clipboard".to_string();
                }
                if actions.save {
                    self.submit_url_update(ctx);
                } else if actions.close {
                    self.properties_modal = None;
                }
            } else {
                self.properties_modal = None;
            }
        }

        if self.confirm_quit_active {
            let active_count = self.model.active_or_queued_count();
            let mut confirm_quit = false;
            let mut cancel_quit = false;
            let resp = egui::Modal::new(egui::Id::new("confirm_quit_modal")).show(ctx, |ui| {
                ui.set_min_width(360.0);
                ui.label(
                    egui::RichText::new("Active Downloads in Progress")
                        .strong()
                        .size(15.0),
                );
                ui.add_space(6.0);
                let noun = if active_count == 1 {
                    "download is"
                } else {
                    "downloads are"
                };
                ui.label(format!(
                    "{active_count} active or queued {noun} in progress. Quit LinDM and pause active downloads?"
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
            } else if cancel_quit || resp.should_close() {
                self.confirm_quit_active = false;
            }
        }
    }
}
