use super::*;

impl MainWindowApp {
    pub(super) fn render_top_bar(&mut self, ctx: &egui::Context) {
        let mut open_add = false;
        let mut toggle_settings = false;
        let mut batch_pause_ids: Option<Vec<String>> = None;
        let mut batch_resume_ids: Option<Vec<String>> = None;
        let mut batch_delete_ids: Option<Vec<String>> = None;

        let selected_views = self.selected_views();
        let summary = SelectionSummary::from_views(&selected_views);
        let pause_ids = filter_view_ids(selected_views.iter().copied(), is_pausable_status);
        let resume_ids = filter_view_ids(selected_views.iter().copied(), is_resumable_status);
        let visible_selected_ids = self.selection.ids_in_order(&self.visible_ids());
        let palette = self.palette;

        egui::TopBottomPanel::top("toolbar")
            .frame(chrome_frame(&palette))
            .show_separator_line(true)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add(primary_button("+ Add URL", &palette))
                        .on_hover_text("Add download URL (Ctrl+N)")
                        .clicked()
                    {
                        open_add = true;
                    }

                    if !self.show_settings && summary.total > 0 {
                        ui.separator();
                        let pause_lbl = count_label("Pause", summary.pausable, summary.total);
                        if ui
                            .add_enabled(
                                summary.pausable > 0,
                                toolbar_button(&pause_lbl, false, &palette),
                            )
                            .on_hover_text("Pause selected downloads (Space)")
                            .clicked()
                        {
                            batch_pause_ids = Some(pause_ids.clone());
                        }

                        let resume_lbl = count_label("Resume", summary.resumable, summary.total);
                        if ui
                            .add_enabled(
                                summary.resumable > 0,
                                toolbar_button(&resume_lbl, false, &palette),
                            )
                            .on_hover_text("Resume selected downloads (Space)")
                            .clicked()
                        {
                            batch_resume_ids = Some(resume_ids.clone());
                        }

                        let delete_lbl = count_label("Delete", summary.total, summary.total);
                        if ui
                            .add(toolbar_button(&delete_lbl, false, &palette))
                            .on_hover_text("Remove selected downloads (Delete / Shift+Delete)")
                            .clicked()
                        {
                            batch_delete_ids = Some(visible_selected_ids.clone());
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let about_selected =
                            self.show_settings && self.settings_tab == SettingsTab::About;
                        if ui
                            .add(toolbar_button("About", about_selected, &palette))
                            .on_hover_text("About LinDM and updates")
                            .clicked()
                        {
                            self.open_settings_tab(ctx, SettingsTab::About);
                        }

                        let settings_label = if self.show_settings {
                            "Downloads"
                        } else {
                            "Settings"
                        };
                        let settings_selected =
                            self.show_settings && self.settings_tab != SettingsTab::About;
                        if ui
                            .add(toolbar_button(settings_label, settings_selected, &palette))
                            .on_hover_text("Toggle Settings (Ctrl+,)")
                            .clicked()
                        {
                            toggle_settings = true;
                        }

                        if !self.show_settings
                            && ui
                                .add(toolbar_button("Search", self.search_open, &palette))
                                .on_hover_text("Filter downloads (Ctrl+F)")
                                .clicked()
                        {
                            self.search_open = !self.search_open;
                            if self.search_open {
                                self.focus_search = true;
                            } else {
                                self.search_query.clear();
                            }
                        }
                    });
                });
            });

        if open_add {
            self.show_settings = false;
            self.settings_dirty = false;
            self.open_add_url_modal(None);
        }
        if toggle_settings {
            if self.show_settings {
                self.settings_draft = SettingsDraft::from_settings(&self.settings);
                self.settings_dirty = false;
                self.settings_error = None;
                self.show_settings = false;
            } else {
                self.open_settings_view(ctx);
            }
        }
        if let Some(ids) = batch_pause_ids {
            self.run_batch_pause(ctx, ids);
        }
        if let Some(ids) = batch_resume_ids {
            self.run_batch_resume(ctx, ids);
        }
        if let Some(ids) = batch_delete_ids {
            self.open_remove_modal_for_ids(ids, RemoveMode::RemoveFromList);
        }
    }

    pub(super) fn render_search_bar(&mut self, ctx: &egui::Context) {
        if !self.search_open || self.show_settings {
            return;
        }
        let palette = self.palette;
        egui::TopBottomPanel::top("search_bar")
            .frame(chrome_frame(&palette))
            .show_separator_line(true)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Search:").color(palette.text_muted.to_color32()));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .desired_width((ui.available_width() - 130.0).max(200.0))
                            .hint_text(hint_text(
                                "Filter by filename or URL (Esc to close)",
                                &palette,
                            )),
                    );
                    if self.focus_search {
                        resp.request_focus();
                        self.focus_search = false;
                    }
                    if !self.search_query.is_empty()
                        && ui.add(toolbar_button("Clear", false, &palette)).clicked()
                    {
                        self.search_query.clear();
                    }
                    if ui.add(toolbar_button("Close", false, &palette)).clicked() {
                        self.search_query.clear();
                        self.search_open = false;
                    }
                });
            });
    }

    pub(super) fn render_pairing_banner(&mut self, ctx: &egui::Context) {
        let Some(req) = self.pairing_queue.active().cloned() else {
            return;
        };
        let approve_ready = self.pairing_queue.active_received_at().is_some_and(|at| {
            Instant::now().saturating_duration_since(at) >= PAIRING_APPROVE_DELAY
        });
        let palette = self.palette;
        if let Some(approve) = crate::views::render_pairing_banner(
            ctx,
            &req,
            approve_ready,
            self.pairing_in_flight,
            &palette,
        ) {
            self.respond_to_pairing(ctx, approve);
        }
    }

    pub(super) fn render_update_banner(&mut self, ctx: &egui::Context) {
        let Some((version, release_url)) = self.pending_update.clone() else {
            return;
        };
        let palette = self.palette;
        match crate::views::render_update_banner(ctx, &version, &palette) {
            crate::views::UpdateBannerAction::OpenRelease => open_http_url(&release_url),
            crate::views::UpdateBannerAction::Dismiss => self.dismiss_update_banner(ctx),
            crate::views::UpdateBannerAction::None => {}
        }
    }

    pub(super) fn render_status_bar(&self, ctx: &egui::Context) {
        crate::views::render_status_bar(
            ctx,
            &self.status_text,
            &self.connection_state,
            self.selection.len(),
            self.show_settings,
            self.model.active_count(),
            self.model.len(),
            &self.palette,
        );
    }
}
