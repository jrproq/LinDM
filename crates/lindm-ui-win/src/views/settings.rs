use lindm_client::{
    SettingsTab, ABOUT_LINKS, RESET_DEFAULTS_DISABLED_TOOLTIP, RESET_DEFAULTS_TOOLTIP,
};
use lindm_core::config::{MAX_CONCURRENT_DOWNLOADS, MIN_CONCURRENT_DOWNLOADS};
use lindm_core::{ProxyMode, SpawnMode, MAX_CONNECTIONS, MIN_CONNECTIONS};

use crate::state::SettingsDraft;
use crate::theme::egui_theme::{
    add_about_link_row, add_primary_button_enabled, add_segmented_theme_control,
    add_settings_tab_button, add_toggle_switch, add_toolbar_button, hint_text, paint_focus_ring,
    pill_frame, pref_group_frame, secondary_button, workspace_header_frame,
};
use crate::theme::ThemePalette;

use super::{
    estimate_button_width, FolderPickTarget, SettingsViewActions, SettingsViewState,
    SETTINGS_MAX_WIDTH,
};

fn section_heading(ui: &mut egui::Ui, title: &str, palette: &ThemePalette) {
    ui.label(
        egui::RichText::new(title)
            .small()
            .strong()
            .color(palette.text_muted.to_color32()),
    );
    ui.add_space(6.0);
}

fn settings_group_section(
    ui: &mut egui::Ui,
    title: &str,
    first: bool,
    palette: &ThemePalette,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    if !first {
        ui.add_space(16.0);
    }
    section_heading(ui, title, palette);
    pref_group_frame(palette).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        add_contents(ui);
    });
}

fn pref_group_divider(ui: &mut egui::Ui, palette: &ThemePalette) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 1.0), egui::Sense::hover());
    ui.painter().line_segment(
        [
            egui::pos2(rect.left() + 14.0, rect.center().y),
            egui::pos2(rect.right() - 14.0, rect.center().y),
        ],
        egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
    );
}

fn pref_row(
    ui: &mut egui::Ui,
    title: &str,
    description: &str,
    palette: &ThemePalette,
    add_control: impl FnOnce(&mut egui::Ui),
) {
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(14, 11))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Sides::new().show(
                ui,
                |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(
                            egui::RichText::new(title)
                                .strong()
                                .color(palette.text.to_color32()),
                        );
                        if !description.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(description)
                                        .small()
                                        .color(palette.text_muted.to_color32()),
                                )
                                .wrap(),
                            );
                        }
                    });
                },
                |ui| {
                    ui.horizontal(|ui| {
                        add_control(ui);
                    });
                },
            );
        });
}

fn kv_pref_row(ui: &mut egui::Ui, key: &str, value: &str, mono: bool, palette: &ThemePalette) {
    egui::Frame::NONE
        .inner_margin(egui::Margin::symmetric(14, 11))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Sides::new().show(
                ui,
                |ui| {
                    ui.label(
                        egui::RichText::new(key)
                            .strong()
                            .color(palette.text.to_color32()),
                    );
                },
                |ui| {
                    let mut rt = egui::RichText::new(value).color(palette.text_muted.to_color32());
                    if mono {
                        rt = rt.monospace();
                    }
                    ui.label(rt);
                },
            );
        });
}

fn about_tux_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let key = egui::Id::new("lindm_about_tux_texture");
    if let Some(existing) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(key)) {
        return existing;
    }
    let rgba = crate::icon::generate_rgba_icon();
    let size = crate::icon::ICON_SIZE as usize;
    let img = egui::ColorImage::from_rgba_unmultiplied([size, size], &rgba);
    let tex = ctx.load_texture("lindm_about_tux", img, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(key, tex.clone()));
    tex
}

pub fn render_settings_panel(
    ctx: &egui::Context,
    state: &mut SettingsViewState<'_>,
) -> SettingsViewActions {
    let mut actions = SettingsViewActions::default();
    let palette = state.palette;

    egui::TopBottomPanel::top("settings_header")
        .frame(workspace_header_frame(&palette))
        .show_separator_line(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    egui::RichText::new("Settings")
                        .heading()
                        .strong()
                        .color(palette.text.to_color32()),
                );
                if state.loading {
                    ui.label(
                        egui::RichText::new("Refreshing...").color(palette.text_muted.to_color32()),
                    );
                }
            });
        });

    // Conditional footer: appears ONLY when unsaved changes or a validation/save error exist.
    if *state.dirty || state.error.is_some() {
        egui::TopBottomPanel::bottom("settings_footer")
            .frame(
                egui::Frame::NONE
                    .fill(palette.surface.to_color32())
                    .inner_margin(egui::Margin::symmetric(18, 10)),
            )
            .show_separator_line(true)
            .show(ctx, |ui| {
                let avail_w = ui.available_width();
                let content_w = avail_w.min(SETTINGS_MAX_WIDTH);
                let side_pad = ((avail_w - content_w) * 0.5).max(0.0);
                let can_save = *state.dirty && !state.saving;
                let disabled_hint = if state.saving {
                    "Saving settings..."
                } else {
                    "No unsaved changes"
                };
                let spacing = ui.spacing().item_spacing.x;
                let buttons_w = estimate_button_width(ui, "Cancel")
                    + estimate_button_width(ui, "Save")
                    + spacing;
                ui.horizontal(|ui| {
                    if side_pad > 0.0 {
                        ui.add_space(side_pad);
                    }
                    ui.allocate_ui_with_layout(
                        egui::vec2(content_w, 28.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            let msg_w = (content_w - buttons_w - spacing).max(0.0);
                            ui.allocate_ui_with_layout(
                                egui::vec2(msg_w, 28.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    if let Some(err) = state.error {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(err)
                                                    .color(palette.error.to_color32()),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(err);
                                    } else if *state.dirty {
                                        let note = state.status_note.unwrap_or("Unsaved changes");
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(note)
                                                    .color(palette.text_muted.to_color32()),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(note);
                                    }
                                },
                            );
                            if ui.add(secondary_button("Cancel")).clicked() {
                                actions.cancel = true;
                            }
                            if add_primary_button_enabled(ui, can_save, "Save", &palette)
                                .on_disabled_hover_text(disabled_hint)
                                .clicked()
                            {
                                actions.save = true;
                            }
                        },
                    );
                });
            });
    }

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(palette.canvas.to_color32())
                .inner_margin(egui::Margin::symmetric(18, 12)),
        )
        .show(ctx, |ui| {
            let avail_w = ui.available_width();
            let content_w = avail_w.min(SETTINGS_MAX_WIDTH);
            let side_pad = ((avail_w - content_w) * 0.5).max(0.0);

            ui.horizontal(|ui| {
                if side_pad > 0.0 {
                    ui.add_space(side_pad);
                }
                ui.vertical(|ui| {
                    ui.set_width(content_w);
                    ui.set_max_width(content_w);

                    let at_defaults = state.draft.is_preferences_default(state.theme_pref);
                    let can_reset = !at_defaults && !state.saving;
                    let reset_btn_ui = |ui: &mut egui::Ui, actions: &mut SettingsViewActions| {
                        let resp = ui
                            .add_enabled(can_reset, secondary_button("Reset to Defaults"))
                            .on_hover_text(RESET_DEFAULTS_TOOLTIP)
                            .on_disabled_hover_text(RESET_DEFAULTS_DISABLED_TOOLTIP);
                        paint_focus_ring(ui, &resp, egui::CornerRadius::same(6));
                        if resp.clicked() {
                            actions.reset_defaults = true;
                        }
                    };
                    let tabs_ui = |ui: &mut egui::Ui, tab_slot: &mut SettingsTab| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            for (tab, label) in [
                                (SettingsTab::General, "General"),
                                (SettingsTab::Proxy, "Proxy / Socks"),
                                (SettingsTab::Passwords, "Passwords"),
                                (SettingsTab::About, "About"),
                            ] {
                                if add_settings_tab_button(ui, label, *tab_slot == tab, &palette)
                                    .clicked()
                                {
                                    *tab_slot = tab;
                                }
                            }
                        });
                    };

                    if content_w >= 520.0 {
                        egui::Sides::new().show(
                            ui,
                            |ui| tabs_ui(ui, state.tab),
                            |ui| reset_btn_ui(ui, &mut actions),
                        );
                    } else {
                        tabs_ui(ui, state.tab);
                        ui.add_space(6.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            reset_btn_ui(ui, &mut actions);
                        });
                    }
                    ui.add_space(10.0);
                });
            });

            let prev_draft = state.draft.clone();
            egui::ScrollArea::vertical()
                .id_salt("settings_body_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if side_pad > 0.0 {
                            ui.add_space(side_pad);
                        }
                        ui.vertical(|ui| {
                            ui.set_width(content_w);
                            ui.set_max_width(content_w);
                            match *state.tab {
                                SettingsTab::General => {
                                    render_settings_general_tab(ui, state, &mut actions, content_w);
                                }
                                SettingsTab::Proxy => {
                                    render_settings_proxy_tab(ui, state.draft, &palette);
                                }
                                SettingsTab::Passwords => {
                                    render_settings_passwords_tab(ui, state.draft, &palette);
                                }
                                SettingsTab::About => {
                                    render_settings_about_tab(ui, state, &mut actions);
                                }
                            }
                            ui.add_space(56.0);
                        });
                    });
                });
            if state.draft.has_saveable_change_since(&prev_draft) {
                *state.dirty = true;
            }
        });

    actions
}

fn render_settings_general_tab(
    ui: &mut egui::Ui,
    state: &mut SettingsViewState<'_>,
    actions: &mut SettingsViewActions,
    content_w: f32,
) {
    let palette = state.palette;
    let folder_input_w = (content_w * 0.38).clamp(150.0, 260.0);
    let ua_input_w = (content_w * 0.42).clamp(160.0, 280.0);

    // 1. Appearance
    settings_group_section(ui, "Appearance", true, &palette, |ui| {
        pref_row(
            ui,
            "Theme",
            "Follow your desktop theme or pick a fixed appearance",
            &palette,
            |ui| {
                if let Some(next) = add_segmented_theme_control(ui, state.theme_pref, &palette) {
                    actions.next_theme = Some(next);
                }
            },
        );
    });

    // 2. Folders
    settings_group_section(ui, "Folders", false, &palette, |ui| {
        pref_row(
            ui,
            "Download folder",
            "Where completed downloads are saved",
            &palette,
            |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.draft.download_dir)
                        .desired_width(folder_input_w),
                );
                if ui
                    .add_enabled(!state.picking_folder, secondary_button("Browse..."))
                    .on_hover_text("Browse for Download folder")
                    .clicked()
                {
                    actions.pick_target = Some(FolderPickTarget::DownloadDir);
                }
            },
        );
        pref_group_divider(ui, &palette);
        pref_row(
            ui,
            "Temporary folder",
            "Where in-progress partial files are stored",
            &palette,
            |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.draft.temp_dir)
                        .desired_width(folder_input_w),
                );
                if ui
                    .add_enabled(!state.picking_folder, secondary_button("Browse..."))
                    .on_hover_text("Browse for Temporary folder")
                    .clicked()
                {
                    actions.pick_target = Some(FolderPickTarget::TempDir);
                }
            },
        );
        pref_group_divider(ui, &palette);
        pref_row(
            ui,
            "Sort into category folders",
            "Organize downloads into subfolders by file type",
            &palette,
            |ui| {
                add_toggle_switch(
                    ui,
                    &mut state.draft.create_category_folders,
                    "Sort downloads into category subfolders",
                    true,
                    &palette,
                );
            },
        );
    });

    // 3. Connections and Speed
    settings_group_section(ui, "Connections and Speed", false, &palette, |ui| {
        pref_row(
            ui,
            "Max connections",
            "Parallel HTTP range connections per download",
            &palette,
            |ui| {
                ui.add(
                    egui::DragValue::new(&mut state.draft.max_connections)
                        .range(MIN_CONNECTIONS..=MAX_CONNECTIONS),
                );
            },
        );
        pref_group_divider(ui, &palette);
        pref_row(
            ui,
            "Max concurrent downloads",
            "Maximum active transfers running at once",
            &palette,
            |ui| {
                ui.add(
                    egui::DragValue::new(&mut state.draft.max_concurrent_downloads)
                        .range(MIN_CONCURRENT_DOWNLOADS..=MAX_CONCURRENT_DOWNLOADS),
                );
            },
        );
        pref_group_divider(ui, &palette);
        pref_row(
            ui,
            "Start connections",
            "Open range workers immediately or stagger one by one",
            &palette,
            |ui| {
                let spawn_label = match state.draft.spawn_mode {
                    SpawnMode::AllAtOnce => "All at once",
                    SpawnMode::OneByOne => "One by one",
                };
                egui::ComboBox::from_id_salt("spawn_mode_combo")
                    .selected_text(spawn_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut state.draft.spawn_mode,
                            SpawnMode::AllAtOnce,
                            "All at once",
                        );
                        ui.selectable_value(
                            &mut state.draft.spawn_mode,
                            SpawnMode::OneByOne,
                            "One by one",
                        );
                    });
            },
        );
        pref_group_divider(ui, &palette);
        pref_row(
            ui,
            "Speed limit (KB/s)",
            "Global bandwidth cap across all active transfers (0 = unlimited)",
            &palette,
            |ui| {
                ui.add(
                    egui::DragValue::new(&mut state.draft.bandwidth_limit_kbps)
                        .range(0..=1_000_000),
                );
            },
        );
    });

    // 4. Download Behavior
    settings_group_section(ui, "Download Behavior", false, &palette, |ui| {
        pref_row(
            ui,
            "Default User-Agent",
            "HTTP User-Agent sent when a request does not specify one",
            &palette,
            |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.draft.default_ua)
                        .desired_width(ua_input_w),
                );
            },
        );
        pref_group_divider(ui, &palette);
        pref_row(
            ui,
            "Always use default User-Agent",
            "Override browser-supplied User-Agent headers",
            &palette,
            |ui| {
                add_toggle_switch(
                    ui,
                    &mut state.draft.force_default_ua,
                    "Always use default User-Agent",
                    true,
                    &palette,
                );
            },
        );
        pref_group_divider(ui, &palette);
        pref_row(
            ui,
            "Keep original file date from server",
            "Apply Last-Modified timestamps returned by the server",
            &palette,
            |ui| {
                add_toggle_switch(
                    ui,
                    &mut state.draft.preserve_server_mtime,
                    "Keep original file date from server",
                    true,
                    &palette,
                );
            },
        );
    });

    // 5. Notifications
    settings_group_section(ui, "Notifications", false, &palette, |ui| {
        pref_row(
            ui,
            "Compact progress window",
            "Show a compact progress window when a download starts",
            &palette,
            |ui| {
                add_toggle_switch(
                    ui,
                    &mut state.draft.show_progress_window,
                    "Show compact progress window when download starts",
                    true,
                    &palette,
                );
            },
        );
        pref_group_divider(ui, &palette);
        pref_row(
            ui,
            "Completion dialog",
            "Show a summary dialog when a download finishes",
            &palette,
            |ui| {
                add_toggle_switch(
                    ui,
                    &mut state.draft.show_completion_dialog,
                    "Show completion dialog when finished",
                    true,
                    &palette,
                );
            },
        );
    });

    // 6. Browser Integration
    settings_group_section(ui, "Browser Integration", false, &palette, |ui| {
        pref_row(
            ui,
            "Extension token",
            "Paste into the LinDM browser extension to authorize downloads",
            &palette,
            |ui| {
                if let Some(feedback) = state.token_copy_feedback {
                    ui.label(egui::RichText::new(feedback).color(palette.text_muted.to_color32()));
                }
                if ui
                    .add(secondary_button("Copy Extension Token"))
                    .on_hover_text("Copy connection token to paste into browser extension Settings")
                    .clicked()
                {
                    actions.copy_token = true;
                }
            },
        );
    });

    // 7. Startup and Updates
    settings_group_section(ui, "Startup and Updates", false, &palette, |ui| {
        pref_row(
            ui,
            "Start at Windows sign-in",
            "Launch LinDM automatically when you sign in",
            &palette,
            |ui| {
                add_toggle_switch(
                    ui,
                    &mut state.draft.autostart,
                    "Start at Windows sign-in",
                    true,
                    &palette,
                );
            },
        );
        pref_group_divider(ui, &palette);
        pref_row(
            ui,
            "Keep running in background when closed",
            "Minimize to the system tray instead of quitting",
            &palette,
            |ui| {
                add_toggle_switch(
                    ui,
                    &mut state.draft.close_to_tray,
                    "Keep running in background when closed",
                    true,
                    &palette,
                );
            },
        );
        pref_group_divider(ui, &palette);
        pref_row(
            ui,
            "Check for updates on startup",
            "Check GitHub releases when LinDM starts",
            &palette,
            |ui| {
                add_toggle_switch(
                    ui,
                    &mut state.draft.check_updates_on_startup,
                    "Check for updates on startup",
                    true,
                    &palette,
                );
            },
        );
    });
}

fn render_settings_proxy_tab(ui: &mut egui::Ui, draft: &mut SettingsDraft, palette: &ThemePalette) {
    let proxy_enabled = draft.proxy_mode != ProxyMode::None;
    let auth_enabled = proxy_enabled && draft.proxy_use_auth;

    settings_group_section(ui, "Proxy Server", true, palette, |ui| {
        pref_row(
            ui,
            "Proxy type",
            "Route downloads through a proxy server",
            palette,
            |ui| {
                let mode_label = match draft.proxy_mode {
                    ProxyMode::None => "None",
                    ProxyMode::Http => "HTTP",
                    ProxyMode::Socks5 => "SOCKS5",
                };
                egui::ComboBox::from_id_salt("proxy_mode_combo")
                    .selected_text(mode_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut draft.proxy_mode, ProxyMode::None, "None");
                        ui.selectable_value(&mut draft.proxy_mode, ProxyMode::Http, "HTTP");
                        ui.selectable_value(&mut draft.proxy_mode, ProxyMode::Socks5, "SOCKS5");
                    });
            },
        );
        pref_group_divider(ui, palette);
        pref_row(ui, "Host", "Proxy hostname or IP address", palette, |ui| {
            ui.add_enabled(
                proxy_enabled,
                egui::TextEdit::singleline(&mut draft.proxy_host)
                    .desired_width(220.0)
                    .hint_text(hint_text("127.0.0.1", palette)),
            );
        });
        pref_group_divider(ui, palette);
        pref_row(ui, "Port", "Proxy TCP port (1 to 65535)", palette, |ui| {
            ui.add_enabled(
                proxy_enabled,
                egui::DragValue::new(&mut draft.proxy_port).range(0..=65535),
            );
        });
    });

    settings_group_section(ui, "Authentication", false, palette, |ui| {
        pref_row(
            ui,
            "Require authentication",
            "Send proxy credentials when connecting",
            palette,
            |ui| {
                add_toggle_switch(
                    ui,
                    &mut draft.proxy_use_auth,
                    "Proxy requires authentication",
                    proxy_enabled,
                    palette,
                );
            },
        );
        pref_group_divider(ui, palette);
        pref_row(ui, "Username", "Proxy account username", palette, |ui| {
            ui.add_enabled(
                auth_enabled,
                egui::TextEdit::singleline(&mut draft.proxy_username).desired_width(220.0),
            );
        });
        pref_group_divider(ui, palette);
        pref_row(ui, "Password", "Proxy account password", palette, |ui| {
            ui.add_enabled(
                auth_enabled,
                egui::TextEdit::singleline(&mut draft.proxy_password)
                    .password(true)
                    .desired_width(220.0),
            );
        });
    });
}

fn render_settings_passwords_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    palette: &ThemePalette,
) {
    let mut remove_domain: Option<String> = None;
    settings_group_section(ui, "Saved Site Logins", true, palette, |ui| {
        if draft.passwords.entries.is_empty() {
            egui::Frame::NONE
                .inner_margin(egui::Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new("No saved domain credentials.")
                            .color(palette.text_muted.to_color32()),
                    );
                });
        } else {
            for (idx, entry) in draft.passwords.entries.iter().enumerate() {
                if idx > 0 {
                    pref_group_divider(ui, palette);
                }
                ui.push_id(&entry.domain, |ui| {
                    egui::Frame::NONE
                        .inner_margin(egui::Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(&entry.domain)
                                        .strong()
                                        .color(palette.text.to_color32()),
                                );
                                ui.label(
                                    egui::RichText::new(&entry.username)
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.label(
                                    egui::RichText::new("******")
                                        .monospace()
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if add_toolbar_button(ui, "Remove", false, palette)
                                            .clicked()
                                        {
                                            remove_domain = Some(entry.domain.clone());
                                        }
                                    },
                                );
                            });
                        });
                });
            }
        }
    });

    if let Some(domain) = remove_domain {
        draft.remove_credential(&domain);
    }

    settings_group_section(ui, "Add Credential", false, palette, |ui| {
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.new_cred_domain)
                            .desired_width(210.0)
                            .hint_text(hint_text("Domain (e.g. files.example.com)", palette)),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.new_cred_username)
                            .desired_width(135.0)
                            .hint_text(hint_text("Username", palette)),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.new_cred_password)
                            .password(true)
                            .desired_width(135.0)
                            .hint_text(hint_text("Password", palette)),
                    );
                    let can_add = !draft.new_cred_domain.trim().is_empty();
                    if ui
                        .add_enabled(can_add, secondary_button("Add"))
                        .on_disabled_hover_text("Enter a domain to add credentials")
                        .clicked()
                    {
                        draft.add_credential();
                    }
                });
            });
    });
}

fn render_settings_about_tab(
    ui: &mut egui::Ui,
    state: &mut SettingsViewState<'_>,
    actions: &mut SettingsViewActions,
) {
    let palette = state.palette;
    let daemon_ver = match state.daemon_version {
        Some(v) => format!("v{v}"),
        None if state.connected => "Checking...".to_string(),
        None => "Unavailable".to_string(),
    };

    // Centered identity header: existing canonical Tux icon + LinDM wordmark + description + version pill
    let tux = about_tux_texture(ui.ctx());
    ui.vertical_centered(|ui| {
        ui.add_space(6.0);
        ui.add(egui::Image::new((tux.id(), egui::vec2(56.0, 56.0))));
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new("LinDM")
                .size(20.0)
                .strong()
                .color(palette.text.to_color32()),
        );
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new("Open-source desktop download manager for Linux and Windows")
                .color(palette.text_muted.to_color32()),
        );
        ui.add_space(8.0);
        pill_frame(palette.surface.to_color32()).show(ui, |ui| {
            ui.label(
                egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                    .monospace()
                    .small()
                    .strong()
                    .color(palette.text.to_color32()),
            );
        });
        ui.add_space(12.0);
    });

    settings_group_section(ui, "Details", false, &palette, |ui| {
        kv_pref_row(
            ui,
            "App version",
            &format!("v{}", env!("CARGO_PKG_VERSION")),
            true,
            &palette,
        );
        pref_group_divider(ui, &palette);
        kv_pref_row(ui, "Daemon version", &daemon_ver, true, &palette);
        pref_group_divider(ui, &palette);
        kv_pref_row(ui, "Platform", "Windows (egui)", false, &palette);
        pref_group_divider(ui, &palette);
        kv_pref_row(ui, "License", "MIT License", false, &palette);
    });

    settings_group_section(ui, "Updates", false, &palette, |ui| {
        pref_row(
            ui,
            "Software updates",
            "Check GitHub for the latest LinDM release",
            &palette,
            |ui| {
                if let Some(status) = state.update_status_text {
                    ui.label(egui::RichText::new(status).color(palette.text_muted.to_color32()));
                }
                let can_check = !state.update_checking && state.can_check_updates;
                if ui
                    .add_enabled(can_check, secondary_button("Check Now"))
                    .on_disabled_hover_text(if state.update_checking {
                        "Update check in progress"
                    } else {
                        "Connect to LinDM to check for updates"
                    })
                    .clicked()
                {
                    actions.check_updates = true;
                }
            },
        );
    });

    settings_group_section(ui, "Project", false, &palette, |ui| {
        for (idx, &(label, url)) in ABOUT_LINKS.iter().enumerate() {
            if idx > 0 {
                pref_group_divider(ui, &palette);
            }
            if add_about_link_row(ui, label, url, &palette).clicked() {
                actions.open_link = Some(url);
            }
        }
    });
}
