use super::*;

fn section_heading(ui: &mut egui::Ui, title: &str) {
    ui.label(egui::RichText::new(title).strong().size(13.5));
    ui.add_space(4.0);
}

fn section_divider(ui: &mut egui::Ui) {
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(10.0);
}

impl MainWindowApp {
    pub(super) fn render_settings_view(&mut self, ctx: &egui::Context) {
        let mut trigger_save = false;
        let mut trigger_cancel = false;
        let mut trigger_check_updates = false;
        let mut pick_target: Option<FolderPickTarget> = None;
        let mut copy_token = false;
        let mut next_theme: Option<ThemePreference> = None;
        let palette = self.palette;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(palette.canvas.to_color32())
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Settings").size(16.0).strong());
                    if self.settings_loading {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("Refreshing...")
                                .color(palette.text_muted.to_color32()),
                        );
                    }
                });
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    for (tab, label) in [
                        (SettingsTab::General, "General"),
                        (SettingsTab::Proxy, "Proxy / Socks"),
                        (SettingsTab::Passwords, "Passwords"),
                        (SettingsTab::About, "About"),
                    ] {
                        if ui
                            .add(toolbar_button(label, self.settings_tab == tab, &palette))
                            .clicked()
                        {
                            self.settings_tab = tab;
                        }
                    }
                });
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(10.0);

                let prev_draft = self.settings_draft.clone();
                let footer_h = 52.0;
                let scroll_h = (ui.available_height() - footer_h).max(160.0);
                egui::ScrollArea::vertical()
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.settings_tab {
                        SettingsTab::General => {
                            self.render_settings_general_tab(
                                ui,
                                &mut pick_target,
                                &mut copy_token,
                                &mut next_theme,
                            );
                        }
                        SettingsTab::Proxy => {
                            self.render_settings_proxy_tab(ui);
                        }
                        SettingsTab::Passwords => {
                            self.render_settings_passwords_tab(ui, &palette);
                        }
                        SettingsTab::About => {
                            self.render_settings_about_tab(
                                ui,
                                &palette,
                                &mut trigger_check_updates,
                            );
                        }
                    });
                if self.settings_draft != prev_draft {
                    self.settings_dirty = true;
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!self.settings_saving, primary_button("Save", &palette))
                        .clicked()
                    {
                        trigger_save = true;
                    }
                    if ui.add(secondary_button("Cancel")).clicked() {
                        trigger_cancel = true;
                    }
                    if let Some(err) = &self.settings_error {
                        ui.add_space(8.0);
                        ui.colored_label(palette.error.to_color32(), err);
                    }
                });
            });

        if let Some(pref) = next_theme {
            self.set_theme(ctx, pref);
        }
        if trigger_check_updates {
            self.check_updates_async(ctx, true);
        }
        if let Some(target) = pick_target {
            self.pick_folder(ctx, target);
        }
        if copy_token {
            match self.endpoint.read_extension_token() {
                Ok(token) => {
                    ctx.copy_text(token);
                    self.token_copy_feedback = Some("Copied to clipboard".to_string());
                }
                Err(_) => {
                    self.token_copy_feedback = Some("Extension token unavailable".to_string());
                }
            }
        }
        if trigger_save {
            self.save_settings(ctx);
        }
        if trigger_cancel {
            self.settings_draft = SettingsDraft::from_settings(&self.settings);
            self.settings_dirty = false;
            self.settings_error = None;
            self.show_settings = false;
        }
    }

    fn render_settings_general_tab(
        &mut self,
        ui: &mut egui::Ui,
        pick_target: &mut Option<FolderPickTarget>,
        copy_token: &mut bool,
        next_theme: &mut Option<ThemePreference>,
    ) {
        let palette = self.palette;

        section_heading(ui, "Appearance");
        egui::Grid::new("settings_appearance_grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label("Theme:");
                ui.horizontal(|ui| {
                    let mut selected = self.theme_pref;
                    if ui
                        .radio_value(&mut selected, ThemePreference::Light, "Light")
                        .changed()
                    {
                        *next_theme = Some(ThemePreference::Light);
                    }
                    if ui
                        .radio_value(&mut selected, ThemePreference::Dark, "Dark")
                        .changed()
                    {
                        *next_theme = Some(ThemePreference::Dark);
                    }
                });
                ui.end_row();
            });

        section_divider(ui);
        section_heading(ui, "Folders");
        egui::Grid::new("settings_folders_grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label("Download folder:");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_draft.download_dir)
                            .desired_width(380.0),
                    );
                    if ui
                        .add_enabled(!self.picking_folder, secondary_button("..."))
                        .on_hover_text("Browse for Download folder")
                        .clicked()
                    {
                        *pick_target = Some(FolderPickTarget::DownloadDir);
                    }
                });
                ui.end_row();

                ui.label("Temporary folder:");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings_draft.temp_dir)
                            .desired_width(380.0),
                    );
                    if ui
                        .add_enabled(!self.picking_folder, secondary_button("..."))
                        .on_hover_text("Browse for Temporary folder")
                        .clicked()
                    {
                        *pick_target = Some(FolderPickTarget::TempDir);
                    }
                });
                ui.end_row();
            });

        section_divider(ui);
        section_heading(ui, "Connections and Speed");
        egui::Grid::new("settings_connections_grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label("Max connections:");
                ui.add(
                    egui::DragValue::new(&mut self.settings_draft.max_connections)
                        .range(MIN_CONNECTIONS..=MAX_CONNECTIONS),
                );
                ui.end_row();

                ui.label("Max concurrent downloads:");
                ui.add(
                    egui::DragValue::new(&mut self.settings_draft.max_concurrent_downloads)
                        .range(MIN_CONCURRENT_DOWNLOADS..=MAX_CONCURRENT_DOWNLOADS),
                );
                ui.end_row();

                ui.label("Start connections:");
                let spawn_label = match self.settings_draft.spawn_mode {
                    SpawnMode::AllAtOnce => "All at once",
                    SpawnMode::OneByOne => "One by one",
                };
                egui::ComboBox::from_id_salt("spawn_mode_combo")
                    .selected_text(spawn_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.settings_draft.spawn_mode,
                            SpawnMode::AllAtOnce,
                            "All at once",
                        );
                        ui.selectable_value(
                            &mut self.settings_draft.spawn_mode,
                            SpawnMode::OneByOne,
                            "One by one",
                        );
                    });
                ui.end_row();

                ui.label("Speed limit (KB/s, 0 = unlimited):");
                ui.add(
                    egui::DragValue::new(&mut self.settings_draft.bandwidth_limit_kbps)
                        .range(0..=1_000_000),
                );
                ui.end_row();

                ui.label("Default User-Agent:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings_draft.default_ua)
                        .desired_width(380.0),
                );
                ui.end_row();
            });

        section_divider(ui);
        section_heading(ui, "Behavior");
        ui.checkbox(
            &mut self.settings_draft.create_category_folders,
            "Sort downloads into category subfolders",
        );
        ui.checkbox(
            &mut self.settings_draft.preserve_server_mtime,
            "Keep original file date from server",
        );
        ui.checkbox(
            &mut self.settings_draft.force_default_ua,
            "Always use default User-Agent",
        );
        ui.checkbox(
            &mut self.settings_draft.autostart,
            "Start at Windows sign-in",
        );
        ui.checkbox(
            &mut self.settings_draft.close_to_tray,
            "Keep running in background when closed",
        );
        ui.checkbox(
            &mut self.settings_draft.show_progress_window,
            "Show compact progress window when download starts",
        );
        ui.checkbox(
            &mut self.settings_draft.show_completion_dialog,
            "Show completion dialog when finished",
        );

        section_divider(ui);
        section_heading(ui, "Browser Extension");
        ui.horizontal(|ui| {
            if ui
                .add(secondary_button("Copy Extension Token"))
                .on_hover_text("Copy connection token to paste into browser extension Settings")
                .clicked()
            {
                *copy_token = true;
            }
            if let Some(feedback) = &self.token_copy_feedback {
                ui.label(egui::RichText::new(feedback).color(palette.text_muted.to_color32()));
            }
        });
    }

    fn render_settings_proxy_tab(&mut self, ui: &mut egui::Ui) {
        let proxy_enabled = self.settings_draft.proxy_mode != ProxyMode::None;
        let auth_enabled = proxy_enabled && self.settings_draft.proxy_use_auth;

        section_heading(ui, "Proxy Server");
        egui::Grid::new("settings_proxy_grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label("Proxy type:");
                let mode_label = match self.settings_draft.proxy_mode {
                    ProxyMode::None => "None",
                    ProxyMode::Http => "HTTP",
                    ProxyMode::Socks5 => "SOCKS5",
                };
                egui::ComboBox::from_id_salt("proxy_mode_combo")
                    .selected_text(mode_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.settings_draft.proxy_mode,
                            ProxyMode::None,
                            "None",
                        );
                        ui.selectable_value(
                            &mut self.settings_draft.proxy_mode,
                            ProxyMode::Http,
                            "HTTP",
                        );
                        ui.selectable_value(
                            &mut self.settings_draft.proxy_mode,
                            ProxyMode::Socks5,
                            "SOCKS5",
                        );
                    });
                ui.end_row();

                ui.label("Host:");
                ui.add_enabled(
                    proxy_enabled,
                    egui::TextEdit::singleline(&mut self.settings_draft.proxy_host)
                        .desired_width(280.0)
                        .hint_text("127.0.0.1"),
                );
                ui.end_row();

                ui.label("Port:");
                ui.add_enabled(
                    proxy_enabled,
                    egui::DragValue::new(&mut self.settings_draft.proxy_port).range(0..=65535),
                );
                ui.end_row();
            });

        section_divider(ui);
        section_heading(ui, "Authentication");
        egui::Grid::new("settings_proxy_auth_grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label("");
                ui.add_enabled(
                    proxy_enabled,
                    egui::Checkbox::new(
                        &mut self.settings_draft.proxy_use_auth,
                        "Proxy requires authentication",
                    ),
                );
                ui.end_row();

                ui.label("Username:");
                ui.add_enabled(
                    auth_enabled,
                    egui::TextEdit::singleline(&mut self.settings_draft.proxy_username)
                        .desired_width(280.0),
                );
                ui.end_row();

                ui.label("Password:");
                ui.add_enabled(
                    auth_enabled,
                    egui::TextEdit::singleline(&mut self.settings_draft.proxy_password)
                        .password(true)
                        .desired_width(280.0),
                );
                ui.end_row();
            });
    }

    fn render_settings_passwords_tab(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        section_heading(ui, "Saved Site Logins");
        ui.label(
            egui::RichText::new("Matched automatically by domain during downloads.")
                .color(palette.text_muted.to_color32()),
        );
        ui.add_space(6.0);

        let mut remove_domain: Option<String> = None;
        if self.settings_draft.passwords.entries.is_empty() {
            ui.label(
                egui::RichText::new("No saved domain credentials.")
                    .color(palette.text_muted.to_color32()),
            );
        } else {
            for (idx, entry) in self.settings_draft.passwords.entries.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.push_id(&entry.domain, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(&entry.domain).strong());
                        ui.label(
                            egui::RichText::new(&entry.username)
                                .color(palette.text_muted.to_color32()),
                        );
                        ui.label(
                            egui::RichText::new("******")
                                .monospace()
                                .color(palette.text_muted.to_color32()),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(toolbar_button("Remove", false, palette)).clicked() {
                                remove_domain = Some(entry.domain.clone());
                            }
                        });
                    });
                });
            }
        }

        if let Some(domain) = remove_domain {
            self.settings_draft.remove_credential(&domain);
        }

        section_divider(ui);
        section_heading(ui, "Add Credential");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.settings_draft.new_cred_domain)
                    .desired_width(220.0)
                    .hint_text("Domain (e.g. files.example.com)"),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.settings_draft.new_cred_username)
                    .desired_width(140.0)
                    .hint_text("Username"),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.settings_draft.new_cred_password)
                    .password(true)
                    .desired_width(140.0)
                    .hint_text("Password"),
            );
            let can_add = !self.settings_draft.new_cred_domain.trim().is_empty();
            if ui
                .add_enabled(can_add, primary_button("Add", palette))
                .clicked()
            {
                self.settings_draft.add_credential();
            }
        });
    }

    fn render_settings_about_tab(
        &mut self,
        ui: &mut egui::Ui,
        palette: &ThemePalette,
        trigger_check_updates: &mut bool,
    ) {
        section_heading(ui, "LinDM");
        ui.label(
            egui::RichText::new("Open-source desktop download manager for Linux and Windows")
                .color(palette.text_muted.to_color32()),
        );
        ui.add_space(8.0);

        let daemon_ver = match &self.daemon_version {
            Some(v) => format!("v{v}"),
            None if self.connected => "Checking...".to_string(),
            None => "Unavailable".to_string(),
        };

        egui::Grid::new("about_info_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new("App version:").color(palette.text_muted.to_color32()),
                );
                ui.label(
                    egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION"))).monospace(),
                );
                ui.end_row();

                ui.label(
                    egui::RichText::new("Daemon version:").color(palette.text_muted.to_color32()),
                );
                ui.label(egui::RichText::new(daemon_ver).monospace());
                ui.end_row();

                ui.label(egui::RichText::new("Platform:").color(palette.text_muted.to_color32()));
                ui.label("Windows (egui)");
                ui.end_row();

                ui.label(egui::RichText::new("License:").color(palette.text_muted.to_color32()));
                ui.label("MIT License");
                ui.end_row();
            });

        section_divider(ui);
        section_heading(ui, "Updates");
        ui.checkbox(
            &mut self.settings_draft.check_updates_on_startup,
            "Check for updates on startup",
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let can_check = !self.update_checking && self.client.is_some();
            if ui
                .add_enabled(can_check, secondary_button("Check Now"))
                .clicked()
            {
                *trigger_check_updates = true;
            }
            if let Some(status) = &self.update_status_text {
                ui.add_space(6.0);
                ui.label(egui::RichText::new(status).color(palette.text_muted.to_color32()));
            }
        });

        section_divider(ui);
        section_heading(ui, "Links");
        for &(label, url) in ABOUT_LINKS {
            if ui.link(label).clicked() {
                open_http_url(url);
            }
        }
    }
}
