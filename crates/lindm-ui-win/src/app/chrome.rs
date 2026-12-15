use super::*;

impl MainWindowApp {
    pub(super) fn render_top_bar(&mut self, ctx: &egui::Context) {
        let mut open_add = false;
        let mut toggle_settings = false;
        let mut toggle_theme = false;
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
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add(primary_button("+ Add URL", &palette))
                        .on_hover_text("Add download URL (Ctrl+N)")
                        .clicked()
                    {
                        open_add = true;
                    }

                    ui.separator();

                    for (tab, label) in [
                        (FilterTab::All, "All"),
                        (FilterTab::Active, "Active"),
                        (FilterTab::Paused, "Paused"),
                        (FilterTab::Completed, "Completed"),
                    ] {
                        let active = !self.show_settings && self.filter_tab == tab;
                        if ui.add(tab_button(label, active, &palette)).clicked() {
                            self.show_settings = false;
                            self.filter_tab = tab;
                        }
                    }

                    if !self.show_settings && summary.total > 0 {
                        ui.separator();
                        let pause_lbl = count_label("Pause", summary.pausable, summary.total);
                        if ui
                            .add_enabled(summary.pausable > 0, secondary_button(&pause_lbl))
                            .on_hover_text("Pause selected downloads (Space)")
                            .clicked()
                        {
                            batch_pause_ids = Some(pause_ids.clone());
                        }

                        let resume_lbl = count_label("Resume", summary.resumable, summary.total);
                        if ui
                            .add_enabled(summary.resumable > 0, secondary_button(&resume_lbl))
                            .on_hover_text("Resume selected downloads (Space)")
                            .clicked()
                        {
                            batch_resume_ids = Some(resume_ids.clone());
                        }

                        let delete_lbl = count_label("Delete", summary.total, summary.total);
                        if ui
                            .add(secondary_button(&delete_lbl))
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
                            .add(tab_button("About", about_selected, &palette))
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
                        if ui
                            .add(secondary_button(settings_label))
                            .on_hover_text("Toggle Settings (Ctrl+,)")
                            .clicked()
                        {
                            toggle_settings = true;
                        }

                        let next_theme_hint = match self.resolved_theme {
                            ResolvedTheme::Dark => "Switch to Light theme",
                            ResolvedTheme::Light => "Switch to Dark theme",
                        };
                        if ui
                            .add(secondary_button(self.theme_pref.label(self.resolved_theme)))
                            .on_hover_text(next_theme_hint)
                            .clicked()
                        {
                            toggle_theme = true;
                        }

                        if !self.show_settings {
                            let search_btn = tab_button("Search", self.search_open, &palette);
                            if ui
                                .add(search_btn)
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
                        }
                    });
                });
            });

        if open_add {
            self.show_settings = false;
            self.open_add_url_modal(None);
        }
        if toggle_theme {
            self.toggle_theme(ctx);
        }
        if toggle_settings {
            if self.show_settings {
                self.settings_draft = SettingsDraft::from_settings(&self.settings);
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
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Filter:").color(palette.text_muted.to_color32()));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .desired_width((ui.available_width() - 150.0).max(200.0))
                            .hint_text("Search by filename or URL (Esc to close)"),
                    );
                    if self.focus_search {
                        resp.request_focus();
                        self.focus_search = false;
                    }
                    if !self.search_query.is_empty() && ui.add(secondary_button("Clear")).clicked()
                    {
                        self.search_query.clear();
                    }
                    if ui.add(secondary_button("Close")).clicked() {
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
        let mut decision = None;
        egui::TopBottomPanel::top("pairing_banner")
            .frame(banner_frame(&palette))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format_pairing_banner_label(&req));
                    ui.label(
                        egui::RichText::new(&req.code)
                            .monospace()
                            .strong()
                            .size(15.0)
                            .color(palette.accent_link.to_color32()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                approve_ready && !self.pairing_in_flight,
                                primary_button("Approve", &palette),
                            )
                            .clicked()
                        {
                            decision = Some(true);
                        }
                        if ui
                            .add_enabled(!self.pairing_in_flight, secondary_button("Deny"))
                            .clicked()
                        {
                            decision = Some(false);
                        }
                    });
                });
            });
        if let Some(approve) = decision {
            self.respond_to_pairing(ctx, approve);
        }
    }

    pub(super) fn render_update_banner(&mut self, ctx: &egui::Context) {
        let Some((version, release_url)) = self.pending_update.clone() else {
            return;
        };
        let palette = self.palette;
        let mut open_release = false;
        let mut dismiss = false;
        egui::TopBottomPanel::top("update_banner")
            .frame(banner_frame(&palette))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format!("LinDM v{version} is available."));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(secondary_button("Dismiss")).clicked() {
                            dismiss = true;
                        }
                        if ui
                            .add(primary_button("Download Update", &palette))
                            .clicked()
                        {
                            open_release = true;
                        }
                    });
                });
            });
        if open_release {
            open_http_url(&release_url);
        }
        if dismiss {
            self.dismiss_update_banner(ctx);
        }
    }

    pub(super) fn render_status_bar(&self, ctx: &egui::Context) {
        let palette = self.palette;
        let total = self.model.len();
        let active = self.model.active_count();
        let selected = self.selection.len();

        egui::TopBottomPanel::bottom("status_bar")
            .frame(status_bar_frame(&palette))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(&self.status_text);
                    if selected > 0 && !self.show_settings {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!("{selected} selected"))
                                .color(palette.text_muted.to_color32()),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let conn_color = if self.connected {
                            palette.success.to_color32()
                        } else {
                            palette.text_muted.to_color32()
                        };
                        let conn_text = if self.connected {
                            format!("Connected | 127.0.0.1:{}", self.endpoint.port)
                        } else {
                            format!("Disconnected | 127.0.0.1:{}", self.endpoint.port)
                        };
                        ui.label(egui::RichText::new(conn_text).monospace().color(conn_color));
                        ui.separator();
                        let summary_text = format!("{active} active / {total} total");
                        ui.label(
                            egui::RichText::new(summary_text)
                                .monospace()
                                .color(palette.text_muted.to_color32()),
                        );
                    });
                });
            });
    }
}
