use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use lindm_client::{
    completion_dialog_subtitle, count_label, format_bandwidth, format_eta_verbose, format_last_try,
    format_pairing_banner_label, format_progress_downloaded, format_progress_file_size,
    format_progress_status, format_properties_file_size, format_properties_status,
    format_remaining_time, format_speed, format_speed_precise, format_table_size,
    format_table_status, format_timestamp_local, is_pausable_status, last_try_timestamp,
    middle_truncate, segment_bar_slices, DownloadItem, DownloadTableModel, DownloadView,
    PairingRequest, RemoveMode, SelectionSummary, SettingsTab, SortColumn, SortDirection,
    ABOUT_LINKS, METRIC_COLUMN_COUNT, TABLE_COLUMN_COUNT,
};
use lindm_core::config::{MAX_CONCURRENT_DOWNLOADS, MIN_CONCURRENT_DOWNLOADS};
use lindm_core::{
    validate_download_url, PersistedStatus, ProxyMode, SpawnMode, MAX_CONNECTIONS, MIN_CONNECTIONS,
};

use crate::state::{
    AddUrlModalState, ColumnSpan, ConnectionState, PropertiesDraft, SelectionState, SettingsDraft,
    TableViewState, PROGRESS_BODY_MARGIN, PROGRESS_FOOTER_PAD_Y, PROGRESS_GRID_SPACING_Y,
    PROGRESS_MAIN_BAR_H, PROGRESS_SECTION_GAP_MAIN, PROGRESS_SECTION_GAP_SEGMENTS,
    PROGRESS_SEGMENTS_BAR_H, TABLE_AUTO_FIT_PAD_X, TABLE_CELL_PAD_X, TABLE_DIVIDER_HIT_W,
    TABLE_HEADER_HEIGHT, TABLE_ROW_HEIGHT,
};
use crate::theme::egui_theme::{
    add_destructive_button, add_primary_button, add_primary_button_enabled,
    add_settings_tab_button, add_toolbar_button, add_toolbar_button_enabled, banner_frame,
    chrome_frame, hint_text, modal_width, pill_frame, secondary_button, section_card_frame,
    status_bar_frame, styled_link, tool_group_frame,
};
use crate::theme::{ThemePalette, ThemePreference};

pub const SETTINGS_MAX_WIDTH: f32 = 720.0;
pub const SEARCH_BAR_MAX_WIDTH: f32 = 420.0;

#[derive(Debug, Default)]
pub struct TopBarActions {
    pub open_add: bool,
    pub toggle_settings: bool,
    pub toggle_search: bool,
    pub pause_clicked: bool,
    pub resume_clicked: bool,
    pub delete_clicked: bool,
}

pub struct TopBarState {
    pub show_settings: bool,
    pub search_open: bool,
    pub summary: SelectionSummary,
    pub palette: ThemePalette,
}

#[derive(Debug, Default)]
pub struct SearchBarActions {
    pub clear_clicked: bool,
    pub close_clicked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddUrlModalAction {
    None,
    Submit,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionAction {
    None,
    Close,
    OpenFile,
    OpenFolder,
}

#[derive(Debug, Default)]
pub struct ProgressActions {
    pub close: bool,
    pub pause: bool,
    pub resume: bool,
    pub cancel: bool,
    pub copied_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderPickTarget {
    DownloadDir,
    TempDir,
}

#[derive(Debug, Default)]
pub struct SettingsViewActions {
    pub save: bool,
    pub cancel: bool,
    pub check_updates: bool,
    pub pick_target: Option<FolderPickTarget>,
    pub copy_token: bool,
    pub next_theme: Option<ThemePreference>,
    pub open_link: Option<&'static str>,
}

pub struct SettingsViewState<'a> {
    pub tab: &'a mut SettingsTab,
    pub draft: &'a mut SettingsDraft,
    pub dirty: &'a mut bool,
    pub theme_pref: ThemePreference,
    pub palette: ThemePalette,
    pub loading: bool,
    pub saving: bool,
    pub picking_folder: bool,
    pub error: Option<&'a str>,
    pub token_copy_feedback: Option<&'a str>,
    pub daemon_version: Option<&'a str>,
    pub connected: bool,
    pub update_checking: bool,
    pub can_check_updates: bool,
    pub update_status_text: Option<&'a str>,
}

#[derive(Debug, Default)]
pub struct PropertiesModalActions {
    pub close: bool,
    pub save: bool,
    pub copy_url: Option<String>,
    pub open_folder: Option<PathBuf>,
    pub open_file: Option<PathBuf>,
    pub open_page: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RemoveModalState {
    pub ids: Vec<String>,
    pub first_filename: String,
    pub completed_snapshot: HashSet<String>,
    pub mode: RemoveMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateBannerAction {
    None,
    OpenRelease,
    Dismiss,
}

#[derive(Debug, Default)]
pub struct DownloadsTableActions {
    pub click_event: Option<(String, bool, bool)>,
    pub activate_id: Option<String>,
    pub toggle_pause_id: Option<String>,
    pub sort_clicked: Option<SortColumn>,
    pub layout_changed: bool,
    pub context_pause: Option<Vec<String>>,
    pub context_resume: Option<Vec<String>>,
    pub context_delete: Option<(Vec<String>, RemoveMode)>,
    pub context_redownload: Option<String>,
    pub context_properties: Option<String>,
    pub open_file: Option<PathBuf>,
    pub open_folder: Option<PathBuf>,
    pub open_add_clicked: bool,
    pub reset_search_clicked: bool,
    pub copied_url: Option<String>,
}

fn estimate_button_width(ui: &egui::Ui, label: &str) -> f32 {
    let font_id = egui::TextStyle::Button.resolve(ui.style());
    let text_w = ui.fonts(|f| {
        f.layout_no_wrap(label.to_string(), font_id, egui::Color32::WHITE)
            .size()
            .x
    });
    (text_w + ui.spacing().button_padding.x * 2.0).max(ui.spacing().interact_size.x)
}

fn right_aligned_buttons(
    ui: &mut egui::Ui,
    labels: &[&str],
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let spacing = ui.spacing().item_spacing.x;
    let total_w: f32 = labels
        .iter()
        .map(|label| estimate_button_width(ui, label))
        .sum::<f32>()
        + spacing * labels.len().saturating_sub(1) as f32;
    ui.horizontal(|ui| {
        let spacer = (ui.available_width() - total_w).max(0.0);
        if spacer > 0.0 {
            ui.add_space(spacer);
        }
        add_contents(ui);
    });
}

pub fn render_top_bar(ctx: &egui::Context, state: &TopBarState) -> TopBarActions {
    let mut actions = TopBarActions::default();
    let palette = &state.palette;

    egui::TopBottomPanel::top("toolbar")
        .frame(chrome_frame(palette))
        .show_separator_line(true)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if add_primary_button(ui, "+ Add URL", palette)
                    .on_hover_text("Add download URL (Ctrl+N)")
                    .clicked()
                {
                    actions.open_add = true;
                }

                if !state.show_settings && state.summary.total > 0 {
                    ui.add_space(10.0);
                    tool_group_frame(palette).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;

                            let pause_lbl =
                                count_label("Pause", state.summary.pausable, state.summary.total);
                            if add_toolbar_button_enabled(
                                ui,
                                state.summary.pausable > 0,
                                &pause_lbl,
                                false,
                                palette,
                            )
                            .on_hover_text("Pause selected downloads (Space)")
                            .on_disabled_hover_text("No selected downloads can be paused")
                            .clicked()
                            {
                                actions.pause_clicked = true;
                            }

                            let resume_lbl =
                                count_label("Resume", state.summary.resumable, state.summary.total);
                            if add_toolbar_button_enabled(
                                ui,
                                state.summary.resumable > 0,
                                &resume_lbl,
                                false,
                                palette,
                            )
                            .on_hover_text("Resume selected downloads (Space)")
                            .on_disabled_hover_text("No selected downloads can be resumed")
                            .clicked()
                            {
                                actions.resume_clicked = true;
                            }

                            let delete_lbl =
                                count_label("Delete", state.summary.total, state.summary.total);
                            if add_toolbar_button(ui, &delete_lbl, false, palette)
                                .on_hover_text("Remove selected downloads (Delete / Shift+Delete)")
                                .clicked()
                            {
                                actions.delete_clicked = true;
                            }
                        });
                    });
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    tool_group_frame(palette).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if state.show_settings {
                                if add_toolbar_button(ui, "Back to Downloads", false, palette)
                                    .on_hover_text("Return to Downloads (Ctrl+, or Esc)")
                                    .clicked()
                                {
                                    actions.toggle_settings = true;
                                }
                            } else {
                                if add_toolbar_button(ui, "Settings", false, palette)
                                    .on_hover_text("Open Settings (Ctrl+,)")
                                    .clicked()
                                {
                                    actions.toggle_settings = true;
                                }

                                if add_toolbar_button(ui, "Search", state.search_open, palette)
                                    .on_hover_text("Filter downloads (Ctrl+F)")
                                    .clicked()
                                {
                                    actions.toggle_search = true;
                                }
                            }
                        });
                    });
                });
            });
        });

    actions
}

pub fn render_search_bar(
    ctx: &egui::Context,
    search_query: &mut String,
    focus_search: &mut bool,
    matched_count: usize,
    total_count: usize,
    palette: &ThemePalette,
) -> SearchBarActions {
    let mut actions = SearchBarActions::default();

    egui::TopBottomPanel::top("search_bar")
        .frame(chrome_frame(palette))
        .show_separator_line(true)
        .show(ctx, |ui| {
            let bar_w = ui.available_width().min(SEARCH_BAR_MAX_WIDTH);
            let has_query = !search_query.trim().is_empty();
            let match_label = has_query.then(|| format!("{matched_count} of {total_count}"));

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(egui::RichText::new("Search:").color(palette.text_muted.to_color32()));
                let count_w = match_label.as_ref().map_or(0.0, |text| {
                    let font = egui::TextStyle::Small.resolve(ui.style());
                    ui.fonts(|f| {
                        f.layout_no_wrap(text.clone(), font, egui::Color32::WHITE)
                            .size()
                            .x
                    }) + 22.0
                });
                let clear_w = if search_query.is_empty() {
                    0.0
                } else {
                    estimate_button_width(ui, "Clear") + 6.0
                };
                let close_w = estimate_button_width(ui, "Close") + 6.0;
                let input_w = (bar_w - 58.0 - count_w - clear_w - close_w).clamp(140.0, 260.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(search_query)
                        .desired_width(input_w)
                        .hint_text(hint_text("Filter by name or URL (Esc)", palette)),
                );
                if *focus_search {
                    resp.request_focus();
                    *focus_search = false;
                }
                if let Some(count_text) = match_label {
                    pill_frame(palette.surface_hover.to_color32()).show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(count_text)
                                .monospace()
                                .small()
                                .color(palette.text_muted.to_color32()),
                        );
                    });
                }
                if !search_query.is_empty()
                    && add_toolbar_button(ui, "Clear", false, palette).clicked()
                {
                    actions.clear_clicked = true;
                }
                if add_toolbar_button(ui, "Close", false, palette).clicked() {
                    actions.close_clicked = true;
                }
            });
        });

    actions
}

pub fn render_add_url_modal(
    ctx: &egui::Context,
    modal: &mut AddUrlModalState,
    palette: &ThemePalette,
) -> AddUrlModalAction {
    let mut submit = false;
    let mut cancel = false;
    let w = modal_width(ctx, 500.0);
    let input_w = (w - 104.0).max(200.0);

    let resp = egui::Modal::new(egui::Id::new("add_url_modal")).show(ctx, |ui| {
        ui.set_width(w);
        ui.set_max_width(w);
        ui.label(egui::RichText::new("Add Download URL").heading().strong());
        ui.add_space(8.0);

        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
        egui::Grid::new("add_url_grid")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("URL:");
                let url_resp = ui.add(
                    egui::TextEdit::singleline(&mut modal.url)
                        .desired_width(input_w)
                        .hint_text(hint_text("https://example.com/file.iso", palette)),
                );
                if modal.focus_url {
                    url_resp.request_focus();
                    modal.focus_url = false;
                }
                if url_resp.lost_focus() && enter_pressed {
                    submit = true;
                }
                ui.end_row();

                ui.label("Save as:");
                let fn_resp = ui.add(
                    egui::TextEdit::singleline(&mut modal.filename)
                        .desired_width(input_w)
                        .hint_text(hint_text("Optional filename override", palette)),
                );
                if fn_resp.lost_focus() && enter_pressed {
                    submit = true;
                }
                ui.end_row();

                ui.label("Referer:");
                let ref_resp = ui.add(
                    egui::TextEdit::singleline(&mut modal.referer)
                        .desired_width(input_w)
                        .hint_text(hint_text("Optional HTTP Referer", palette)),
                );
                if ref_resp.lost_focus() && enter_pressed {
                    submit = true;
                }
                ui.end_row();

                ui.label("Checksum:");
                let csum_resp = ui.add(
                    egui::TextEdit::singleline(&mut modal.checksum)
                        .desired_width(input_w)
                        .hint_text(hint_text("Optional sha256:... or sha512:...", palette)),
                );
                if csum_resp.lost_focus() && enter_pressed {
                    submit = true;
                }
                ui.end_row();
            });

        if let Some(err) = &modal.error {
            ui.add_space(6.0);
            ui.colored_label(palette.error.to_color32(), err);
        }

        ui.add_space(12.0);
        ui.separator();
        ui.add_space(8.0);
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
                .fill(palette.surface.to_color32())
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

pub fn render_progress_contents(
    vp_ctx: &egui::Context,
    view: &DownloadView,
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
            let toggle_label = if is_active { "Pause" } else { "Resume" };
            if confirming_cancel {
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new("Cancel download and delete partial data?")
                            .color(palette.error.to_color32()),
                    );
                    ui.add_space(6.0);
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
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Cancelling download...")
                            .color(palette.text_muted.to_color32()),
                    );
                    right_aligned_buttons(ui, &["Cancel Download", "Close", toggle_label], |ui| {
                        let _ = ui.add_enabled(false, secondary_button("Cancel Download"));
                        let _ = ui.add_enabled(false, secondary_button("Close"));
                        let _ = ui.add_enabled(false, secondary_button(toggle_label));
                    });
                });
            } else {
                right_aligned_buttons(ui, &["Cancel Download", "Close", toggle_label], |ui| {
                    if ui
                        .add(secondary_button("Cancel Download"))
                        .on_hover_text("Abort download and remove partial data")
                        .clicked()
                    {
                        vp_ctx.data_mut(|d| d.insert_temp(confirm_cancel_id, true));
                    }
                    if ui
                        .add(secondary_button("Close"))
                        .on_hover_text("Close this window without stopping the download")
                        .clicked()
                    {
                        actions.close = true;
                    }
                    if ui.add(secondary_button(toggle_label)).clicked() {
                        if is_active {
                            actions.pause = true;
                        } else {
                            actions.resume = true;
                        }
                    }
                });
            }
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(palette.surface.to_color32())
                .inner_margin(egui::Margin::same(PROGRESS_BODY_MARGIN)),
        )
        .show(vp_ctx, |ui| {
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
            let copy_label = if show_copied { "Copied" } else { "Copy" };
            let fallback_cell_w =
                (vp_ctx.screen_rect().width() - f32::from(PROGRESS_BODY_MARGIN) * 2.0 - 130.0)
                    .max(180.0);

            egui::ScrollArea::vertical()
                .id_salt(("progress_body_scroll", id))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    egui::Grid::new(("progress_kv_grid", id))
                        .num_columns(2)
                        .spacing([12.0, PROGRESS_GRID_SPACING_Y])
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new("Download URL:")
                                    .color(palette.text_muted.to_color32()),
                            );
                            ui.horizontal(|ui| {
                                let cell_w = if ui.available_width() > 140.0 {
                                    ui.available_width()
                                } else {
                                    fallback_cell_w
                                };
                                let url_w = (cell_w - 78.0).max(100.0);
                                ui.allocate_ui_with_layout(
                                    egui::vec2(url_w, 28.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.add(egui::Label::new(&view.item.url).truncate())
                                            .on_hover_text(&view.item.url);
                                    },
                                );
                                if ui.add(secondary_button(copy_label)).clicked() {
                                    actions.copied_url = Some(view.item.url.clone());
                                    vp_ctx.data_mut(|d| d.insert_temp(copy_state_id, now + 2.0));
                                    vp_ctx.request_repaint();
                                }
                            });
                            ui.end_row();

                            ui.label(
                                egui::RichText::new("Status:")
                                    .color(palette.text_muted.to_color32()),
                            );
                            ui.label(format_progress_status(view));
                            ui.end_row();

                            ui.label(
                                egui::RichText::new("File Size:")
                                    .color(palette.text_muted.to_color32()),
                            );
                            ui.label(
                                egui::RichText::new(format_progress_file_size(
                                    view.item.total_bytes,
                                ))
                                .monospace(),
                            );
                            ui.end_row();

                            ui.label(
                                egui::RichText::new("Downloaded:")
                                    .color(palette.text_muted.to_color32()),
                            );
                            ui.label(
                                egui::RichText::new(format_progress_downloaded(view)).monospace(),
                            );
                            ui.end_row();

                            ui.label(
                                egui::RichText::new("Speed:")
                                    .color(palette.text_muted.to_color32()),
                            );
                            ui.label(
                                egui::RichText::new(format_speed_precise(view.speed_bps))
                                    .monospace(),
                            );
                            ui.end_row();

                            ui.label(
                                egui::RichText::new("Remaining Time:")
                                    .color(palette.text_muted.to_color32()),
                            );
                            ui.label(
                                egui::RichText::new(format_eta_verbose(view.eta_seconds))
                                    .monospace(),
                            );
                            ui.end_row();

                            ui.label(
                                egui::RichText::new("Resumable:")
                                    .color(palette.text_muted.to_color32()),
                            );
                            ui.label(if view.item.resumable { "Yes" } else { "No" });
                            ui.end_row();
                        });

                    ui.add_space(PROGRESS_SECTION_GAP_MAIN);
                    let bar_w = ui.available_width();
                    let (bar_rect, _) = ui.allocate_exact_size(
                        egui::vec2(bar_w, PROGRESS_MAIN_BAR_H),
                        egui::Sense::hover(),
                    );
                    ui.painter().rect_filled(
                        bar_rect,
                        egui::CornerRadius::same(4),
                        palette.progress_track.to_color32(),
                    );
                    if let Some(frac) = view.progress_fraction() {
                        let fill_w = (bar_rect.width() * frac as f32).clamp(0.0, bar_rect.width());
                        if fill_w > 0.0 {
                            let fill_rect = egui::Rect::from_min_size(
                                bar_rect.min,
                                egui::vec2(fill_w, bar_rect.height()),
                            );
                            ui.painter().rect_filled(
                                fill_rect,
                                egui::CornerRadius::same(4),
                                palette.accent_link.to_color32(),
                            );
                        }
                    } else if is_pausable_status(view.item.status) || view.verifying {
                        let t = (vp_ctx.input(|i| i.time) * 0.6).fract() as f32;
                        let seg_w = bar_rect.width() * 0.25;
                        let x = bar_rect.left() + (bar_rect.width() - seg_w) * t;
                        let pulse_rect = egui::Rect::from_min_size(
                            egui::pos2(x, bar_rect.top()),
                            egui::vec2(seg_w, bar_rect.height()),
                        );
                        ui.painter().rect_filled(
                            pulse_rect,
                            egui::CornerRadius::same(4),
                            palette.accent_link.to_color32(),
                        );
                        vp_ctx.request_repaint_after(Duration::from_millis(33));
                    }

                    ui.add_space(PROGRESS_SECTION_GAP_SEGMENTS);
                    ui.label(
                        egui::RichText::new(format!("Segments: {}", view.item.segments.len()))
                            .small()
                            .monospace()
                            .color(palette.text_muted.to_color32()),
                    );
                    let (strip_rect, _) = ui.allocate_exact_size(
                        egui::vec2(bar_w, PROGRESS_SEGMENTS_BAR_H),
                        egui::Sense::hover(),
                    );
                    ui.painter().rect_filled(
                        strip_rect,
                        egui::CornerRadius::same(3),
                        palette.progress_track.to_color32(),
                    );
                    for (i, slice) in segment_bar_slices(&view.item.segments, view.item.total_bytes)
                        .into_iter()
                        .enumerate()
                    {
                        let x0 = strip_rect.left() + slice.start_frac as f32 * strip_rect.width();
                        let fill_w = slice.fill_frac as f32 * strip_rect.width();
                        let fill_color = if slice.completed {
                            palette.success.to_color32()
                        } else {
                            palette.accent_link.to_color32()
                        };
                        if fill_w > 0.0 {
                            ui.painter().rect_filled(
                                egui::Rect::from_min_size(
                                    egui::pos2(x0, strip_rect.top()),
                                    egui::vec2(fill_w, strip_rect.height()),
                                ),
                                egui::CornerRadius::same(0),
                                fill_color,
                            );
                        }
                        if i > 0 {
                            ui.painter().line_segment(
                                [
                                    egui::pos2(x0, strip_rect.top()),
                                    egui::pos2(x0, strip_rect.bottom()),
                                ],
                                egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
                            );
                        }
                    }
                    ui.painter().rect_stroke(
                        strip_rect,
                        egui::CornerRadius::same(3),
                        egui::Stroke::new(1.0_f32, palette.border.to_color32()),
                        egui::StrokeKind::Inside,
                    );
                });
        });

    actions
}

fn section_heading(ui: &mut egui::Ui, title: &str) {
    ui.label(egui::RichText::new(title).strong());
    ui.add_space(6.0);
}

fn section_card(
    ui: &mut egui::Ui,
    title: &str,
    palette: &ThemePalette,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    section_card_frame(palette).show(ui, |ui| {
        ui.set_width(ui.available_width());
        section_heading(ui, title);
        add_contents(ui);
    });
    ui.add_space(10.0);
}

pub fn render_settings_panel(
    ctx: &egui::Context,
    state: &mut SettingsViewState<'_>,
) -> SettingsViewActions {
    let mut actions = SettingsViewActions::default();
    let palette = state.palette;

    if *state.tab != SettingsTab::About || *state.dirty {
        egui::TopBottomPanel::bottom("settings_footer")
            .frame(
                egui::Frame::NONE
                    .fill(palette.chrome.to_color32())
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show_separator_line(true)
            .show(ctx, |ui| {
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
                    if let Some(err) = state.error {
                        let err_w = (ui.available_width() - buttons_w - spacing).max(0.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(err_w, 28.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(err).color(palette.error.to_color32()),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(err);
                            },
                        );
                    }
                    let spacer = (ui.available_width() - buttons_w).max(0.0);
                    if spacer > 0.0 {
                        ui.add_space(spacer);
                    }
                    if ui.add(secondary_button("Cancel")).clicked() {
                        actions.cancel = true;
                    }
                    if add_primary_button_enabled(ui, can_save, "Save", &palette)
                        .on_disabled_hover_text(disabled_hint)
                        .clicked()
                    {
                        actions.save = true;
                    }
                });
            });
    }

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(palette.table_header.to_color32())
                .inner_margin(egui::Margin::same(16)),
        )
        .show(ctx, |ui| {
            let content_w = ui.available_width().min(SETTINGS_MAX_WIDTH);
            ui.vertical(|ui| {
                ui.set_max_width(content_w);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Settings").heading().strong());
                    if state.loading {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("Refreshing...")
                                .color(palette.text_muted.to_color32()),
                        );
                    }
                });
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    for (tab, label) in [
                        (SettingsTab::General, "General"),
                        (SettingsTab::Proxy, "Proxy / Socks"),
                        (SettingsTab::Passwords, "Passwords"),
                        (SettingsTab::About, "About"),
                    ] {
                        if add_settings_tab_button(ui, label, *state.tab == tab, &palette).clicked()
                        {
                            *state.tab = tab;
                        }
                    }
                });
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(10.0);
            });

            let prev_draft = state.draft.clone();
            egui::ScrollArea::vertical()
                .id_salt("settings_body_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.vertical(|ui| {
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
    let folder_input_w = (content_w - 296.0).clamp(160.0, 360.0);
    let ua_input_w = (content_w - 260.0).clamp(160.0, 360.0);

    section_card(ui, "Appearance", &palette, |ui| {
        egui::Grid::new("settings_appearance_grid")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("Theme:");
                ui.horizontal(|ui| {
                    let mut selected = state.theme_pref;
                    for pref in [
                        ThemePreference::Light,
                        ThemePreference::Dark,
                        ThemePreference::System,
                    ] {
                        if ui.radio_value(&mut selected, pref, pref.label()).changed() {
                            actions.next_theme = Some(pref);
                        }
                    }
                });
                ui.end_row();
            });
    });

    section_card(ui, "Folders", &palette, |ui| {
        egui::Grid::new("settings_folders_grid")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("Download folder:");
                ui.horizontal(|ui| {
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
                });
                ui.end_row();

                ui.label("Temporary folder:");
                ui.horizontal(|ui| {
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
                });
                ui.end_row();
            });
    });

    section_card(ui, "Connections and Speed", &palette, |ui| {
        egui::Grid::new("settings_connections_grid")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("Max connections:");
                ui.add(
                    egui::DragValue::new(&mut state.draft.max_connections)
                        .range(MIN_CONNECTIONS..=MAX_CONNECTIONS),
                );
                ui.end_row();

                ui.label("Max concurrent downloads:");
                ui.add(
                    egui::DragValue::new(&mut state.draft.max_concurrent_downloads)
                        .range(MIN_CONCURRENT_DOWNLOADS..=MAX_CONCURRENT_DOWNLOADS),
                );
                ui.end_row();

                ui.label("Start connections:");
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
                ui.end_row();

                ui.label("Speed limit (KB/s, 0 = unlimited):");
                ui.add(
                    egui::DragValue::new(&mut state.draft.bandwidth_limit_kbps)
                        .range(0..=1_000_000),
                );
                ui.end_row();

                ui.label("Default User-Agent:");
                ui.add(
                    egui::TextEdit::singleline(&mut state.draft.default_ua)
                        .desired_width(ua_input_w),
                );
                ui.end_row();
            });
    });

    section_card(ui, "Behavior", &palette, |ui| {
        ui.checkbox(
            &mut state.draft.create_category_folders,
            "Sort downloads into category subfolders",
        );
        ui.checkbox(
            &mut state.draft.preserve_server_mtime,
            "Keep original file date from server",
        );
        ui.checkbox(
            &mut state.draft.force_default_ua,
            "Always use default User-Agent",
        );
        ui.checkbox(&mut state.draft.autostart, "Start at Windows sign-in");
        ui.checkbox(
            &mut state.draft.close_to_tray,
            "Keep running in background when closed",
        );
        ui.checkbox(
            &mut state.draft.show_progress_window,
            "Show compact progress window when download starts",
        );
        ui.checkbox(
            &mut state.draft.show_completion_dialog,
            "Show completion dialog when finished",
        );
        ui.checkbox(
            &mut state.draft.check_updates_on_startup,
            "Check for updates on startup",
        );
    });

    section_card(ui, "Browser Extension", &palette, |ui| {
        ui.horizontal(|ui| {
            if ui
                .add(secondary_button("Copy Extension Token"))
                .on_hover_text("Copy connection token to paste into browser extension Settings")
                .clicked()
            {
                actions.copy_token = true;
            }
            if let Some(feedback) = state.token_copy_feedback {
                ui.label(egui::RichText::new(feedback).color(palette.text_muted.to_color32()));
            }
        });
    });
}

fn render_settings_proxy_tab(ui: &mut egui::Ui, draft: &mut SettingsDraft, palette: &ThemePalette) {
    let proxy_enabled = draft.proxy_mode != ProxyMode::None;
    let auth_enabled = proxy_enabled && draft.proxy_use_auth;

    section_card(ui, "Proxy Server", palette, |ui| {
        egui::Grid::new("settings_proxy_grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label("Proxy type:");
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
                ui.end_row();

                ui.label("Host:");
                ui.add_enabled(
                    proxy_enabled,
                    egui::TextEdit::singleline(&mut draft.proxy_host)
                        .desired_width(260.0)
                        .hint_text(hint_text("127.0.0.1", palette)),
                );
                ui.end_row();

                ui.label("Port:");
                ui.add_enabled(
                    proxy_enabled,
                    egui::DragValue::new(&mut draft.proxy_port).range(0..=65535),
                );
                ui.end_row();
            });
    });

    section_card(ui, "Authentication", palette, |ui| {
        egui::Grid::new("settings_proxy_auth_grid")
            .num_columns(2)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                ui.label("");
                ui.add_enabled(
                    proxy_enabled,
                    egui::Checkbox::new(&mut draft.proxy_use_auth, "Proxy requires authentication"),
                );
                ui.end_row();

                ui.label("Username:");
                ui.add_enabled(
                    auth_enabled,
                    egui::TextEdit::singleline(&mut draft.proxy_username).desired_width(260.0),
                );
                ui.end_row();

                ui.label("Password:");
                ui.add_enabled(
                    auth_enabled,
                    egui::TextEdit::singleline(&mut draft.proxy_password)
                        .password(true)
                        .desired_width(260.0),
                );
                ui.end_row();
            });
    });
}

fn render_settings_passwords_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    palette: &ThemePalette,
) {
    let mut remove_domain: Option<String> = None;
    section_card(ui, "Saved Site Logins", palette, |ui| {
        ui.label(
            egui::RichText::new("Matched automatically by domain during downloads.")
                .color(palette.text_muted.to_color32()),
        );
        ui.add_space(6.0);

        if draft.passwords.entries.is_empty() {
            ui.label(
                egui::RichText::new("No saved domain credentials.")
                    .color(palette.text_muted.to_color32()),
            );
        } else {
            for (idx, entry) in draft.passwords.entries.iter().enumerate() {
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
                            if add_toolbar_button(ui, "Remove", false, palette).clicked() {
                                remove_domain = Some(entry.domain.clone());
                            }
                        });
                    });
                });
            }
        }
    });

    if let Some(domain) = remove_domain {
        draft.remove_credential(&domain);
    }

    section_card(ui, "Add Credential", palette, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut draft.new_cred_domain)
                    .desired_width(200.0)
                    .hint_text(hint_text("Domain (e.g. files.example.com)", palette)),
            );
            ui.add(
                egui::TextEdit::singleline(&mut draft.new_cred_username)
                    .desired_width(130.0)
                    .hint_text(hint_text("Username", palette)),
            );
            ui.add(
                egui::TextEdit::singleline(&mut draft.new_cred_password)
                    .password(true)
                    .desired_width(130.0)
                    .hint_text(hint_text("Password", palette)),
            );
            let can_add = !draft.new_cred_domain.trim().is_empty();
            if add_primary_button_enabled(ui, can_add, "Add", palette)
                .on_disabled_hover_text("Enter a domain to add credentials")
                .clicked()
            {
                draft.add_credential();
            }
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

    section_card(ui, "LinDM", &palette, |ui| {
        ui.label(
            egui::RichText::new("Open-source desktop download manager for Linux and Windows")
                .color(palette.text_muted.to_color32()),
        );
        ui.add_space(8.0);

        egui::Grid::new("about_info_grid")
            .num_columns(2)
            .spacing([12.0, 6.0])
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
    });

    section_card(ui, "Updates", &palette, |ui| {
        ui.horizontal(|ui| {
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
            if let Some(status) = state.update_status_text {
                ui.add_space(6.0);
                ui.label(egui::RichText::new(status).color(palette.text_muted.to_color32()));
            }
        });
    });

    section_card(ui, "Links", &palette, |ui| {
        for (idx, &(label, url)) in ABOUT_LINKS.iter().enumerate() {
            if idx > 0 {
                ui.add_space(4.0);
            }
            if styled_link(ui, label, &palette).clicked() {
                actions.open_link = Some(url);
            }
        }
    });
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
            &["OK", "Save"]
        } else {
            &["OK"]
        };
        right_aligned_buttons(ui, footer_labels, |ui| {
            if ui.add(secondary_button("OK")).clicked() {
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
    let title = if modal.mode == RemoveMode::DeleteFileKeepHistory {
        "Delete File"
    } else if count == 1 {
        "Remove Download"
    } else {
        "Remove Downloads"
    };
    let display_name = middle_truncate(&modal.first_filename, 56);
    let message = if count == 1 {
        format!("Manage \"{display_name}\"?")
    } else {
        format!("Manage {count} selected downloads?")
    };
    let has_completed = !modal.completed_snapshot.is_empty();
    let w = modal_width(ctx, 440.0);

    let resp = egui::Modal::new(egui::Id::new("remove_download_modal")).show(ctx, |ui| {
        ui.set_width(w);
        ui.set_max_width(w);
        ui.label(egui::RichText::new(title).heading().strong());
        ui.add_space(6.0);
        let msg_resp = ui.add(egui::Label::new(message).wrap());
        if count == 1 && modal.first_filename.chars().count() > 56 {
            msg_resp.on_hover_text(&modal.first_filename);
        }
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
                ui.add(
                    egui::Label::new(egui::RichText::new(warn).color(palette.error.to_color32()))
                        .wrap(),
                );
            }
        }
        ui.add_space(12.0);
        ui.separator();
        ui.add_space(8.0);
        let confirm_label = modal.mode.confirm_label();
        right_aligned_buttons(ui, &["Cancel", confirm_label], |ui| {
            if ui.add(secondary_button("Cancel")).clicked() {
                decision = Some(false);
            }
            let confirm_resp = match modal.mode {
                RemoveMode::DeleteFileKeepHistory | RemoveMode::RemoveAndDeleteFile => {
                    add_destructive_button(ui, confirm_label, palette)
                }
                RemoveMode::RemoveFromList => add_primary_button(ui, confirm_label, palette),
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

pub fn render_pairing_banner(
    ctx: &egui::Context,
    req: &PairingRequest,
    approve_ready: bool,
    in_flight: bool,
    palette: &ThemePalette,
) -> Option<bool> {
    let mut decision = None;
    let panel_resp = egui::TopBottomPanel::top("pairing_banner")
        .frame(banner_frame(palette))
        .show_separator_line(true)
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(format_pairing_banner_label(req));
                pill_frame(palette.surface.to_color32()).show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(&req.code)
                            .monospace()
                            .strong()
                            .color(palette.accent_link.to_color32()),
                    );
                });
                ui.add_space(8.0);
                if ui
                    .add_enabled(!in_flight, secondary_button("Deny"))
                    .clicked()
                {
                    decision = Some(false);
                }
                if add_primary_button_enabled(ui, approve_ready && !in_flight, "Approve", palette)
                    .on_disabled_hover_text("Verify the pairing code before approving")
                    .clicked()
                {
                    decision = Some(true);
                }
            });
        });
    paint_left_signal_rail(
        ctx.layer_painter(panel_resp.response.layer_id),
        panel_resp.response.rect,
        palette.info_border.to_color32(),
    );
    decision
}

pub fn render_update_banner(
    ctx: &egui::Context,
    version: &str,
    palette: &ThemePalette,
) -> UpdateBannerAction {
    let mut action = UpdateBannerAction::None;
    let panel_resp = egui::TopBottomPanel::top("update_banner")
        .frame(banner_frame(palette))
        .show_separator_line(true)
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("LinDM v{version} is available."));
                right_aligned_buttons(ui, &["Download Update", "Dismiss"], |ui| {
                    if add_primary_button(ui, "Download Update", palette).clicked() {
                        action = UpdateBannerAction::OpenRelease;
                    }
                    if add_toolbar_button(ui, "Dismiss", false, palette).clicked() {
                        action = UpdateBannerAction::Dismiss;
                    }
                });
            });
        });
    paint_left_signal_rail(
        ctx.layer_painter(panel_resp.response.layer_id),
        panel_resp.response.rect,
        palette.info_border.to_color32(),
    );
    action
}

fn paint_left_signal_rail(painter: egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let rail = egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height()));
    painter.rect_filled(rail, 0.0, color);
}

#[allow(clippy::too_many_arguments)]
pub fn render_status_bar(
    ctx: &egui::Context,
    status_text: &str,
    connection_state: &ConnectionState,
    selected: usize,
    show_settings: bool,
    active: usize,
    total: usize,
    aggregate_speed_bps: u64,
    palette: &ThemePalette,
) {
    egui::TopBottomPanel::bottom("status_bar")
        .frame(status_bar_frame(palette))
        .show_separator_line(true)
        .show(ctx, |ui| {
            let dot_color = match connection_state {
                ConnectionState::Connected => palette.success.to_color32(),
                ConnectionState::Connecting => palette.warning_text.to_color32(),
                ConnectionState::Disconnected(_) => palette.error.to_color32(),
            };
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let summary_text = format!("{active} active / {total} total");
                ui.label(
                    egui::RichText::new(summary_text)
                        .monospace()
                        .color(palette.text_muted.to_color32()),
                );
                if aggregate_speed_bps > 0 {
                    ui.separator();
                    pill_frame(palette.info_bg.to_color32()).show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(format!("↓ {}", format_speed(aggregate_speed_bps)))
                                .monospace()
                                .strong()
                                .color(palette.accent_link.to_color32()),
                        );
                    });
                }
                if selected > 0 && !show_settings {
                    ui.separator();
                    ui.label(
                        egui::RichText::new(format!("{selected} selected"))
                            .monospace()
                            .color(palette.text_muted.to_color32()),
                    );
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(dot_rect.center(), 3.5, dot_color);
                    match connection_state {
                        ConnectionState::Disconnected(reason) => {
                            ui.label(
                                egui::RichText::new("Disconnected")
                                    .strong()
                                    .color(palette.error.to_color32()),
                            );
                            if !reason.is_empty() {
                                ui.separator();
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(reason)
                                            .color(palette.error.to_color32()),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(reason);
                            }
                        }
                        ConnectionState::Connecting => {
                            let text = if status_text.is_empty() {
                                "Connecting to LinDM..."
                            } else {
                                status_text
                            };
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(text)
                                        .color(palette.text_muted.to_color32()),
                                )
                                .truncate(),
                            )
                            .on_hover_text(text);
                        }
                        ConnectionState::Connected => {
                            if !status_text.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(status_text)
                                            .color(palette.text.to_color32()),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(status_text);
                            } else {
                                ui.label(
                                    egui::RichText::new("Ready")
                                        .color(palette.text_muted.to_color32()),
                                );
                            }
                        }
                    }
                });
            });
        });
}

pub fn can_handle_global_activation_key(ctx: &egui::Context) -> bool {
    !ctx.wants_keyboard_input() && ctx.memory(|m| m.focused().is_none())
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
                let (badge_kind, title, subtitle, show_add_cta, show_clear_cta) =
                    if total_downloads == 0 {
                        match connection_state {
                            ConnectionState::Disconnected(reason) => (
                                EmptyBadgeKind::Offline,
                                "Cannot reach LinDM service",
                                reason.as_str(),
                                false,
                                false,
                            ),
                            ConnectionState::Connecting => (
                                EmptyBadgeKind::Download,
                                "Connecting to LinDM...",
                                "Loading your download list from the background service.",
                                false,
                                false,
                            ),
                            ConnectionState::Connected if !model.is_initialized() => (
                                EmptyBadgeKind::Download,
                                "Connecting to LinDM...",
                                "Loading your download list from the background service.",
                                false,
                                false,
                            ),
                            ConnectionState::Connected if table_state.search_active => (
                                EmptyBadgeKind::Search,
                                "No matching downloads",
                                "No downloads match your search query.",
                                false,
                                true,
                            ),
                            ConnectionState::Connected => (
                                EmptyBadgeKind::Download,
                                "No downloads yet",
                                "Add a link to start downloading, or press Ctrl+N.",
                                true,
                                false,
                            ),
                        }
                    } else {
                        (
                            EmptyBadgeKind::Search,
                            "No matching downloads",
                            "No downloads match your search query.",
                            false,
                            true,
                        )
                    };

                ui.centered_and_justified(|ui| {
                    let card_w = (ui.available_width() - 48.0).clamp(280.0, 420.0);
                    ui.vertical_centered(|ui| {
                        ui.add_space(32.0);
                        section_card_frame(palette)
                            .inner_margin(egui::Margin::symmetric(28, 24))
                            .show(ui, |ui| {
                                ui.set_max_width(card_w);
                                ui.vertical_centered(|ui| {
                                    paint_empty_state_badge(ui, badge_kind, palette);
                                    ui.add_space(10.0);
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
                                    if show_add_cta {
                                        ui.add_space(14.0);
                                        if ui.add(secondary_button("Add Download URL")).clicked() {
                                            actions.open_add_clicked = true;
                                        }
                                    } else if show_clear_cta {
                                        ui.add_space(14.0);
                                        if ui.add(secondary_button("Clear Search")).clicked() {
                                            actions.reset_search_clicked = true;
                                        }
                                    }
                                });
                            });
                    });
                });
                return;
            }

            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            let body_available_h = (ui.available_height() - TABLE_HEADER_HEIGHT).max(0.0);
            let needs_vscroll = visible_ids.len() as f32 * TABLE_ROW_HEIGHT > body_available_h;
            let scroll_style = ui.style().spacing.scroll;
            let scroll_reserve = if !scroll_style.floating && needs_vscroll {
                scroll_style.bar_width
                    + scroll_style.bar_inner_margin
                    + scroll_style.bar_outer_margin
            } else {
                0.0
            };
            let viewport_w = ui.available_width().max(1.0);
            let usable_viewport_w = (viewport_w - scroll_reserve).max(1.0);

            let initial_layout = table_state.layout(usable_viewport_w);

            let (header_rect, _) = ui.allocate_exact_size(
                egui::vec2(viewport_w, TABLE_HEADER_HEIGHT),
                egui::Sense::hover(),
            );
            ui.painter()
                .rect_filled(header_rect, 0.0, palette.table_header.to_color32());
            ui.painter().line_segment(
                [
                    egui::pos2(header_rect.left(), header_rect.bottom()),
                    egui::pos2(header_rect.right(), header_rect.bottom()),
                ],
                egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
            );

            let header_clip = egui::Rect::from_min_max(
                header_rect.min,
                egui::pos2(
                    (header_rect.left() + usable_viewport_w).min(header_rect.right()),
                    header_rect.bottom(),
                ),
            );
            let origin_x = header_rect.left();
            let active_sort_col = model.sort_column();
            let active_sort_dir = model.sort_direction();
            let dividers_resizable =
                lindm_client::TableColumnLayout::dividers_resizable(usable_viewport_w);
            let half_hit = if dividers_resizable {
                TABLE_DIVIDER_HIT_W * 0.5
            } else {
                0.0
            };
            let mut auto_fit_all = false;
            let mut reset_widths = false;
            let mut divider_hovered = [false; METRIC_COLUMN_COUNT];
            let mut divider_hovered_or_dragged = false;

            // 1. Five internal column splitters (no handle on the right edge of Last Try).
            if dividers_resizable {
                for (div_idx, hovered_slot) in divider_hovered.iter_mut().enumerate() {
                    let sep_x = origin_x + initial_layout.divider_x(div_idx);
                    let raw_hit = egui::Rect::from_center_size(
                        egui::pos2(sep_x, header_rect.center().y),
                        egui::vec2(TABLE_DIVIDER_HIT_W, TABLE_HEADER_HEIGHT),
                    );
                    let div_id = ui.id().with(("table_col_divider", div_idx));
                    let hit_rect = raw_hit.intersect(header_clip);
                    let is_drag_active = table_state.dragging_divider() == Some(div_idx)
                        || ctx.dragged_id() == Some(div_id)
                        || ctx.drag_stopped_id() == Some(div_id);
                    if hit_rect.width() <= 0.5 && !is_drag_active {
                        continue;
                    }
                    let interact_rect = if hit_rect.width() > 0.5 {
                        hit_rect
                    } else {
                        raw_hit
                    };
                    // Pointer click-and-drag without Focusable so Tab does not land on invisible resize handles.
                    let div_resp = ui.interact(
                        interact_rect,
                        div_id,
                        egui::Sense::CLICK | egui::Sense::DRAG,
                    );
                    let left_label = SortColumn::ALL[div_idx].label();
                    let right_label = SortColumn::ALL[div_idx + 1].label();
                    div_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Other,
                            true,
                            format!("Resize {left_label} and {right_label} columns"),
                        )
                    });

                    let active = div_resp.dragged();
                    let hovered = div_resp.hovered();
                    *hovered_slot = hovered;
                    if hovered || active {
                        divider_hovered_or_dragged = true;
                        ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    }

                    if div_resp.drag_started() {
                        let start_x = ctx
                            .input(|i| {
                                i.pointer
                                    .press_origin()
                                    .or_else(|| i.pointer.interact_pos())
                            })
                            .map_or(sep_x, |p| p.x);
                        table_state.drag_anchor =
                            Some((div_idx, start_x, table_state.metric_widths));
                    }
                    if active {
                        let (start_x, anchor_widths) = match table_state.drag_anchor {
                            Some((idx, sx, widths)) if idx == div_idx => (sx, widths),
                            _ => {
                                let sx = ctx
                                    .input(|i| {
                                        i.pointer
                                            .press_origin()
                                            .or_else(|| i.pointer.interact_pos())
                                    })
                                    .map_or(sep_x, |p| p.x);
                                let widths = table_state.metric_widths;
                                table_state.drag_anchor = Some((div_idx, sx, widths));
                                (sx, widths)
                            }
                        };
                        if let Some(pointer_x) = div_resp
                            .interact_pointer_pos()
                            .or_else(|| ctx.input(|i| i.pointer.interact_pos()))
                            .map(|p| p.x)
                        {
                            let total_delta_x = pointer_x - start_x;
                            if let Some(next_widths) = lindm_client::drag_divider_from_anchor(
                                anchor_widths,
                                div_idx,
                                total_delta_x,
                                usable_viewport_w,
                            ) {
                                table_state.metric_widths = next_widths;
                            }
                        }
                    }
                    if div_resp.drag_stopped() {
                        if let Some((idx, _, anchor_widths)) = table_state.drag_anchor.take() {
                            if idx == div_idx
                                && lindm_client::metric_widths_changed(
                                    anchor_widths,
                                    table_state.metric_widths,
                                )
                            {
                                actions.layout_changed = true;
                            }
                        }
                    }
                    if div_resp.double_clicked() {
                        let before = table_state.metric_widths;
                        table_state.reset_divider(div_idx);
                        if lindm_client::metric_widths_changed(before, table_state.metric_widths) {
                            actions.layout_changed = true;
                        }
                    }
                }
            } else {
                table_state.drag_anchor = None;
            }

            if !ctx.input(|i| i.pointer.any_down()) {
                table_state.drag_anchor = None;
            }

            // 2. Clickable column headers (inset from internal divider hit-zones).
            let mut header_states = [(false, false, false); TABLE_COLUMN_COUNT];
            let post_drag_layout = table_state.layout(usable_viewport_w);
            for col in SortColumn::ALL {
                let col_idx = col.index();
                let span = post_drag_layout.columns[col_idx];
                let col_rect = egui::Rect::from_min_size(
                    egui::pos2(origin_x + span.x, header_rect.top()),
                    egui::vec2(span.width, header_rect.height()),
                );
                let click_left = col_rect.left() + if col_idx > 0 { half_hit } else { 0.0 };
                let right_inset = if col_idx + 1 < TABLE_COLUMN_COUNT {
                    half_hit
                } else {
                    0.0
                };
                let click_right = (col_rect.right() - right_inset).max(click_left);
                let click_rect = egui::Rect::from_min_max(
                    egui::pos2(click_left, header_rect.top()),
                    egui::pos2(click_right, header_rect.bottom()),
                )
                .intersect(header_clip);

                if click_rect.width() > 1.0 {
                    let header_id = ui.id().with(("table_col_header", col_idx));
                    let header_resp = ui.interact(click_rect, header_id, egui::Sense::click());
                    header_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, col.label())
                    });
                    let hovered = header_resp.hovered() && !divider_hovered_or_dragged;
                    let active = header_resp.is_pointer_button_down_on();
                    let focused = header_resp.has_focus();
                    header_states[col_idx] = (hovered, active, focused);
                    if hovered {
                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if header_resp.clicked() {
                        actions.sort_clicked = Some(col);
                    }
                    header_resp.context_menu(|ui| {
                        if ui.button("Auto-Fit All Columns").clicked() {
                            auto_fit_all = true;
                            ui.close_menu();
                        }
                        if ui.button("Reset Column Widths").clicked() {
                            reset_widths = true;
                            ui.close_menu();
                        }
                    });
                }
            }

            if auto_fit_all {
                let before = table_state.metric_widths;
                for metric_idx in 0..METRIC_COLUMN_COUNT {
                    let fit_w = measure_metric_autofit_width(
                        ui,
                        metric_idx,
                        model,
                        visible_ids,
                        &table_state.visible_row_range,
                    );
                    table_state.set_metric_width(metric_idx, fit_w);
                }
                if lindm_client::metric_widths_changed(before, table_state.metric_widths) {
                    actions.layout_changed = true;
                }
                ctx.request_repaint();
            } else if reset_widths {
                let before = table_state.metric_widths;
                table_state.reset_widths();
                if lindm_client::metric_widths_changed(before, table_state.metric_widths) {
                    actions.layout_changed = true;
                }
                ctx.request_repaint();
            }

            let final_layout = table_state.layout(usable_viewport_w);
            let header_painter = ui.painter_at(header_clip);
            for col in SortColumn::ALL {
                let col_idx = col.index();
                let span = final_layout.columns[col_idx];
                let col_rect = egui::Rect::from_min_size(
                    egui::pos2(origin_x + span.x, header_rect.top()),
                    egui::vec2(span.width, header_rect.height()),
                );
                let (hovered, active, focused) = header_states[col_idx];

                if col_rect.intersects(header_clip) {
                    if active {
                        header_painter.rect_filled(
                            col_rect,
                            0.0,
                            palette.surface_active.to_color32(),
                        );
                    } else if hovered {
                        header_painter.rect_filled(
                            col_rect,
                            0.0,
                            palette.surface_hover.to_color32(),
                        );
                    }
                    if focused {
                        header_painter.rect_stroke(
                            col_rect.shrink(1.0),
                            0.0,
                            egui::Stroke::new(1.5_f32, ui.visuals().selection.stroke.color),
                            egui::StrokeKind::Inside,
                        );
                    }

                    let sort_dir = (active_sort_col == col).then_some(active_sort_dir);
                    paint_header_label(
                        ui,
                        &header_painter,
                        col_rect.shrink2(egui::vec2(TABLE_CELL_PAD_X, 0.0)),
                        col.label(),
                        column_align(col),
                        sort_dir,
                        palette,
                    );
                }
            }

            // Paint the 5 internal header dividers on top of header fills.
            for (div_idx, &is_hovered) in divider_hovered.iter().enumerate() {
                let sep_x = origin_x + final_layout.divider_x(div_idx);
                if sep_x < header_clip.left() - 2.0 || sep_x > header_clip.right() + 2.0 {
                    continue;
                }
                let is_dragging = table_state.dragging_divider() == Some(div_idx);
                let stroke = if dividers_resizable && (is_dragging || is_hovered) {
                    egui::Stroke::new(2.0_f32, palette.accent_link.to_color32())
                } else {
                    egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32())
                };
                header_painter.line_segment(
                    [
                        egui::pos2(sep_x, header_rect.top()),
                        egui::pos2(sep_x, header_rect.bottom()),
                    ],
                    stroke,
                );
            }

            let row_w = final_layout.total_width();
            let mut rendered_range = 0..0;

            let scroll_output = egui::ScrollArea::vertical()
                .id_salt("downloads_table_scroll")
                .auto_shrink([false, false])
                .show_rows(ui, TABLE_ROW_HEIGHT, visible_ids.len(), |ui, row_range| {
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    rendered_range = row_range.clone();

                    if let Some(target_id) = &keyboard_scrolled_id {
                        if let Some(target_idx) = visible_ids.iter().position(|id| id == target_id)
                        {
                            if !row_range.contains(&target_idx) {
                                let offset_rows = target_idx as f32 - row_range.start as f32;
                                let target_y = ui.cursor().top() + offset_rows * TABLE_ROW_HEIGHT;
                                ui.scroll_to_rect(
                                    egui::Rect::from_x_y_ranges(
                                        ui.clip_rect().x_range(),
                                        target_y..=(target_y + TABLE_ROW_HEIGHT),
                                    ),
                                    Some(egui::Align::Center),
                                );
                            }
                        }
                    }

                    for idx in row_range {
                        let Some(id) = visible_ids.get(idx) else {
                            continue;
                        };
                        let Some(view) = model.get(id) else {
                            continue;
                        };
                        let is_selected = selection.is_selected(id);

                        ui.push_id(id, |ui| {
                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                egui::vec2(row_w, TABLE_ROW_HEIGHT),
                                egui::Sense::click(),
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
                            if is_selected {
                                let accent_bar = egui::Rect::from_min_size(
                                    row_rect.min,
                                    egui::vec2(3.0, row_rect.height()),
                                );
                                ui.painter().rect_filled(
                                    accent_bar,
                                    0.0,
                                    palette.accent_link.to_color32(),
                                );
                            }
                            if row_resp.has_focus() {
                                ui.painter().rect_stroke(
                                    row_rect.shrink(1.0),
                                    0.0,
                                    egui::Stroke::new(1.5_f32, ui.visuals().selection.stroke.color),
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

                            let filename_cell = padded_cell_rect(column_rect(
                                row_rect,
                                final_layout.span(SortColumn::FileName),
                            ));
                            let filename_rect = if filename_cell.width() >= 36.0 {
                                let glyph_rect = egui::Rect::from_center_size(
                                    egui::pos2(
                                        filename_cell.left() + 6.5,
                                        filename_cell.center().y,
                                    ),
                                    egui::vec2(13.0, 13.0),
                                );
                                paint_file_type_glyph(
                                    ui.painter(),
                                    glyph_rect,
                                    &view.item.filename,
                                    palette.text_muted.to_color32(),
                                );
                                egui::Rect::from_min_max(
                                    egui::pos2(filename_cell.left() + 19.0, filename_cell.top()),
                                    filename_cell.max,
                                )
                            } else {
                                filename_cell
                            };
                            aligned_cell(
                                ui,
                                filename_rect,
                                egui::Align::Min,
                                egui::RichText::new(&view.item.filename)
                                    .strong()
                                    .color(palette.text.to_color32()),
                            );

                            let size_text = format_table_size(view);
                            mono_cell(
                                ui,
                                padded_cell_rect(column_rect(
                                    row_rect,
                                    final_layout.span(SortColumn::Size),
                                )),
                                &size_text,
                                egui::Align::Center,
                                palette.text.to_color32(),
                            );

                            let status_text = format_table_status(view);
                            let status_color = match view.item.status {
                                PersistedStatus::Completed if view.item.file_missing => {
                                    palette.warning_text.to_color32()
                                }
                                PersistedStatus::Completed => palette.success.to_color32(),
                                PersistedStatus::Failed => palette.error.to_color32(),
                                PersistedStatus::Downloading => palette.accent_link.to_color32(),
                                PersistedStatus::Queued | PersistedStatus::Paused => {
                                    palette.text_muted.to_color32()
                                }
                            };
                            let status_strong = !matches!(
                                view.item.status,
                                PersistedStatus::Queued | PersistedStatus::Paused
                            );
                            let status_rich = |txt: &str| {
                                let rich = egui::RichText::new(txt).color(status_color);
                                if status_strong {
                                    rich.strong()
                                } else {
                                    rich
                                }
                            };
                            let status_col_rect =
                                column_rect(row_rect, final_layout.span(SortColumn::Status));
                            let status_cell_rect = padded_cell_rect(status_col_rect);
                            if let Some(frac) = view
                                .inline_progress_fraction()
                                .filter(|_| status_col_rect.width() >= 64.0)
                            {
                                let bar_h = 4.0_f32;
                                let text_rect = egui::Rect::from_min_max(
                                    status_cell_rect.min,
                                    egui::pos2(
                                        status_cell_rect.max.x,
                                        (status_cell_rect.max.y - (bar_h + 3.0))
                                            .max(status_cell_rect.min.y),
                                    ),
                                );
                                aligned_cell(
                                    ui,
                                    text_rect,
                                    egui::Align::Center,
                                    status_rich(&status_text),
                                );
                                let bar_rect = egui::Rect::from_min_max(
                                    egui::pos2(
                                        status_cell_rect.left(),
                                        status_cell_rect.bottom() - bar_h - 1.0,
                                    ),
                                    egui::pos2(
                                        status_cell_rect.right(),
                                        status_cell_rect.bottom() - 1.0,
                                    ),
                                )
                                .intersect(ui.clip_rect());
                                if bar_rect.width() > 1.0 && bar_rect.height() > 0.5 {
                                    let track_color = if is_selected {
                                        palette.progress_track_selected.to_color32()
                                    } else {
                                        palette.progress_track.to_color32()
                                    };
                                    let fill_color = if view.item.status == PersistedStatus::Paused
                                    {
                                        palette.progress_paused.to_color32()
                                    } else {
                                        palette.accent_link.to_color32()
                                    };
                                    let radius = egui::CornerRadius::same(2);
                                    ui.painter().rect_filled(bar_rect, radius, track_color);
                                    let fill_w = (bar_rect.width() * frac as f32)
                                        .clamp(0.0, bar_rect.width());
                                    if fill_w > 0.5 {
                                        let fill_rect = egui::Rect::from_min_size(
                                            bar_rect.min,
                                            egui::vec2(fill_w, bar_rect.height()),
                                        );
                                        ui.painter().rect_filled(fill_rect, radius, fill_color);
                                    }
                                }
                            } else {
                                aligned_cell(
                                    ui,
                                    status_cell_rect,
                                    egui::Align::Center,
                                    status_rich(&status_text),
                                );
                            }

                            let bandwidth_text = format_bandwidth(view);
                            mono_cell(
                                ui,
                                padded_cell_rect(column_rect(
                                    row_rect,
                                    final_layout.span(SortColumn::Bandwidth),
                                )),
                                &bandwidth_text,
                                egui::Align::Center,
                                palette.text.to_color32(),
                            );

                            let remaining_text = format_remaining_time(view);
                            mono_cell(
                                ui,
                                padded_cell_rect(column_rect(
                                    row_rect,
                                    final_layout.span(SortColumn::RemainingTime),
                                )),
                                &remaining_text,
                                egui::Align::Center,
                                palette.text.to_color32(),
                            );

                            let last_try_text = format_last_try(last_try_timestamp(&view.item));
                            mono_cell(
                                ui,
                                padded_cell_rect(column_rect(
                                    row_rect,
                                    final_layout.span(SortColumn::LastTry),
                                )),
                                &last_try_text,
                                egui::Align::Center,
                                palette.text_muted.to_color32(),
                            );

                            row_resp.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::WidgetType::SelectableLabel,
                                    true,
                                    is_selected,
                                    format!(
                                        "{}, {}, {}",
                                        view.item.filename, size_text, status_text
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
                                    .is_some_and(|pos| filename_rect.contains(pos))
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
                                (full_w > filename_rect.width() + 0.5)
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
                                if menu_summary.pausable > 0 && ui.button("Pause").clicked() {
                                    actions.context_pause = Some(vec![id.clone()]);
                                    ui.close_menu();
                                }
                                if menu_summary.resumable > 0 && ui.button("Resume").clicked() {
                                    actions.context_resume = Some(vec![id.clone()]);
                                    ui.close_menu();
                                }
                                if single_row
                                    && status == PersistedStatus::Completed
                                    && ui
                                        .add_enabled(!file_missing, egui::Button::new("Open File"))
                                        .on_disabled_hover_text(
                                            "Downloaded file is no longer on disk",
                                        )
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
                                if menu_summary.single_redownloadable
                                    && ui.button("Redownload").clicked()
                                {
                                    actions.context_redownload = Some(id.clone());
                                    ui.close_menu();
                                }
                                if single_row && ui.button("Properties").clicked() {
                                    actions.context_properties = Some(id.clone());
                                    ui.close_menu();
                                }
                                ui.separator();
                                if ui.button("Remove from list").clicked() {
                                    actions.context_delete =
                                        Some((vec![id.clone()], RemoveMode::RemoveFromList));
                                    ui.close_menu();
                                }
                                if menu_summary.completed_present > 0 {
                                    if ui.button("Delete file (keep in history)").clicked() {
                                        actions.context_delete = Some((
                                            vec![id.clone()],
                                            RemoveMode::DeleteFileKeepHistory,
                                        ));
                                        ui.close_menu();
                                    }
                                    if ui.button("Remove from list & delete file").clicked() {
                                        actions.context_delete = Some((
                                            vec![id.clone()],
                                            RemoveMode::RemoveAndDeleteFile,
                                        ));
                                        ui.close_menu();
                                    }
                                }
                            });
                        });
                    }
                });

            table_state.visible_row_range = rendered_range;

            // Paint full-height 1px vertical column separators through the table body.
            let body_rect = scroll_output.inner_rect;
            for div_idx in 0..METRIC_COLUMN_COUNT {
                let sep_x = header_rect.left() + final_layout.divider_x(div_idx);
                if sep_x >= body_rect.left() && sep_x <= body_rect.right() {
                    let color = if table_state.dragging_divider() == Some(div_idx) {
                        palette.accent_link.to_color32()
                    } else {
                        palette.border_subtle.to_color32()
                    };
                    ui.painter().line_segment(
                        [
                            egui::pos2(sep_x, header_rect.bottom()),
                            egui::pos2(sep_x, body_rect.bottom()),
                        ],
                        egui::Stroke::new(1.0_f32, color),
                    );
                }
            }
        });

    actions
}

fn column_align(col: SortColumn) -> egui::Align {
    match col {
        SortColumn::FileName => egui::Align::Min,
        SortColumn::Size
        | SortColumn::Status
        | SortColumn::Bandwidth
        | SortColumn::RemainingTime
        | SortColumn::LastTry => egui::Align::Center,
    }
}

fn column_rect(row_rect: egui::Rect, span: ColumnSpan) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(row_rect.left() + span.x, row_rect.top()),
        egui::vec2(span.width, row_rect.height()),
    )
}

fn padded_cell_rect(col_rect: egui::Rect) -> egui::Rect {
    let min_x = (col_rect.left() + TABLE_CELL_PAD_X).min(col_rect.center().x);
    let max_x = (col_rect.right() - TABLE_CELL_PAD_X).max(min_x);
    let min_y = col_rect.top() + 2.0;
    let max_y = (col_rect.bottom() - 2.0).max(min_y);
    egui::Rect::from_min_max(egui::pos2(min_x, min_y), egui::pos2(max_x, max_y))
}

fn paint_header_label(
    ui: &egui::Ui,
    painter: &egui::Painter,
    rect: egui::Rect,
    text: &str,
    align: egui::Align,
    sort_dir: Option<SortDirection>,
    palette: &ThemePalette,
) {
    if rect.width() <= 1.0 {
        return;
    }
    let arrow_space = if sort_dir.is_some() { 13.0 } else { 0.0 };
    let text_color = if sort_dir.is_some() {
        palette.text.to_color32()
    } else {
        palette.text_muted.to_color32()
    };
    let font_id = egui::TextStyle::Small.resolve(ui.style());
    let max_text_w = (rect.width() - arrow_space).max(0.0);
    let mut job = egui::text::LayoutJob::single_section(
        text.to_string(),
        egui::TextFormat {
            font_id,
            color: text_color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_text_w,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = ui.fonts(|f| f.layout_job(job));
    let galley_size = galley.size();
    let text_y = rect.center().y - galley_size.y * 0.5;
    let (text_x, arrow_cx) = match align {
        egui::Align::Center => {
            let content_w = galley_size.x + arrow_space;
            let start_x = (rect.center().x - content_w * 0.5).max(rect.left());
            let ax = (start_x + galley_size.x + 8.0).min(rect.right() - 4.0);
            (start_x, ax)
        }
        egui::Align::Max => {
            let ax = rect.right() - 4.0;
            let tx = (rect.right() - arrow_space - galley_size.x).max(rect.left());
            (tx, ax)
        }
        egui::Align::Min => {
            let tx = rect.left();
            let ax = (tx + galley_size.x + 8.0).min(rect.right() - 4.0);
            (tx, ax)
        }
    };
    painter.galley(egui::pos2(text_x, text_y), galley, text_color);

    if let Some(dir) = sort_dir {
        let cy = rect.center().y;
        let half_w = 3.5;
        let half_h = 2.5;
        let points = match dir {
            SortDirection::Asc => vec![
                egui::pos2(arrow_cx, cy - half_h),
                egui::pos2(arrow_cx + half_w, cy + half_h),
                egui::pos2(arrow_cx - half_w, cy + half_h),
            ],
            SortDirection::Desc => vec![
                egui::pos2(arrow_cx - half_w, cy - half_h),
                egui::pos2(arrow_cx + half_w, cy - half_h),
                egui::pos2(arrow_cx, cy + half_h),
            ],
        };
        painter.add(egui::Shape::convex_polygon(
            points,
            palette.accent_link.to_color32(),
            egui::Stroke::NONE,
        ));
    }
}

#[derive(Clone, Copy)]
enum EmptyBadgeKind {
    Download,
    Search,
    Offline,
}

fn paint_empty_state_badge(ui: &mut egui::Ui, kind: EmptyBadgeKind, palette: &ThemePalette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::hover());
    let (bg, fg) = match kind {
        EmptyBadgeKind::Offline => (palette.chrome.to_color32(), palette.error.to_color32()),
        EmptyBadgeKind::Download | EmptyBadgeKind::Search => (
            palette.info_bg.to_color32(),
            palette.accent_link.to_color32(),
        ),
    };
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::same(10), bg);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(10),
        egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
        egui::StrokeKind::Inside,
    );
    let c = rect.center();
    let stroke = egui::Stroke::new(2.0_f32, fg);
    match kind {
        EmptyBadgeKind::Download => {
            painter.line_segment(
                [egui::pos2(c.x, c.y - 9.0), egui::pos2(c.x, c.y + 4.0)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(c.x - 5.0, c.y - 1.0), egui::pos2(c.x, c.y + 4.5)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(c.x + 5.0, c.y - 1.0), egui::pos2(c.x, c.y + 4.5)],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - 8.0, c.y + 9.0),
                    egui::pos2(c.x + 8.0, c.y + 9.0),
                ],
                stroke,
            );
        }
        EmptyBadgeKind::Search => {
            painter.circle_stroke(egui::pos2(c.x - 2.0, c.y - 2.0), 6.5, stroke);
            painter.line_segment(
                [
                    egui::pos2(c.x + 3.0, c.y + 3.0),
                    egui::pos2(c.x + 8.5, c.y + 8.5),
                ],
                stroke,
            );
        }
        EmptyBadgeKind::Offline => {
            painter.circle_stroke(c, 8.5, stroke);
            painter.line_segment(
                [
                    egui::pos2(c.x - 5.5, c.y - 5.5),
                    egui::pos2(c.x + 5.5, c.y + 5.5),
                ],
                stroke,
            );
        }
    }
}

fn paint_file_type_glyph(
    painter: &egui::Painter,
    rect: egui::Rect,
    filename: &str,
    color: egui::Color32,
) {
    let ext = filename.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    let stroke = egui::Stroke::new(1.2_f32, color);
    let c = rect.center();
    if ext.eq_ignore_ascii_case("iso")
        || ext.eq_ignore_ascii_case("img")
        || ext.eq_ignore_ascii_case("dmg")
    {
        painter.circle_stroke(c, 5.2, stroke);
        painter.circle_stroke(c, 1.8, stroke);
    } else if ext.eq_ignore_ascii_case("zip")
        || ext.eq_ignore_ascii_case("tar")
        || ext.eq_ignore_ascii_case("gz")
        || ext.eq_ignore_ascii_case("xz")
        || ext.eq_ignore_ascii_case("bz2")
        || ext.eq_ignore_ascii_case("zst")
        || ext.eq_ignore_ascii_case("7z")
        || ext.eq_ignore_ascii_case("rar")
        || ext.eq_ignore_ascii_case("deb")
        || ext.eq_ignore_ascii_case("rpm")
    {
        let box_rect = rect.shrink(1.5);
        painter.rect_stroke(
            box_rect,
            egui::CornerRadius::same(2),
            stroke,
            egui::StrokeKind::Inside,
        );
        painter.line_segment(
            [
                egui::pos2(box_rect.left(), box_rect.top() + 3.5),
                egui::pos2(box_rect.right(), box_rect.top() + 3.5),
            ],
            stroke,
        );
    } else {
        let doc = egui::Rect::from_center_size(c, egui::vec2(9.0, 11.0));
        painter.rect_stroke(
            doc,
            egui::CornerRadius::same(1),
            stroke,
            egui::StrokeKind::Inside,
        );
        painter.line_segment(
            [
                egui::pos2(doc.left() + 2.0, c.y - 1.5),
                egui::pos2(doc.right() - 2.0, c.y - 1.5),
            ],
            stroke,
        );
        painter.line_segment(
            [
                egui::pos2(doc.left() + 2.0, c.y + 2.0),
                egui::pos2(doc.right() - 3.0, c.y + 2.0),
            ],
            stroke,
        );
    }
}

fn measure_metric_autofit_width(
    ui: &egui::Ui,
    metric_idx: usize,
    model: &DownloadTableModel,
    visible_ids: &[String],
    visible_range: &std::ops::Range<usize>,
) -> f32 {
    let col = SortColumn::ALL[metric_idx + 1];
    let header_font = egui::TextStyle::Small.resolve(ui.style());
    let cell_font = match col {
        SortColumn::FileName | SortColumn::Status => egui::TextStyle::Body.resolve(ui.style()),
        SortColumn::Size
        | SortColumn::Bandwidth
        | SortColumn::RemainingTime
        | SortColumn::LastTry => egui::TextStyle::Monospace.resolve(ui.style()),
    };

    let mut max_text_w = ui.fonts(|f| {
        f.layout_no_wrap(col.label().to_string(), header_font, egui::Color32::WHITE)
            .size()
            .x
    }) + 14.0;

    let range = if visible_range.is_empty() {
        0..visible_ids.len().min(64)
    } else {
        visible_range.start.min(visible_ids.len())..visible_range.end.min(visible_ids.len())
    };
    for id in &visible_ids[range] {
        let Some(view) = model.get(id) else {
            continue;
        };
        let text = match col {
            SortColumn::FileName => view.item.filename.clone(),
            SortColumn::Size => format_table_size(view),
            SortColumn::Status => format_table_status(view),
            SortColumn::Bandwidth => format_bandwidth(view),
            SortColumn::RemainingTime => format_remaining_time(view),
            SortColumn::LastTry => format_last_try(last_try_timestamp(&view.item)),
        };
        if text.is_empty() {
            continue;
        }
        let w = ui.fonts(|f| {
            f.layout_no_wrap(text, cell_font.clone(), egui::Color32::WHITE)
                .size()
                .x
        });
        max_text_w = max_text_w.max(w);
    }

    lindm_client::clamp_metric_column_width(metric_idx, max_text_w + TABLE_AUTO_FIT_PAD_X)
}

fn aligned_cell(ui: &mut egui::Ui, rect: egui::Rect, align: egui::Align, text: egui::RichText) {
    let layout = match align {
        egui::Align::Max => egui::Layout::right_to_left(egui::Align::Center),
        egui::Align::Center => egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
        egui::Align::Min => egui::Layout::left_to_right(egui::Align::Center),
    };
    let mut cell_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout));
    cell_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    cell_ui.add(egui::Label::new(text).truncate().selectable(false));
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
