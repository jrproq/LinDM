use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use lindm_client::{
    completion_dialog_subtitle, count_label, format_bandwidth, format_bytes, format_eta_verbose,
    format_last_try, format_pairing_banner_label, format_progress_downloaded,
    format_progress_file_size, format_progress_status, format_properties_file_size,
    format_properties_status, format_remaining_time, format_speed, format_speed_precise,
    format_table_size, format_timestamp_local, is_pausable_status, last_try_timestamp,
    middle_truncate, segment_bar_slices, DownloadItem, DownloadTableModel, DownloadView,
    PairingRequest, RemoveMode, SelectionSummary, SettingsTab, SortColumn, SortDirection,
    ABOUT_LINKS,
};
use lindm_core::config::{MAX_CONCURRENT_DOWNLOADS, MIN_CONCURRENT_DOWNLOADS};
use lindm_core::{
    validate_download_url, PersistedStatus, ProxyMode, SpawnMode, MAX_CONNECTIONS, MIN_CONNECTIONS,
};

use crate::state::{
    AddUrlModalState, ConnectionState, PropertiesDraft, QueueCounts, QueueFilter, SelectionState,
    SettingsDraft, TableViewState, NARROW_RAIL_BREAKPOINT, PROGRESS_BODY_MARGIN,
    PROGRESS_FOOTER_PAD_Y, PROGRESS_GRID_SPACING_Y, PROGRESS_MAIN_BAR_H, PROGRESS_SECTION_GAP_MAIN,
    PROGRESS_SECTION_GAP_SEGMENTS, PROGRESS_SEGMENTS_BAR_H, RAIL_COMPACT_WIDTH,
    RAIL_EXPANDED_WIDTH, TRANSFER_ROW_HEIGHT,
};
use crate::theme::egui_theme::{
    add_destructive_button, add_primary_button, add_primary_button_enabled,
    add_primary_button_sized, add_settings_tab_button, add_toolbar_button, banner_frame,
    chrome_frame, hint_text, modal_width, paint_focus_ring, pill_frame, rail_frame,
    secondary_button, status_bar_frame, styled_link, workspace_header_frame,
};
use crate::theme::{ThemePalette, ThemePreference};

pub const SETTINGS_MAX_WIDTH: f32 = 660.0;
pub const SEARCH_BAR_MAX_WIDTH: f32 = 440.0;

const SORT_OPTIONS: [(SortColumn, &str); 5] = [
    (SortColumn::LastTry, "Recent"),
    (SortColumn::FileName, "Name"),
    (SortColumn::Size, "Size"),
    (SortColumn::Status, "Status"),
    (SortColumn::Bandwidth, "Speed"),
];

fn sort_label(col: SortColumn) -> &'static str {
    SORT_OPTIONS
        .iter()
        .find(|(c, _)| *c == col)
        .map_or("Recent", |(_, lbl)| *lbl)
}

#[derive(Debug, Default)]
pub struct LeftRailActions {
    pub open_add: bool,
    pub select_filter: Option<QueueFilter>,
    pub toggle_settings: bool,
    pub toggle_compact: bool,
}

pub struct LeftRailState {
    pub active_filter: QueueFilter,
    pub counts: QueueCounts,
    pub show_settings: bool,
    pub compact_override: Option<bool>,
    pub palette: ThemePalette,
}

#[derive(Debug, Default)]
pub struct WorkspaceHeaderActions {
    pub toggle_search: bool,
    pub pause_clicked: bool,
    pub resume_clicked: bool,
    pub delete_clicked: bool,
    pub sort_column_changed: Option<SortColumn>,
    pub toggle_sort_direction: bool,
}

pub struct WorkspaceHeaderState {
    pub active_filter: QueueFilter,
    pub visible_count: usize,
    pub search_open: bool,
    pub sort_column: SortColumn,
    pub sort_direction: SortDirection,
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
    pub row_pause_id: Option<String>,
    pub row_resume_id: Option<String>,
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
    pub reset_filter_clicked: bool,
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

pub fn render_left_rail(ctx: &egui::Context, state: &LeftRailState) -> LeftRailActions {
    let mut actions = LeftRailActions::default();
    let palette = &state.palette;
    let screen_w = ctx.screen_rect().width();
    let auto_compact = screen_w <= NARROW_RAIL_BREAKPOINT;
    let compact = state.compact_override.unwrap_or(auto_compact);
    let rail_w = if compact {
        RAIL_COMPACT_WIDTH
    } else {
        RAIL_EXPANDED_WIDTH
    };

    egui::SidePanel::left("nav_rail")
        .resizable(false)
        .exact_width(rail_w)
        .frame(rail_frame(palette))
        .show_separator_line(true)
        .show(ctx, |ui| {
            // Top brand row: single LinDM mark + wordmark + rail collapse toggle
            if compact {
                ui.vertical_centered(|ui| {
                    let toggle_resp = paint_icon_action_button(
                        ui,
                        egui::Id::new("rail_toggle_btn"),
                        28.0,
                        "Expand sidebar",
                        false,
                        palette,
                        paint_sidebar_glyph,
                    )
                    .on_hover_text("Expand navigation rail");
                    if toggle_resp.clicked() {
                        actions.toggle_compact = true;
                    }
                });
            } else {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    paint_brand_mark(ui, palette);
                    ui.label(
                        egui::RichText::new("LinDM")
                            .strong()
                            .size(15.0)
                            .color(palette.text.to_color32()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let toggle_resp = paint_icon_action_button(
                            ui,
                            egui::Id::new("rail_toggle_btn"),
                            28.0,
                            "Collapse sidebar",
                            false,
                            palette,
                            paint_sidebar_glyph,
                        )
                        .on_hover_text("Collapse navigation rail");
                        if toggle_resp.clicked() {
                            actions.toggle_compact = true;
                        }
                    });
                });
            }

            ui.add_space(10.0);

            // Primary CTA: + Add URL
            let add_w = ui.available_width();
            let add_label = if compact { "+" } else { "+ Add URL" };
            let add_resp =
                add_primary_button_sized(ui, true, add_label, egui::vec2(add_w, 32.0), palette)
                    .on_hover_text("Add download URL (Ctrl+N)");
            if compact {
                add_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "+ Add URL")
                });
            }
            if add_resp.clicked() {
                actions.open_add = true;
            }

            ui.add_space(10.0);

            // Queue filter navigation items
            ui.spacing_mut().item_spacing.y = 3.0;
            for filter in QueueFilter::ALL {
                let count = state.counts.for_filter(filter);
                let active = !state.show_settings && state.active_filter == filter;
                let resp = paint_rail_nav_item(
                    ui,
                    egui::Id::new(("rail_filter", filter.label())),
                    filter.label(),
                    Some(count),
                    active,
                    compact,
                    palette,
                    |painter, rect, color| paint_filter_glyph(painter, rect, filter, color),
                );
                if resp.clicked() {
                    actions.select_filter = Some(filter);
                }
            }

            // Bottom-anchored Settings entry (operational daemon status lives in bottom telemetry bar)
            ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;

                let settings_resp = paint_rail_nav_item(
                    ui,
                    egui::Id::new("rail_settings"),
                    "Settings",
                    None,
                    state.show_settings,
                    compact,
                    palette,
                    paint_settings_glyph,
                )
                .on_hover_text("Open Settings (Ctrl+,)");
                if settings_resp.clicked() {
                    actions.toggle_settings = true;
                }

                ui.separator();
            });
        });

    actions
}

#[allow(clippy::too_many_arguments)]
fn paint_rail_nav_item(
    ui: &mut egui::Ui,
    id: egui::Id,
    label: &str,
    count: Option<usize>,
    active: bool,
    compact: bool,
    palette: &ThemePalette,
    paint_icon: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 34.0), egui::Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, label));
    let resp = if compact {
        if let Some(n) = count {
            resp.on_hover_text(format!("{label} ({n})"))
        } else {
            resp.on_hover_text(label)
        }
    } else {
        resp
    };

    let radius = egui::CornerRadius::same(6);
    if active {
        ui.painter()
            .rect_filled(rect, radius, palette.row_selected.to_color32());
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left(), rect.top() + 5.0),
            egui::vec2(3.0, rect.height() - 10.0),
        );
        ui.painter().rect_filled(
            bar,
            egui::CornerRadius::same(2),
            palette.accent_indicator.to_color32(),
        );
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(rect, radius, palette.surface_hover.to_color32());
    }
    if resp.has_focus() {
        let focus_color = if ui.visuals().dark_mode {
            egui::Color32::from_rgb(0xB4, 0xC0, 0xD0)
        } else {
            egui::Color32::from_rgb(0x47, 0x55, 0x69)
        };
        ui.painter().rect_stroke(
            rect.shrink(1.0),
            radius,
            egui::Stroke::new(1.5_f32, focus_color),
            egui::StrokeKind::Inside,
        );
    }

    let fg = if active {
        palette.text.to_color32()
    } else {
        palette.text_muted.to_color32()
    };
    let icon_cx = if compact {
        rect.center().x
    } else {
        rect.left() + 18.0
    };
    let icon_rect =
        egui::Rect::from_center_size(egui::pos2(icon_cx, rect.center().y), egui::vec2(14.0, 14.0));
    paint_icon(ui.painter(), icon_rect, fg);

    if !compact {
        let mut right_limit = rect.right() - 8.0;
        if let Some(n) = count.filter(|&n| n > 0 || label == "All Downloads") {
            let count_str = n.to_string();
            let count_font = egui::TextStyle::Small.resolve(ui.style());
            let count_color = palette.text_muted.to_color32();
            let galley = ui.fonts(|f| f.layout_no_wrap(count_str, count_font, count_color));
            let pill_w = (galley.size().x + 12.0).max(20.0);
            let pill_h = 18.0;
            let pill_rect = egui::Rect::from_min_size(
                egui::pos2(right_limit - pill_w, rect.center().y - pill_h * 0.5),
                egui::vec2(pill_w, pill_h),
            );
            ui.painter().rect_filled(
                pill_rect,
                egui::CornerRadius::same(4),
                palette.surface_hover.to_color32(),
            );
            ui.painter().galley(
                egui::pos2(
                    pill_rect.center().x - galley.size().x * 0.5,
                    pill_rect.center().y - galley.size().y * 0.5,
                ),
                galley,
                count_color,
            );
            right_limit = pill_rect.left() - 6.0;
        }

        let label_left = rect.left() + 34.0;
        let label_w = (right_limit - label_left).max(0.0);
        let text_color = palette.text.to_color32();
        let font_id = egui::TextStyle::Body.resolve(ui.style());
        let mut job = egui::text::LayoutJob::single_section(
            label.to_string(),
            egui::TextFormat {
                font_id,
                color: text_color,
                ..Default::default()
            },
        );
        job.wrap = egui::text::TextWrapping {
            max_width: label_w,
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        };
        let galley = ui.fonts(|f| f.layout_job(job));
        ui.painter().galley(
            egui::pos2(label_left, rect.center().y - galley.size().y * 0.5),
            galley,
            text_color,
        );
    }

    let _ = id;
    resp
}

pub fn render_workspace_header(
    ctx: &egui::Context,
    state: &WorkspaceHeaderState,
) -> WorkspaceHeaderActions {
    let mut actions = WorkspaceHeaderActions::default();
    let palette = &state.palette;

    egui::TopBottomPanel::top("workspace_header")
        .frame(workspace_header_frame(palette))
        .show_separator_line(true)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    egui::RichText::new(state.active_filter.label())
                        .heading()
                        .strong()
                        .color(palette.text.to_color32()),
                );
                pill_frame(palette.surface_hover.to_color32()).show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(state.visible_count.to_string())
                            .monospace()
                            .small()
                            .color(palette.text_muted.to_color32()),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;

                    let dir_label = match state.sort_direction {
                        SortDirection::Asc => "Sort Ascending",
                        SortDirection::Desc => "Sort Descending",
                    };
                    let dir_resp = paint_icon_action_button(
                        ui,
                        egui::Id::new("sort_dir_toggle"),
                        28.0,
                        dir_label,
                        false,
                        palette,
                        |painter, rect, color| {
                            paint_sort_dir_glyph(painter, rect, state.sort_direction, color)
                        },
                    )
                    .on_hover_text(format!("{dir_label} (click to reverse)"));
                    if dir_resp.clicked() {
                        actions.toggle_sort_direction = true;
                    }

                    let mut chosen_sort = state.sort_column;
                    egui::ComboBox::from_id_salt("workspace_sort_combo")
                        .width(86.0)
                        .selected_text(sort_label(state.sort_column))
                        .show_ui(ui, |ui| {
                            for (col, lbl) in SORT_OPTIONS {
                                if ui.selectable_value(&mut chosen_sort, col, lbl).changed() {
                                    actions.sort_column_changed = Some(col);
                                }
                            }
                        });

                    if add_toolbar_button(ui, "Search", state.search_open, palette)
                        .on_hover_text("Filter downloads (Ctrl+F)")
                        .clicked()
                    {
                        actions.toggle_search = true;
                    }

                    if state.summary.total > 0 {
                        ui.separator();
                        let delete_lbl =
                            count_label("Delete", state.summary.total, state.summary.total);
                        if add_toolbar_button(ui, &delete_lbl, false, palette)
                            .on_hover_text("Remove selected downloads (Delete / Shift+Delete)")
                            .clicked()
                        {
                            actions.delete_clicked = true;
                        }
                        if state.summary.resumable > 0 {
                            let resume_lbl =
                                count_label("Resume", state.summary.resumable, state.summary.total);
                            if add_toolbar_button(ui, &resume_lbl, false, palette)
                                .on_hover_text("Resume selected downloads (Space)")
                                .clicked()
                            {
                                actions.resume_clicked = true;
                            }
                        }
                        if state.summary.pausable > 0 {
                            let pause_lbl =
                                count_label("Pause", state.summary.pausable, state.summary.total);
                            if add_toolbar_button(ui, &pause_lbl, false, palette)
                                .on_hover_text("Pause selected downloads (Space)")
                                .clicked()
                            {
                                actions.pause_clicked = true;
                            }
                        }
                    }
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
                let input_w = (bar_w - 58.0 - count_w - clear_w - close_w).clamp(140.0, 280.0);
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
        ui.add_space(10.0);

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
                                palette.accent_indicator.to_color32(),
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
                            palette.accent_indicator.to_color32(),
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
                            palette.accent_indicator.to_color32()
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

fn settings_section(
    ui: &mut egui::Ui,
    title: &str,
    first: bool,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    if !first {
        ui.add_space(16.0);
        ui.separator();
        ui.add_space(10.0);
    }
    section_heading(ui, title);
    add_contents(ui);
}

pub fn render_settings_panel(
    ctx: &egui::Context,
    state: &mut SettingsViewState<'_>,
) -> SettingsViewActions {
    let mut actions = SettingsViewActions::default();
    let palette = state.palette;

    egui::TopBottomPanel::top("settings_header")
        .frame(workspace_header_frame(&palette))
        .show_separator_line(true)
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
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if add_toolbar_button(ui, "Back to Downloads", false, &palette)
                        .on_hover_text("Return to Downloads (Esc)")
                        .clicked()
                    {
                        actions.cancel = true;
                    }
                });
            });
        });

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
                .fill(palette.canvas.to_color32())
                .inner_margin(egui::Margin::same(16)),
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

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        for (tab, label) in [
                            (SettingsTab::General, "General"),
                            (SettingsTab::Proxy, "Proxy / Socks"),
                            (SettingsTab::Passwords, "Passwords"),
                            (SettingsTab::About, "About"),
                        ] {
                            if add_settings_tab_button(ui, label, *state.tab == tab, &palette)
                                .clicked()
                            {
                                *state.tab = tab;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.separator();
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
                            ui.add_space(32.0);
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
    let folder_input_w = (content_w - 296.0).clamp(160.0, 340.0);
    let ua_input_w = (content_w - 260.0).clamp(160.0, 340.0);

    settings_section(ui, "Appearance", true, |ui| {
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

    settings_section(ui, "Folders", false, |ui| {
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

    settings_section(ui, "Connections and Speed", false, |ui| {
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

    settings_section(ui, "Behavior", false, |ui| {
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

    settings_section(ui, "Browser Extension", false, |ui| {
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

    settings_section(ui, "Proxy Server", true, |ui| {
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

    settings_section(ui, "Authentication", false, |ui| {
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
    settings_section(ui, "Saved Site Logins", true, |ui| {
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

    settings_section(ui, "Add Credential", false, |ui| {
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

    settings_section(ui, "LinDM", true, |ui| {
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

    settings_section(ui, "Updates", false, |ui| {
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

    settings_section(ui, "Links", false, |ui| {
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
        palette.accent_indicator.to_color32(),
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
        palette.accent_indicator.to_color32(),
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
                let summary_text = format!("{active} active · {total} total");
                ui.label(
                    egui::RichText::new(summary_text)
                        .monospace()
                        .color(palette.text_muted.to_color32()),
                );
                if aggregate_speed_bps > 0 {
                    ui.separator();
                    ui.label(
                        egui::RichText::new(format!("↓ {}", format_speed(aggregate_speed_bps)))
                            .monospace()
                            .strong()
                            .color(palette.accent_link.to_color32()),
                    );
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

fn format_short_date(unix_secs: i64) -> String {
    let full = format_last_try(unix_secs);
    let mut parts = full.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(mon), Some(day)) => format!("{mon} {day}"),
        _ => String::new(),
    }
}

fn format_row_primary_metric(view: &DownloadView) -> (String, bool) {
    if view.verifying {
        return ("Verifying".to_string(), false);
    }
    if view.item.status == PersistedStatus::Downloading {
        let speed = format_bandwidth(view);
        let eta = format_remaining_time(view);
        return match (speed.is_empty(), eta.is_empty()) {
            (false, false) => (format!("{speed} · {eta} left"), true),
            (false, true) => (speed, true),
            (true, _) => ("Starting".to_string(), false),
        };
    }
    let size = format_table_size(view);
    let date = format_short_date(last_try_timestamp(&view.item));
    if date.is_empty() || size == "-" {
        (size, false)
    } else {
        (format!("{size} · {date}"), false)
    }
}

fn format_row_metadata(view: &DownloadView, palette: &ThemePalette) -> (String, egui::Color32) {
    if view.verifying {
        let size = format_table_size(view);
        return (
            format!("{size} · Verifying..."),
            palette.text_muted.to_color32(),
        );
    }
    match view.item.status {
        PersistedStatus::Downloading => match (view.item.total_bytes, view.progress_fraction()) {
            (Some(total), Some(frac)) if total > 0 => (
                format!(
                    "{} of {} ({:.1}%) · Downloading",
                    format_bytes(view.item.downloaded_bytes),
                    format_bytes(total),
                    (frac * 100.0).clamp(0.0, 100.0)
                ),
                palette.text_muted.to_color32(),
            ),
            _ => (
                format!("{} · Downloading", format_bytes(view.item.downloaded_bytes)),
                palette.text_muted.to_color32(),
            ),
        },
        PersistedStatus::Paused => match (view.item.total_bytes, view.progress_fraction()) {
            (Some(total), Some(frac)) if total > 0 => (
                format!(
                    "Paused · {:.0}% · {} of {}",
                    (frac * 100.0).clamp(0.0, 100.0),
                    format_bytes(view.item.downloaded_bytes),
                    format_bytes(total)
                ),
                palette.text_muted.to_color32(),
            ),
            _ => ("Paused".to_string(), palette.text_muted.to_color32()),
        },
        PersistedStatus::Queued => ("Queued".to_string(), palette.text_muted.to_color32()),
        PersistedStatus::Completed if view.item.file_missing => (
            "File missing".to_string(),
            palette.warning_text.to_color32(),
        ),
        PersistedStatus::Completed => ("Complete".to_string(), palette.success.to_color32()),
        PersistedStatus::Failed => {
            let text = if let Some(err) = view
                .item
                .last_error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                format!("Failed · {err}")
            } else {
                "Failed".to_string()
            };
            (text, palette.error.to_color32())
        }
    }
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
                            "Add a link to start downloading, or press Ctrl+N.".to_string(),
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

                // Clean unboxed empty state (no nested card border)
                ui.centered_and_justified(|ui| {
                    let block_w = (ui.available_width() - 48.0).clamp(240.0, 400.0);
                    ui.vertical_centered(|ui| {
                        ui.set_max_width(block_w);
                        ui.add_space(48.0);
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
                                ui.add_space(14.0);
                                if add_primary_button(ui, "+ Add URL", palette).clicked() {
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

                                // Left file-type tonal icon box (32x32)
                                let icon_box = egui::Rect::from_min_size(
                                    egui::pos2(row_rect.left() + 16.0, row_rect.center().y - 16.0),
                                    egui::vec2(32.0, 32.0),
                                );
                                let icon_bg = if ui.visuals().dark_mode {
                                    palette.surface.to_color32()
                                } else {
                                    palette.row_selected.to_color32()
                                };
                                ui.painter().rect_filled(
                                    icon_box,
                                    egui::CornerRadius::same(6),
                                    icon_bg,
                                );
                                paint_file_type_glyph(
                                    ui.painter(),
                                    icon_box.shrink(8.0),
                                    &view.item.filename,
                                    palette.text_muted.to_color32(),
                                );

                                // Center stack: Top line (filename + primary metric), Middle (optional 4px P3 bar), Bottom (metadata)
                                let center_left = icon_box.right() + 12.0;
                                let center_right =
                                    (row_rect.right() - actions_w - 8.0).max(center_left + 40.0);
                                let center_w = (center_right - center_left).max(40.0);
                                let progress_frac = view.inline_progress_fraction();

                                let (metric_text, metric_active) = format_row_primary_metric(view);
                                let metric_font = egui::TextStyle::Monospace.resolve(ui.style());
                                let metric_color = if metric_active {
                                    palette.accent_link.to_color32()
                                } else {
                                    palette.text_muted.to_color32()
                                };
                                let metric_galley = ui.fonts(|f| {
                                    f.layout_no_wrap(metric_text.clone(), metric_font, metric_color)
                                });
                                let metric_w = metric_galley.size().x.min(center_w * 0.48);

                                let top_y = if progress_frac.is_some() {
                                    row_rect.top() + 10.0
                                } else {
                                    row_rect.top() + 14.0
                                };

                                // Filename (truncated cleanly)
                                let name_w = (center_w - metric_w - 12.0).max(24.0);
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

                                // Primary metric on right of top line
                                let metric_x = (center_right - metric_galley.size().x)
                                    .max(name_rect.right() + 6.0);
                                let metric_y = top_y + (name_h - metric_galley.size().y) * 0.5;
                                ui.painter().galley(
                                    egui::pos2(metric_x, metric_y),
                                    metric_galley,
                                    metric_color,
                                );

                                // Exact P3 4px horizontal progress bar ONLY when inline_progress_fraction() is Some
                                let meta_y = if let Some(frac) = progress_frac {
                                    let bar_h = 4.0_f32;
                                    let bar_y = top_y + name_h + 6.0;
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
                                    bar_y + bar_h + 5.0
                                } else {
                                    top_y + name_h + 6.0
                                };

                                // Bottom metadata line
                                let (meta_text, meta_color) = format_row_metadata(view, palette);
                                let meta_font = egui::TextStyle::Small.resolve(ui.style());
                                let mut meta_job = egui::text::LayoutJob::single_section(
                                    meta_text.clone(),
                                    egui::TextFormat {
                                        font_id: meta_font,
                                        color: meta_color,
                                        ..Default::default()
                                    },
                                );
                                meta_job.wrap = egui::text::TextWrapping {
                                    max_width: center_w,
                                    max_rows: 1,
                                    break_anywhere: true,
                                    overflow_character: Some('…'),
                                };
                                let meta_galley = ui.fonts(|f| f.layout_job(meta_job));
                                ui.painter().galley(
                                    egui::pos2(center_left, meta_y),
                                    meta_galley,
                                    meta_color,
                                );

                                // Right-aligned direct per-row quick actions (borderless at rest, >= 28x28 hit targets)
                                let btn_size = 28.0_f32;
                                let btn_y = row_rect.center().y - btn_size * 0.5;
                                let remove_rect = egui::Rect::from_min_size(
                                    egui::pos2(row_rect.right() - 12.0 - btn_size, btn_y),
                                    egui::vec2(btn_size, btn_size),
                                );
                                let primary_rect = egui::Rect::from_min_size(
                                    egui::pos2(remove_rect.left() - 4.0 - btn_size, btn_y),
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

                                let remove_lbl = format!("Remove {}", view.item.filename);
                                let remove_resp = paint_row_icon_button_at(
                                    ui,
                                    remove_rect,
                                    ui.id().with("row_remove"),
                                    &remove_lbl,
                                    true,
                                    palette,
                                    paint_close_glyph,
                                )
                                .on_hover_text("Remove");
                                if remove_resp.clicked() {
                                    actions.context_delete =
                                        Some((vec![id.clone()], RemoveMode::RemoveFromList));
                                }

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
                                            .add_enabled(
                                                !file_missing,
                                                egui::Button::new("Open File"),
                                            )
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

fn paint_brand_mark(ui: &mut egui::Ui, palette: &ThemePalette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::hover());
    let painter = ui.painter();
    let c = rect.center();
    // Brand emblem anchored directly in LinDM's icon palette (#0E162B navy, #FFFFFF badge, #F1892D arrow)
    let badge_bg = if ui.visuals().dark_mode {
        egui::Color32::from_rgb(0xFF, 0xFF, 0xFF)
    } else {
        egui::Color32::from_rgb(0x0E, 0x16, 0x2B)
    };
    let arrow_fg = if ui.visuals().dark_mode {
        egui::Color32::from_rgb(0x0E, 0x16, 0x2B)
    } else {
        egui::Color32::from_rgb(0xFF, 0xFF, 0xFF)
    };
    let accent = palette.accent_indicator.to_color32();
    painter.circle_filled(c, 10.0, badge_bg);
    let stem = egui::Stroke::new(2.0_f32, arrow_fg);
    painter.line_segment(
        [egui::pos2(c.x, c.y - 5.0), egui::pos2(c.x, c.y + 3.0)],
        stem,
    );
    painter.line_segment(
        [egui::pos2(c.x - 3.5, c.y - 0.5), egui::pos2(c.x, c.y + 3.5)],
        stem,
    );
    painter.line_segment(
        [egui::pos2(c.x + 3.5, c.y - 0.5), egui::pos2(c.x, c.y + 3.5)],
        stem,
    );
    painter.line_segment(
        [
            egui::pos2(c.x - 4.5, c.y + 6.0),
            egui::pos2(c.x + 4.5, c.y + 6.0),
        ],
        egui::Stroke::new(2.0_f32, accent),
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_icon_action_button(
    ui: &mut egui::Ui,
    id: egui::Id,
    size: f32,
    accessible_label: &str,
    active: bool,
    palette: &ThemePalette,
    paint_glyph: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
) -> egui::Response {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    paint_row_icon_button_at(
        ui,
        rect,
        id,
        accessible_label,
        true,
        palette,
        |painter, r, c| {
            let color = if active {
                palette.accent_link.to_color32()
            } else {
                c
            };
            paint_glyph(painter, r, color);
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn paint_row_icon_button_at(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    id: egui::Id,
    accessible_label: &str,
    enabled: bool,
    palette: &ThemePalette,
    paint_glyph: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let mut resp = ui.interact(rect, id, sense);
    if enabled {
        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, accessible_label)
    });
    let radius = egui::CornerRadius::same(6);
    if enabled && resp.is_pointer_button_down_on() {
        ui.painter()
            .rect_filled(rect, radius, palette.surface_active.to_color32());
    } else if enabled && resp.hovered() {
        ui.painter()
            .rect_filled(rect, radius, palette.surface_hover.to_color32());
    }
    paint_focus_ring(ui, &resp, radius);
    let color = if !enabled {
        palette.border_subtle.to_color32()
    } else if resp.hovered() {
        palette.text.to_color32()
    } else {
        palette.text_muted.to_color32()
    };
    paint_glyph(ui.painter(), rect.shrink(7.0), color);
    resp
}

fn paint_sidebar_glyph(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.4_f32, color);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(2),
        stroke,
        egui::StrokeKind::Inside,
    );
    let split_x = rect.left() + rect.width() * 0.36;
    painter.line_segment(
        [
            egui::pos2(split_x, rect.top()),
            egui::pos2(split_x, rect.bottom()),
        ],
        stroke,
    );
}

fn paint_sort_dir_glyph(
    painter: &egui::Painter,
    rect: egui::Rect,
    dir: SortDirection,
    color: egui::Color32,
) {
    let stroke = egui::Stroke::new(1.5_f32, color);
    let c = rect.center();
    painter.line_segment(
        [
            egui::pos2(c.x, rect.top() + 1.0),
            egui::pos2(c.x, rect.bottom() - 1.0),
        ],
        stroke,
    );
    match dir {
        SortDirection::Asc => {
            painter.line_segment(
                [
                    egui::pos2(c.x - 4.0, rect.top() + 5.0),
                    egui::pos2(c.x, rect.top() + 1.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + 4.0, rect.top() + 5.0),
                    egui::pos2(c.x, rect.top() + 1.0),
                ],
                stroke,
            );
        }
        SortDirection::Desc => {
            painter.line_segment(
                [
                    egui::pos2(c.x - 4.0, rect.bottom() - 5.0),
                    egui::pos2(c.x, rect.bottom() - 1.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + 4.0, rect.bottom() - 5.0),
                    egui::pos2(c.x, rect.bottom() - 1.0),
                ],
                stroke,
            );
        }
    }
}

fn paint_filter_glyph(
    painter: &egui::Painter,
    rect: egui::Rect,
    filter: QueueFilter,
    color: egui::Color32,
) {
    let stroke = egui::Stroke::new(1.4_f32, color);
    let c = rect.center();
    match filter {
        QueueFilter::All => {
            painter.line_segment(
                [
                    egui::pos2(c.x, rect.top() + 1.0),
                    egui::pos2(c.x, c.y + 2.5),
                ],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(c.x - 3.5, c.y - 0.5), egui::pos2(c.x, c.y + 3.0)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(c.x + 3.5, c.y - 0.5), egui::pos2(c.x, c.y + 3.0)],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(rect.left() + 1.0, rect.bottom() - 1.5),
                    egui::pos2(rect.right() - 1.0, rect.bottom() - 1.5),
                ],
                stroke,
            );
        }
        QueueFilter::Active => paint_play_glyph(painter, rect, color),
        QueueFilter::Paused => paint_pause_glyph(painter, rect, color),
        QueueFilter::Completed => {
            painter.line_segment(
                [
                    egui::pos2(rect.left() + 2.0, c.y),
                    egui::pos2(c.x - 1.0, rect.bottom() - 2.5),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - 1.0, rect.bottom() - 2.5),
                    egui::pos2(rect.right() - 1.5, rect.top() + 2.5),
                ],
                stroke,
            );
        }
        QueueFilter::Failed => {
            painter.circle_stroke(c, 5.5, stroke);
            painter.line_segment(
                [egui::pos2(c.x, c.y - 2.8), egui::pos2(c.x, c.y + 0.8)],
                stroke,
            );
            painter.circle_filled(egui::pos2(c.x, c.y + 3.0), 0.9, color);
        }
    }
}

fn paint_settings_glyph(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.4_f32, color);
    let c = rect.center();
    painter.circle_stroke(c, 2.5, stroke);
    painter.circle_stroke(c, 5.5, stroke);
}

fn paint_pause_glyph(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.8_f32, color);
    let x1 = rect.left() + rect.width() * 0.32;
    let x2 = rect.left() + rect.width() * 0.68;
    painter.line_segment(
        [
            egui::pos2(x1, rect.top() + 1.5),
            egui::pos2(x1, rect.bottom() - 1.5),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(x2, rect.top() + 1.5),
            egui::pos2(x2, rect.bottom() - 1.5),
        ],
        stroke,
    );
}

fn paint_play_glyph(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let pts = vec![
        egui::pos2(rect.left() + 3.0, rect.top() + 1.5),
        egui::pos2(rect.right() - 1.5, rect.center().y),
        egui::pos2(rect.left() + 3.0, rect.bottom() - 1.5),
    ];
    painter.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
}

fn paint_folder_glyph(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.4_f32, color);
    let body = egui::Rect::from_min_max(
        egui::pos2(rect.left(), rect.top() + 3.0),
        egui::pos2(rect.right(), rect.bottom() - 1.0),
    );
    painter.rect_stroke(
        body,
        egui::CornerRadius::same(2),
        stroke,
        egui::StrokeKind::Inside,
    );
    painter.line_segment(
        [
            egui::pos2(rect.left() + 1.0, rect.top() + 2.5),
            egui::pos2(rect.left() + rect.width() * 0.45, rect.top() + 2.5),
        ],
        stroke,
    );
}

fn paint_close_glyph(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.4_f32, color);
    let r = rect.shrink(1.5);
    painter.line_segment([r.left_top(), r.right_bottom()], stroke);
    painter.line_segment([r.right_top(), r.left_bottom()], stroke);
}

fn paint_file_type_glyph(
    painter: &egui::Painter,
    rect: egui::Rect,
    filename: &str,
    color: egui::Color32,
) {
    let ext = filename.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    let stroke = egui::Stroke::new(1.3_f32, color);
    let c = rect.center();
    if ext.eq_ignore_ascii_case("iso")
        || ext.eq_ignore_ascii_case("img")
        || ext.eq_ignore_ascii_case("dmg")
    {
        painter.circle_stroke(c, 6.0, stroke);
        painter.circle_stroke(c, 2.0, stroke);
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
        let box_rect = rect.shrink(1.0);
        painter.rect_stroke(
            box_rect,
            egui::CornerRadius::same(2),
            stroke,
            egui::StrokeKind::Inside,
        );
        painter.line_segment(
            [
                egui::pos2(box_rect.left(), box_rect.top() + 4.0),
                egui::pos2(box_rect.right(), box_rect.top() + 4.0),
            ],
            stroke,
        );
    } else {
        let doc = egui::Rect::from_center_size(c, egui::vec2(10.5, 13.0));
        painter.rect_stroke(
            doc,
            egui::CornerRadius::same(1),
            stroke,
            egui::StrokeKind::Inside,
        );
        painter.line_segment(
            [
                egui::pos2(doc.left() + 2.5, c.y - 2.0),
                egui::pos2(doc.right() - 2.5, c.y - 2.0),
            ],
            stroke,
        );
        painter.line_segment(
            [
                egui::pos2(doc.left() + 2.5, c.y + 2.0),
                egui::pos2(doc.right() - 3.5, c.y + 2.0),
            ],
            stroke,
        );
    }
}
