use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use lindm_client::{
    completion_dialog_subtitle, count_label, format_bandwidth, format_bytes, format_bytes_precise,
    format_eta_verbose, format_last_try, format_pairing_banner_label, format_properties_file_size,
    format_properties_status, format_remaining_time, format_speed, format_speed_precise,
    format_table_size, format_timestamp_local, is_pausable_status, last_try_timestamp,
    middle_truncate, segment_bar_slices, segment_fraction, DownloadItem, DownloadOptions,
    DownloadTableModel, DownloadView, PairingRequest, RemoveMode, SelectionSummary, SettingsTab,
    SortColumn, SortDirection, ABOUT_LINKS,
};
use lindm_core::config::{MAX_CONCURRENT_DOWNLOADS, MIN_CONCURRENT_DOWNLOADS};
use lindm_core::{
    validate_download_url, PersistedStatus, ProxyMode, Settings, SpawnMode, MAX_CONNECTIONS,
    MIN_CONNECTIONS,
};

use crate::state::{
    AddUrlModalState, ConnectionState, ProgressTab, ProgressUiState, PropertiesDraft,
    ProxyOverrideChoice, QueueCounts, QueueFilter, SelectionState, SettingsDraft, TableViewState,
    NARROW_RAIL_BREAKPOINT, PROGRESS_BODY_MARGIN, PROGRESS_FOOTER_PAD_Y, PROGRESS_IDENTITY_H,
    PROGRESS_MAIN_BAR_H, PROGRESS_SECTION_GAP_MAIN, PROGRESS_SECTION_GAP_SEGMENTS,
    PROGRESS_SEGMENTS_BAR_H, PROGRESS_SEGMENTS_CARD_H, PROGRESS_TRANSFER_CARD_H,
    RAIL_COMPACT_WIDTH, RAIL_EXPANDED_WIDTH, TRANSFER_ROW_HEIGHT,
};
use crate::theme::egui_theme::{
    add_about_link_row, add_destructive_button, add_primary_button, add_primary_button_enabled,
    add_primary_button_sized, add_segmented_theme_control, add_settings_tab_button,
    add_subtle_danger_button, add_toggle_switch, add_toolbar_button, animate_bool_motion,
    animate_value_motion, banner_frame, chrome_frame, dialog_callout_frame, dialog_notice_frame,
    disconnect_banner_frame, ghost_action_button, hint_text, is_reduced_motion, lerp_color,
    modal_width, paint_focus_ring, pill_frame, pref_group_frame, rail_frame, secondary_button,
    status_bar_frame, status_pill_colors, workspace_header_frame,
};
use crate::theme::{ThemePalette, ThemePreference};

pub const SETTINGS_MAX_WIDTH: f32 = 720.0;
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
    pub connection_state: ConnectionState,
    pub active_count: usize,
    pub aggregate_speed_bps: u64,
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
    pub open_folder: Option<PathBuf>,
    pub save_options: Option<(DownloadOptions, bool, &'static str)>,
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
    pub first_status_subtitle: String,
    pub summary: SelectionSummary,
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
    pub context_show_progress: Option<String>,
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
    let target_w = if compact {
        RAIL_COMPACT_WIDTH
    } else {
        RAIL_EXPANDED_WIDTH
    };
    let rail_w = animate_value_motion(ctx, egui::Id::new("nav_rail_width_anim"), target_w, 0.17);
    let render_compact = compact || rail_w < RAIL_COMPACT_WIDTH + 60.0;

    egui::SidePanel::left("nav_rail")
        .resizable(false)
        .exact_width(rail_w)
        .frame(rail_frame(palette))
        .show_separator_line(true)
        .show(ctx, |ui| {
            // Top brand row: single LinDM mark + wordmark + rail collapse toggle
            if render_compact {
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

            // Sole Primary CTA: + Add URL
            let add_w = ui.available_width();
            let add_label = if render_compact { "+" } else { "+ Add URL" };
            let add_resp =
                add_primary_button_sized(ui, true, add_label, egui::vec2(add_w, 30.0), palette)
                    .on_hover_text("Add download URL (Ctrl+N)");
            if render_compact {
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
                    render_compact,
                    palette,
                    |painter, rect, color| paint_filter_glyph(painter, rect, filter, color),
                );
                if resp.clicked() {
                    actions.select_filter = Some(filter);
                }
            }

            // Bottom-anchored Settings entry
            ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;

                let settings_resp = paint_rail_nav_item(
                    ui,
                    egui::Id::new("rail_settings"),
                    "Settings",
                    None,
                    state.show_settings,
                    render_compact,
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
        if let Some(n) = count.filter(|&n| n > 0) {
            resp.on_hover_text(format!("{label} ({n})"))
        } else {
            resp.on_hover_text(label)
        }
    } else {
        resp
    };

    let radius = egui::CornerRadius::same(6);
    let hover_t = animate_bool_motion(ui.ctx(), id.with("hover"), resp.hovered() && !active, 0.12);
    let pill_t = animate_bool_motion(ui.ctx(), id.with("active_pill"), active, 0.13);

    if resp.is_pointer_button_down_on() {
        ui.painter()
            .rect_filled(rect, radius, palette.surface_active.to_color32());
    } else if active {
        ui.painter()
            .rect_filled(rect, radius, palette.row_selected.to_color32());
    } else if hover_t > 0.0 {
        let fill = lerp_color(
            palette.chrome.to_color32(),
            palette.surface_hover.to_color32(),
            hover_t,
        );
        ui.painter().rect_filled(rect, radius, fill);
    }

    // Detached 3px x 16px vertical orange selection pill inset from the left edge (never bends around corners).
    if pill_t > 0.01 {
        let pill_h = 16.0 * (0.65 + 0.35 * pill_t);
        let pill_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 3.0, rect.center().y - pill_h * 0.5),
            egui::vec2(3.0, pill_h),
        );
        let pill_color = palette
            .accent_indicator
            .to_color32()
            .linear_multiply(pill_t);
        ui.painter()
            .rect_filled(pill_rect, egui::CornerRadius::same(2), pill_color);
    }

    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.shrink(1.0),
            radius,
            egui::Stroke::new(1.5_f32, palette.focus_ring.to_color32()),
            egui::StrokeKind::Inside,
        );
    }

    let fg = if active || resp.hovered() {
        palette.text.to_color32()
    } else {
        palette.text_muted.to_color32()
    };
    let icon_cx = if compact {
        rect.center().x
    } else {
        rect.left() + 20.0
    };
    let icon_rect =
        egui::Rect::from_center_size(egui::pos2(icon_cx, rect.center().y), egui::vec2(14.0, 14.0));
    paint_icon(ui.painter(), icon_rect, fg);

    if !compact {
        let mut right_limit = rect.right() - 8.0;
        // Omit redundant zero counts to keep the rail calm.
        if let Some(n) = count.filter(|&n| n > 0) {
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

        let label_left = rect.left() + 36.0;
        let label_w = (right_limit - label_left).max(0.0);
        let text_color = if active || resp.hovered() {
            palette.text.to_color32()
        } else {
            palette.text_muted.to_color32()
        };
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
        .show_separator_line(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    egui::RichText::new(state.active_filter.label())
                        .heading()
                        .strong()
                        .color(palette.text.to_color32()),
                );
                if state.visible_count > 0 {
                    pill_frame(palette.surface.to_color32()).show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(state.visible_count.to_string())
                                .monospace()
                                .small()
                                .color(palette.text_muted.to_color32()),
                        );
                    });
                }

                // Contextual Connecting indicator (vanishes once connected)
                if matches!(state.connection_state, ConnectionState::Connecting) {
                    pill_frame(palette.surface.to_color32()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (dot_rect, _) =
                                ui.allocate_exact_size(egui::vec2(7.0, 7.0), egui::Sense::hover());
                            ui.painter().circle_filled(
                                dot_rect.center(),
                                3.5,
                                palette.warning_text.to_color32(),
                            );
                            ui.label(
                                egui::RichText::new("Connecting...")
                                    .small()
                                    .color(palette.text_muted.to_color32()),
                            );
                        });
                    });
                }

                // Contextual Active Transfer Throughput pill (visible ONLY while transfers are active)
                if state.active_count > 0 || state.aggregate_speed_bps > 0 {
                    pill_frame(palette.surface.to_color32()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if state.aggregate_speed_bps > 0 {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "↓ {}",
                                        format_speed(state.aggregate_speed_bps)
                                    ))
                                    .monospace()
                                    .small()
                                    .strong()
                                    .color(palette.accent_link.to_color32()),
                                );
                            }
                            if state.active_count > 0 {
                                let label = if state.aggregate_speed_bps > 0 {
                                    format!("· {} active", state.active_count)
                                } else {
                                    format!("{} active", state.active_count)
                                };
                                ui.label(
                                    egui::RichText::new(label)
                                        .monospace()
                                        .small()
                                        .color(palette.text_muted.to_color32()),
                                );
                            }
                        });
                    });
                }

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

pub fn progress_window_determinate_fraction(view: &DownloadView) -> Option<f64> {
    if view.verifying {
        return None;
    }
    if view.item.total_bytes.is_none_or(|t| t == 0) {
        return None;
    }
    view.progress_fraction()
}

pub fn format_remove_single_subtitle(view: &DownloadView) -> String {
    let status = if view.verifying {
        "Verifying"
    } else {
        match view.item.status {
            PersistedStatus::Downloading => "Downloading",
            PersistedStatus::Queued => "Queued",
            PersistedStatus::Paused => "Paused",
            PersistedStatus::Completed => "Completed",
            PersistedStatus::Failed => "Failed",
        }
    };
    let size = format_row_size_slot(view);
    if size.is_empty() {
        status.to_string()
    } else {
        format!("{status} · {size}")
    }
}

pub fn remove_consequence_copy(
    mode: RemoveMode,
    total: usize,
    completed_total: usize,
    completed_present: usize,
    has_incomplete: bool,
) -> (&'static str, bool) {
    match mode {
        RemoveMode::RemoveFromList => {
            if !has_incomplete {
                let text = if total == 1 {
                    "Removes the entry from your download list. The downloaded file on disk will be kept."
                } else {
                    "Removes these entries from your download list. Downloaded files on disk will be kept."
                };
                (text, false)
            } else if completed_total == 0 {
                let text = if total == 1 {
                    "Stops any active transfer, deletes partial (.part) data, and removes the entry from your download list."
                } else {
                    "Stops any active transfers, deletes partial (.part) data, and removes these entries from your download list."
                };
                (text, true)
            } else {
                (
                    "Active or paused transfers will be stopped and partial (.part) data deleted. Completed files on disk will be kept.",
                    true,
                )
            }
        }
        RemoveMode::DeleteFileKeepHistory => {
            let text = if has_incomplete {
                "Permanent: deletes completed file(s) from disk while keeping history marked File missing. Active or paused downloads in this selection are not affected."
            } else if completed_present == 1 {
                "Permanent: deletes the completed file from disk. The history entry stays in the list marked File missing."
            } else {
                "Permanent: deletes the completed files from disk. History entries stay in the list marked File missing."
            };
            (text, true)
        }
        RemoveMode::RemoveAndDeleteFile => {
            let text = if has_incomplete {
                "Permanent: removes selected entries from your list and deletes completed file(s) from disk. Active or paused downloads will also be stopped and partial (.part) data deleted."
            } else if total == 1 {
                "Permanent: removes the entry from your list and deletes the completed file from disk."
            } else {
                "Permanent: removes these entries from your list and deletes the completed files from disk."
            };
            (text, true)
        }
    }
}

fn segment_active_color(is_dark: bool) -> egui::Color32 {
    if is_dark {
        egui::Color32::from_rgb(0x60, 0xA5, 0xFA)
    } else {
        egui::Color32::from_rgb(0x25, 0x63, 0xEB)
    }
}

fn render_progress_tab_button(
    ui: &mut egui::Ui,
    selected: bool,
    label: &str,
    palette: &ThemePalette,
) -> egui::Response {
    let text_color = if selected {
        palette.text.to_color32()
    } else {
        palette.text_muted.to_color32()
    };
    let fill = if selected {
        palette.surface_active.to_color32()
    } else {
        egui::Color32::TRANSPARENT
    };
    let mut text = egui::RichText::new(label).small().color(text_color);
    if selected {
        text = text.strong();
    }
    let btn = egui::Button::new(text)
        .fill(fill)
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(5))
        .min_size(egui::vec2(0.0, 26.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[allow(clippy::too_many_arguments)]
pub fn render_progress_contents(
    vp_ctx: &egui::Context,
    view: &DownloadView,
    ui_state: &mut ProgressUiState,
    global_settings: &Settings,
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

    let is_dark = vp_ctx.style().visuals.dark_mode;

    // Top Segmented Tab Strip: Download | Options | Connections
    egui::TopBottomPanel::top(egui::Id::new(("progress_tabs_header", id)))
        .frame(
            egui::Frame::NONE
                .fill(palette.chrome.to_color32())
                .inner_margin(egui::Margin::symmetric(PROGRESS_BODY_MARGIN, 8)),
        )
        .show_separator_line(true)
        .show(vp_ctx, |ui| {
            let seg_bg = if is_dark {
                palette.input_bg.to_color32()
            } else {
                palette.row_selected.to_color32()
            };
            egui::Frame::NONE
                .fill(seg_bg)
                .corner_radius(egui::CornerRadius::same(7))
                .inner_margin(egui::Margin::same(2))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        for tab in ProgressTab::ALL {
                            let selected = ui_state.active_tab == tab;
                            if render_progress_tab_button(ui, selected, tab.label(), palette)
                                .clicked()
                            {
                                ui_state.active_tab = tab;
                            }
                        }
                    });
                });
        });

    // Bottom Pinned Action Bar (Fluid Full Width)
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
            let is_completed = view.item.status == PersistedStatus::Completed;
            let toggle_label = if is_completed {
                "Completed"
            } else if is_active {
                "Pause"
            } else {
                "Resume"
            };
            if confirming_cancel {
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new("Cancel download and delete partial data?")
                            .color(palette.error.to_color32()),
                    );
                    ui.add_space(8.0);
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
                egui::Sides::new().show(
                    ui,
                    |ui| {
                        ui.label(
                            egui::RichText::new("Cancelling download...")
                                .color(palette.text_muted.to_color32()),
                        );
                    },
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let _ = ui.add_enabled(false, secondary_button(toggle_label));
                        let _ = ui.add_enabled(false, secondary_button("Close"));
                        let _ = add_subtle_danger_button(ui, false, "Cancel Download", palette);
                    },
                );
            } else {
                egui::Sides::new().show(
                    ui,
                    |ui| {
                        if add_subtle_danger_button(ui, true, "Cancel Download", palette)
                            .on_hover_text("Abort download and remove partial data")
                            .clicked()
                        {
                            vp_ctx.data_mut(|d| d.insert_temp(confirm_cancel_id, true));
                        }
                    },
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if add_primary_button_enabled(ui, !is_completed, toggle_label, palette)
                            .clicked()
                        {
                            if is_active {
                                actions.pause = true;
                            } else {
                                actions.resume = true;
                            }
                        }
                        if ui
                            .add(secondary_button("Close"))
                            .on_hover_text("Close this window without stopping the download")
                            .clicked()
                        {
                            actions.close = true;
                        }
                    },
                );
            }
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(palette.canvas.to_color32())
                .inner_margin(egui::Margin::symmetric(PROGRESS_BODY_MARGIN, 14)),
        )
        .show(vp_ctx, |ui| match ui_state.active_tab {
            ProgressTab::Download => {
                render_progress_download_tab(vp_ctx, ui, view, palette, is_dark, id, &mut actions);
            }
            ProgressTab::Options => {
                render_progress_options_tab(
                    ui,
                    view,
                    ui_state,
                    global_settings,
                    palette,
                    id,
                    &mut actions,
                );
            }
            ProgressTab::Connections => {
                render_progress_connections_tab(
                    ui,
                    view,
                    ui_state,
                    global_settings,
                    palette,
                    is_dark,
                    id,
                    &mut actions,
                );
            }
        });

    actions
}

#[allow(clippy::too_many_arguments)]
fn render_progress_download_tab(
    vp_ctx: &egui::Context,
    ui: &mut egui::Ui,
    view: &DownloadView,
    palette: &ThemePalette,
    is_dark: bool,
    id: &str,
    actions: &mut ProgressActions,
) {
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

    let avail_h = ui.available_height();
    let est_content_h = PROGRESS_IDENTITY_H
        + PROGRESS_SECTION_GAP_MAIN
        + PROGRESS_TRANSFER_CARD_H
        + PROGRESS_SECTION_GAP_SEGMENTS
        + PROGRESS_SEGMENTS_CARD_H;
    let top_center_pad = ((avail_h - est_content_h) * 0.5).max(0.0);

    egui::ScrollArea::vertical()
        .id_salt(("progress_download_scroll", id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if top_center_pad > 0.0 {
                ui.add_space(top_center_pad);
            }

            // 1. Download Identity & URL
            let (pill_bg, pill_fg, pill_text) =
                status_pill_colors(palette, is_dark, view.item.status, view.verifying);
            let row_w = ui.available_width();
            let pill_w = 96.0_f32;
            let title_w = (row_w - pill_w - 10.0).max(120.0);
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(title_w, 26.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let max_chars = ((title_w / 7.5).round() as usize).clamp(28, 140);
                        let display_name = middle_truncate(&view.item.filename, max_chars);
                        let resp = ui.add(
                            egui::Label::new(
                                egui::RichText::new(display_name)
                                    .size(16.0)
                                    .strong()
                                    .color(palette.text.to_color32()),
                            )
                            .truncate(),
                        );
                        resp.on_hover_text(&view.item.filename);
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    egui::Frame::NONE
                        .fill(pill_bg)
                        .corner_radius(egui::CornerRadius::same(12))
                        .inner_margin(egui::Margin::symmetric(9, 3))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(pill_text)
                                    .small()
                                    .strong()
                                    .color(pill_fg),
                            );
                        });
                });
            });

            if view.item.status == PersistedStatus::Failed {
                if let Some(err) = view.item.last_error.as_deref().filter(|s| !s.is_empty()) {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(err)
                                .small()
                                .color(palette.error.to_color32()),
                        )
                        .wrap(),
                    );
                }
            }

            ui.add_space(8.0);
            egui::Frame::NONE
                .fill(palette.surface.to_color32())
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    palette.border_subtle.to_color32(),
                ))
                .corner_radius(egui::CornerRadius::same(7))
                .inner_margin(egui::Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    let inner_w = ui.available_width();
                    let url_w = (inner_w - 36.0).max(100.0);
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(url_w, 28.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&view.item.url)
                                            .small()
                                            .color(palette.text_muted.to_color32()),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&view.item.url);
                            },
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let copy_a11y = if show_copied { "Copied" } else { "Copy URL" };
                            let copy_tip = if show_copied {
                                "URL copied"
                            } else {
                                "Copy download URL"
                            };
                            let btn = paint_icon_action_button(
                                ui,
                                egui::Id::new(("progress_copy_url_btn", id)),
                                28.0,
                                copy_a11y,
                                show_copied,
                                palette,
                                |painter, rect, color| {
                                    if show_copied {
                                        paint_check_glyph(
                                            painter,
                                            rect,
                                            palette.success.to_color32(),
                                        );
                                    } else {
                                        paint_copy_glyph(painter, rect, color);
                                    }
                                },
                            )
                            .on_hover_text(copy_tip);
                            if btn.clicked() {
                                actions.copied_url = Some(view.item.url.clone());
                                vp_ctx.data_mut(|d| d.insert_temp(copy_state_id, now + 2.0));
                                vp_ctx.request_repaint();
                            }
                        });
                    });
                });

            // 2. Primary Transfer Card (Modern Larger Overall Bar + 4-Column Metrics)
            ui.add_space(PROGRESS_SECTION_GAP_MAIN);
            let det_frac = progress_window_determinate_fraction(view);
            let transferred_text = match view.item.total_bytes.filter(|&t| t > 0) {
                Some(total) => format!(
                    "{} of {}",
                    format_bytes_precise(view.item.downloaded_bytes),
                    format_bytes_precise(total)
                ),
                None => format_bytes_precise(view.item.downloaded_bytes),
            };

            egui::Frame::NONE
                .fill(palette.surface.to_color32())
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    palette.border_subtle.to_color32(),
                ))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(16, 14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::Sides::new().show(
                        ui,
                        |ui| {
                            ui.label(
                                egui::RichText::new(&transferred_text)
                                    .monospace()
                                    .strong()
                                    .color(palette.text.to_color32()),
                            );
                        },
                        |ui| {
                            if let Some(frac) = det_frac {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{:.1}%",
                                        (frac * 100.0).clamp(0.0, 100.0)
                                    ))
                                    .monospace()
                                    .strong()
                                    .color(palette.text.to_color32()),
                                );
                            }
                        },
                    );

                    ui.add_space(8.0);
                    let bar_w = ui.available_width();
                    let (bar_rect, _) = ui.allocate_exact_size(
                        egui::vec2(bar_w, PROGRESS_MAIN_BAR_H),
                        egui::Sense::hover(),
                    );
                    let bar_radius = egui::CornerRadius::same(6);
                    ui.painter().rect_filled(
                        bar_rect,
                        bar_radius,
                        palette.progress_track.to_color32(),
                    );
                    let fill_color = match view.item.status {
                        PersistedStatus::Paused => palette.progress_paused.to_color32(),
                        PersistedStatus::Completed => palette.success.to_color32(),
                        _ => palette.accent_indicator.to_color32(),
                    };
                    if let Some(frac) = det_frac {
                        let fill_w = (bar_rect.width() * frac as f32).clamp(0.0, bar_rect.width());
                        if fill_w > 0.0 {
                            let fill_rect = egui::Rect::from_min_size(
                                bar_rect.min,
                                egui::vec2(fill_w, bar_rect.height()),
                            );
                            ui.painter().rect_filled(fill_rect, bar_radius, fill_color);
                        }
                    } else if is_pausable_status(view.item.status) || view.verifying {
                        let reduced = is_reduced_motion(vp_ctx);
                        let t = if reduced {
                            0.375_f32
                        } else {
                            (vp_ctx.input(|i| i.time) * 0.6).fract() as f32
                        };
                        let seg_w = bar_rect.width() * 0.25;
                        let x = bar_rect.left() + (bar_rect.width() - seg_w) * t;
                        let pulse_rect = egui::Rect::from_min_size(
                            egui::pos2(x, bar_rect.top()),
                            egui::vec2(seg_w, bar_rect.height()),
                        );
                        ui.painter().rect_filled(pulse_rect, bar_radius, fill_color);
                        if !reduced {
                            vp_ctx.request_repaint_after(Duration::from_millis(33));
                        }
                    }

                    ui.add_space(10.0);
                    let col_w = ((ui.available_width() - 36.0) * 0.25).max(70.0);
                    let speed_active =
                        view.item.status == PersistedStatus::Downloading && view.speed_bps > 0;
                    let speed_text = if speed_active {
                        format_speed_precise(view.speed_bps)
                    } else {
                        "-".to_string()
                    };
                    let speed_color = if speed_active {
                        palette.accent_link.to_color32()
                    } else {
                        palette.text.to_color32()
                    };
                    let eta_text = if view.item.status == PersistedStatus::Downloading {
                        match view.eta_seconds {
                            Some(secs) => format!("{} remaining", format_eta_verbose(Some(secs))),
                            None => "-".to_string(),
                        }
                    } else {
                        "-".to_string()
                    };
                    let resumable_text = if view.item.resumable { "Yes" } else { "No" };
                    let conn_text = format!("{} active", view.active_connections());

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        let cols = [
                            ("Speed", speed_text.as_str(), speed_color),
                            ("Remaining", eta_text.as_str(), palette.text.to_color32()),
                            ("Resumable", resumable_text, palette.text.to_color32()),
                            ("Connections", conn_text.as_str(), palette.text.to_color32()),
                        ];
                        for (label, value, val_color) in cols {
                            ui.allocate_ui_with_layout(
                                egui::vec2(col_w, 34.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.label(
                                        egui::RichText::new(label)
                                            .small()
                                            .color(palette.text_muted.to_color32()),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(value)
                                                .monospace()
                                                .strong()
                                                .color(val_color),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                        }
                    });
                });

            // 3. Directly Visible Unified Single-Line Segments Bar (No Details Expander)
            ui.add_space(PROGRESS_SECTION_GAP_SEGMENTS);
            let slices = segment_bar_slices(&view.item.segments, view.item.total_bytes);
            let (seg_title, seg_summary) = if slices.is_empty() {
                if view.item.total_bytes.filter(|&t| t > 0).is_none() {
                    (
                        "Segments: Single-stream".to_string(),
                        "Unknown total size (indeterminate)".to_string(),
                    )
                } else {
                    (
                        "Segments: 1".to_string(),
                        if view.item.resumable {
                            "Single-stream · Resumable".to_string()
                        } else {
                            "Single-stream".to_string()
                        },
                    )
                }
            } else {
                let done_cnt = slices.iter().filter(|s| s.completed).count();
                let summary = if view.item.status == PersistedStatus::Downloading {
                    format!(
                        "{} active · {done_cnt}/{} done",
                        view.active_connections(),
                        slices.len()
                    )
                } else if view.item.resumable {
                    format!("{done_cnt}/{} done · Resumable", slices.len())
                } else {
                    format!("{done_cnt}/{} done", slices.len())
                };
                (format!("Segments: {}", slices.len()), summary)
            };

            egui::Frame::NONE
                .fill(palette.surface.to_color32())
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    palette.border_subtle.to_color32(),
                ))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(16, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::Sides::new().show(
                        ui,
                        |ui| {
                            ui.label(
                                egui::RichText::new(&seg_title)
                                    .small()
                                    .strong()
                                    .monospace()
                                    .color(palette.text.to_color32()),
                            );
                        },
                        |ui| {
                            ui.label(
                                egui::RichText::new(&seg_summary)
                                    .small()
                                    .monospace()
                                    .color(palette.text_muted.to_color32()),
                            );
                        },
                    );
                    ui.add_space(6.0);
                    let strip_w = ui.available_width();
                    let (strip_rect, strip_resp) = ui.allocate_exact_size(
                        egui::vec2(strip_w, PROGRESS_SEGMENTS_BAR_H),
                        egui::Sense::hover(),
                    );
                    strip_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::ProgressIndicator,
                            true,
                            "Download segments bar",
                        )
                    });
                    let strip_radius = egui::CornerRadius::same(5);
                    ui.painter().rect_filled(
                        strip_rect,
                        strip_radius,
                        palette.progress_track.to_color32(),
                    );
                    let active_seg_color = segment_active_color(is_dark);
                    if slices.is_empty() {
                        if is_pausable_status(view.item.status) || view.verifying {
                            let band_w = (strip_rect.width() * 0.28)
                                .max(24.0)
                                .min(strip_rect.width());
                            let band_x = strip_rect.left() + (strip_rect.width() - band_w) * 0.5;
                            ui.painter().rect_filled(
                                egui::Rect::from_min_size(
                                    egui::pos2(band_x, strip_rect.top()),
                                    egui::vec2(band_w, strip_rect.height()),
                                ),
                                strip_radius,
                                active_seg_color.linear_multiply(0.65),
                            );
                        }
                    } else {
                        let divider_color = if is_dark {
                            palette.canvas.to_color32()
                        } else {
                            egui::Color32::WHITE
                        };
                        let total_slices = slices.len();
                        for (i, slice) in slices.into_iter().enumerate() {
                            let x0 =
                                strip_rect.left() + slice.start_frac as f32 * strip_rect.width();
                            let fill_w = slice.fill_frac as f32 * strip_rect.width();
                            let seg_color = if slice.completed {
                                palette.success.to_color32()
                            } else if view.item.status == PersistedStatus::Paused {
                                palette.progress_paused.to_color32()
                            } else {
                                active_seg_color
                            };
                            if fill_w > 0.0 {
                                let radius = egui::CornerRadius {
                                    nw: if i == 0 { 5 } else { 0 },
                                    sw: if i == 0 { 5 } else { 0 },
                                    ne: if i + 1 == total_slices
                                        && (slice.fill_frac - slice.span_frac).abs() < 1e-4
                                    {
                                        5
                                    } else {
                                        0
                                    },
                                    se: if i + 1 == total_slices
                                        && (slice.fill_frac - slice.span_frac).abs() < 1e-4
                                    {
                                        5
                                    } else {
                                        0
                                    },
                                };
                                ui.painter().rect_filled(
                                    egui::Rect::from_min_size(
                                        egui::pos2(x0, strip_rect.top()),
                                        egui::vec2(fill_w, strip_rect.height()),
                                    ),
                                    radius,
                                    seg_color,
                                );
                            }
                            if i > 0 {
                                ui.painter().line_segment(
                                    [
                                        egui::pos2(x0, strip_rect.top()),
                                        egui::pos2(x0, strip_rect.bottom()),
                                    ],
                                    egui::Stroke::new(1.2_f32, divider_color),
                                );
                            }
                        }
                    }
                    ui.painter().rect_stroke(
                        strip_rect,
                        strip_radius,
                        egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
                        egui::StrokeKind::Inside,
                    );
                });
        });
}

#[allow(clippy::too_many_arguments)]
fn render_progress_options_tab(
    ui: &mut egui::Ui,
    view: &DownloadView,
    ui_state: &mut ProgressUiState,
    global_settings: &Settings,
    palette: &ThemePalette,
    id: &str,
    actions: &mut ProgressActions,
) {
    egui::ScrollArea::vertical()
        .id_salt(("progress_options_scroll", id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // 1. Speed limit for this download
            pref_group_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new("Speed limit for this download")
                                .strong()
                                .color(palette.text.to_color32()),
                        );
                        let hint = if global_settings.general.bandwidth_limit_kbps > 0 {
                            format!(
                                "0 or off inherits global limit ({} KB/s). Applies live.",
                                global_settings.general.bandwidth_limit_kbps
                            )
                        } else {
                            "0 or off inherits global limit (Unlimited). Applies live.".to_string()
                        };
                        ui.label(
                            egui::RichText::new(hint)
                                .small()
                                .color(palette.text_muted.to_color32()),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new("KB/s")
                                .small()
                                .color(palette.text_muted.to_color32()),
                        );
                        let drag = ui.add_enabled(
                            ui_state.speed_limit_enabled,
                            egui::DragValue::new(&mut ui_state.speed_limit_kbps)
                                .range(0..=1_000_000)
                                .speed(32.0),
                        );
                        if drag.changed() {
                            ui_state.options_dirty = true;
                            ui_state.options_feedback = None;
                        }
                        if add_toggle_switch(
                            ui,
                            &mut ui_state.speed_limit_enabled,
                            "Enable speed limit",
                            true,
                            palette,
                        )
                        .changed()
                        {
                            if ui_state.speed_limit_enabled && ui_state.speed_limit_kbps == 0 {
                                ui_state.speed_limit_kbps = 512;
                            }
                            ui_state.options_dirty = true;
                            ui_state.options_feedback = None;
                        }
                    });
                });
            });

            ui.add_space(10.0);

            // 2. Proxy / SOCKS override
            pref_group_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new("Proxy override")
                                .strong()
                                .color(palette.text.to_color32()),
                        );
                        let note = if view.item.status == PersistedStatus::Downloading {
                            "Applies on next reconnect or resume."
                        } else {
                            "Applies when starting or resuming this download."
                        };
                        ui.label(
                            egui::RichText::new(note)
                                .small()
                                .color(palette.text_muted.to_color32()),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        egui::ComboBox::from_id_salt(("progress_proxy_mode", id))
                            .selected_text(ui_state.proxy_choice.label())
                            .show_ui(ui, |ui| {
                                for choice in ProxyOverrideChoice::ALL {
                                    if ui
                                        .selectable_value(
                                            &mut ui_state.proxy_choice,
                                            choice,
                                            choice.label(),
                                        )
                                        .changed()
                                    {
                                        ui_state.options_dirty = true;
                                        ui_state.options_feedback = None;
                                    }
                                }
                            });
                    });
                });

                let needs_addr = matches!(
                    ui_state.proxy_choice,
                    ProxyOverrideChoice::Http | ProxyOverrideChoice::Socks5
                );
                ui.add_space(8.0);
                pref_group_divider(ui, palette);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Host")
                            .small()
                            .color(palette.text_muted.to_color32()),
                    );
                    let host_w = (ui.available_width() - 120.0).max(120.0);
                    let host_resp = ui.add_enabled(
                        needs_addr,
                        egui::TextEdit::singleline(&mut ui_state.proxy_host)
                            .desired_width(host_w)
                            .hint_text(hint_text("127.0.0.1 or proxy.local", palette)),
                    );
                    if host_resp.changed() {
                        ui_state.options_dirty = true;
                        ui_state.options_feedback = None;
                    }
                    ui.label(
                        egui::RichText::new("Port")
                            .small()
                            .color(palette.text_muted.to_color32()),
                    );
                    let port_resp = ui.add_enabled(
                        needs_addr,
                        egui::DragValue::new(&mut ui_state.proxy_port).range(1..=65535),
                    );
                    if port_resp.changed() {
                        ui_state.options_dirty = true;
                        ui_state.options_feedback = None;
                    }
                });
            });

            ui.add_space(10.0);

            // 3. Save location & completion behavior
            pref_group_frame(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let dest_text = view.item.dest_path.to_string_lossy().into_owned();
                ui.horizontal(|ui| {
                    let text_w = (ui.available_width() - 110.0).max(120.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(text_w, 34.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.label(
                                egui::RichText::new("Save location")
                                    .strong()
                                    .color(palette.text.to_color32()),
                            );
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&dest_text)
                                        .small()
                                        .color(palette.text_muted.to_color32()),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&dest_text);
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(secondary_button("Open Folder")).clicked() {
                            actions.open_folder = Some(view.item.dest_path.clone());
                        }
                    });
                });

                ui.add_space(8.0);
                pref_group_divider(ui, palette);
                ui.add_space(8.0);
                if ui
                    .checkbox(
                        &mut ui_state.open_folder_on_complete,
                        "Open destination folder when download completes",
                    )
                    .changed()
                {
                    ui_state.options_dirty = true;
                    ui_state.options_feedback = None;
                }
            });

            ui.add_space(12.0);
            let options_feedback = ui_state.options_feedback.clone();
            egui::Sides::new().show(
                ui,
                |ui| {
                    if let Some((ref msg, is_err)) = options_feedback {
                        let color = if is_err {
                            palette.error.to_color32()
                        } else {
                            palette.success.to_color32()
                        };
                        ui.label(egui::RichText::new(msg).small().color(color));
                    }
                },
                |ui| {
                    if add_primary_button_enabled(
                        ui,
                        !ui_state.saving_options,
                        "Apply Options",
                        palette,
                    )
                    .clicked()
                    {
                        match ui_state.build_options_from_options_tab(&view.item.options) {
                            Ok(next_opts) => {
                                let proxy_changed_active = next_opts.proxy
                                    != view.item.options.proxy
                                    && view.item.status == PersistedStatus::Downloading;
                                let msg = if proxy_changed_active {
                                    "Saved. Proxy change applies on next resume."
                                } else {
                                    "Options saved."
                                };
                                actions.save_options = Some((next_opts, false, msg));
                            }
                            Err(err) => {
                                ui_state.options_feedback = Some((err, true));
                            }
                        }
                    }
                },
            );
        });
}

#[allow(clippy::too_many_arguments)]
fn render_progress_connections_tab(
    ui: &mut egui::Ui,
    view: &DownloadView,
    ui_state: &mut ProgressUiState,
    global_settings: &Settings,
    palette: &ThemePalette,
    is_dark: bool,
    id: &str,
    actions: &mut ProgressActions,
) {
    // 1. Max Connections Override Bar
    pref_group_frame(palette).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("Max connections")
                        .strong()
                        .color(palette.text.to_color32()),
                );
                let glob_lbl = format!(
                    "Use global default ({})",
                    global_settings.general.max_connections
                );
                if ui
                    .checkbox(&mut ui_state.use_global_connections, glob_lbl)
                    .changed()
                {
                    ui_state.connections_dirty = true;
                    ui_state.connections_feedback = None;
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if add_primary_button_enabled(ui, !ui_state.saving_options, "Apply", palette)
                    .clicked()
                {
                    match ui_state.build_options_from_connections_tab(&view.item.options) {
                        Ok(next_opts) => {
                            let msg = if view.item.status == PersistedStatus::Downloading {
                                "Connection limit updated live."
                            } else {
                                "Connection limit saved."
                            };
                            actions.save_options = Some((next_opts, true, msg));
                        }
                        Err(err) => {
                            ui_state.connections_feedback = Some((err, true));
                        }
                    }
                }
                let drag = ui.add_enabled(
                    !ui_state.use_global_connections,
                    egui::DragValue::new(&mut ui_state.max_connections)
                        .range(MIN_CONNECTIONS..=MAX_CONNECTIONS),
                );
                if drag.changed() {
                    ui_state.connections_dirty = true;
                    ui_state.connections_feedback = None;
                }
            });
        });
    });

    if let Some((ref msg, is_err)) = ui_state.connections_feedback {
        ui.add_space(6.0);
        let color = if is_err {
            palette.error.to_color32()
        } else {
            palette.success.to_color32()
        };
        ui.label(egui::RichText::new(msg).small().color(color));
    }

    if let Some(cap) = view.item.adaptive_concurrency_cap {
        ui.add_space(8.0);
        egui::Frame::NONE
            .fill(palette.info_bg.to_color32())
            .stroke(egui::Stroke::new(
                1.0_f32,
                palette.warning_text.to_color32(),
            ))
            .corner_radius(egui::CornerRadius::same(7))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    egui::RichText::new(format!(
                        "Adaptive limit active: mirror rate-limited concurrency to {cap} connections."
                    ))
                    .small()
                    .color(palette.warning_text.to_color32()),
                );
            });
    }

    ui.add_space(10.0);

    // 2. Live Per-Connection Breakdown Table (Expands to Fill Available Height)
    let mut sorted_segs = view.item.segments.clone();
    sorted_segs.sort_by_key(|s| (s.start_byte, s.segment_id));

    egui::Frame::NONE
        .fill(palette.surface.to_color32())
        .stroke(egui::Stroke::new(
            1.0_f32,
            palette.border_subtle.to_color32(),
        ))
        .corner_radius(egui::CornerRadius::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Column Header Strip
            egui::Frame::NONE
                .fill(palette.table_header.to_color32())
                .inner_margin(egui::Margin::symmetric(12, 7))
                .show(ui, |ui| {
                    let w = ui.available_width();
                    let bar_w = (w - 396.0).max(60.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let hdr = |ui: &mut egui::Ui, label: &str, width: f32| {
                            ui.add_sized(
                                [width, 16.0],
                                egui::Label::new(
                                    egui::RichText::new(label)
                                        .small()
                                        .strong()
                                        .color(palette.text_muted.to_color32()),
                                ),
                            );
                        };
                        hdr(ui, "Conn", 56.0);
                        hdr(ui, "Byte Range", 122.0);
                        hdr(ui, "Progress", bar_w);
                        hdr(ui, "Downloaded", 104.0);
                        hdr(ui, "Speed", 76.0);
                        hdr(ui, "Status", 54.0);
                    });
                });

            let list_h = ui.available_height().max(96.0);
            egui::ScrollArea::vertical()
                .id_salt(("progress_conns_scroll", id))
                .max_height(list_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if sorted_segs.is_empty() {
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.add_space(12.0);
                            ui.label(
                                egui::RichText::new(
                                    "Single-stream transfer (no parallel segments).",
                                )
                                .small()
                                .color(palette.text_muted.to_color32()),
                            );
                        });
                        return;
                    }
                    let active_seg_color = segment_active_color(is_dark);
                    for seg in &sorted_segs {
                        let span = seg.end_byte.saturating_sub(seg.start_byte);
                        let done = seg.written_byte.saturating_sub(seg.start_byte);
                        let frac = if span > 0 {
                            segment_fraction(seg) as f32
                        } else if seg.completed {
                            1.0
                        } else {
                            0.0
                        };
                        let range_str = if span > 0 {
                            format!(
                                "{} - {}",
                                format_bytes(seg.start_byte),
                                format_bytes(seg.end_byte)
                            )
                        } else {
                            "Stream".to_string()
                        };
                        let dl_str = if span > 0 {
                            format!("{} / {}", format_bytes(done), format_bytes(span))
                        } else {
                            format_bytes(done)
                        };
                        let seg_speed = view
                            .segment_speeds
                            .get(&seg.segment_id)
                            .copied()
                            .unwrap_or(0);
                        let speed_str = if view.item.status == PersistedStatus::Downloading
                            && !seg.completed
                            && seg_speed > 0
                        {
                            format_speed(seg_speed)
                        } else {
                            "-".to_string()
                        };
                        let status_str = if seg.completed {
                            "Done"
                        } else {
                            match view.item.status {
                                PersistedStatus::Downloading => {
                                    if done > 0 || seg_speed > 0 {
                                        "Active"
                                    } else {
                                        "Waiting"
                                    }
                                }
                                PersistedStatus::Queued => "Queued",
                                PersistedStatus::Paused => "Paused",
                                PersistedStatus::Failed => "Failed",
                                PersistedStatus::Completed => "Done",
                            }
                        };

                        egui::Frame::NONE
                            .inner_margin(egui::Margin::symmetric(12, 6))
                            .show(ui, |ui| {
                                let w = ui.available_width();
                                let bar_w = (w - 396.0).max(60.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    ui.add_sized(
                                        [56.0, 18.0],
                                        egui::Label::new(
                                            egui::RichText::new(format!(
                                                "Conn #{}",
                                                seg.segment_id + 1
                                            ))
                                            .small()
                                            .monospace()
                                            .color(palette.text.to_color32()),
                                        )
                                        .truncate(),
                                    );
                                    ui.add_sized(
                                        [122.0, 18.0],
                                        egui::Label::new(
                                            egui::RichText::new(range_str)
                                                .small()
                                                .monospace()
                                                .color(palette.text_muted.to_color32()),
                                        )
                                        .truncate(),
                                    );
                                    let (b_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(bar_w, 6.0),
                                        egui::Sense::hover(),
                                    );
                                    let r = egui::CornerRadius::same(3);
                                    ui.painter().rect_filled(
                                        b_rect,
                                        r,
                                        palette.progress_track.to_color32(),
                                    );
                                    let fill_w = (b_rect.width() * frac).clamp(0.0, b_rect.width());
                                    if fill_w > 0.0 {
                                        let col = if seg.completed {
                                            palette.success.to_color32()
                                        } else {
                                            active_seg_color
                                        };
                                        ui.painter().rect_filled(
                                            egui::Rect::from_min_size(
                                                b_rect.min,
                                                egui::vec2(fill_w, b_rect.height()),
                                            ),
                                            r,
                                            col,
                                        );
                                    }
                                    ui.add_sized(
                                        [104.0, 18.0],
                                        egui::Label::new(
                                            egui::RichText::new(dl_str)
                                                .small()
                                                .monospace()
                                                .color(palette.text.to_color32()),
                                        )
                                        .truncate(),
                                    );
                                    ui.add_sized(
                                        [76.0, 18.0],
                                        egui::Label::new(
                                            egui::RichText::new(speed_str)
                                                .small()
                                                .monospace()
                                                .color(palette.text_muted.to_color32()),
                                        )
                                        .truncate(),
                                    );
                                    ui.add_sized(
                                        [54.0, 18.0],
                                        egui::Label::new(
                                            egui::RichText::new(status_str)
                                                .small()
                                                .color(palette.text.to_color32()),
                                        )
                                        .truncate(),
                                    );
                                });
                            });
                    }
                });
        });
}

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
                                        ui.label(
                                            egui::RichText::new("Unsaved changes")
                                                .color(palette.text_muted.to_color32()),
                                        );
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

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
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

/// Contextual Disconnected warning banner with Retry action (hidden unless disconnected).
pub fn render_disconnected_banner(
    ctx: &egui::Context,
    connection_state: &ConnectionState,
    palette: &ThemePalette,
) -> bool {
    let ConnectionState::Disconnected(reason) = connection_state else {
        return false;
    };
    let mut retry_clicked = false;
    egui::TopBottomPanel::top("disconnected_banner")
        .frame(disconnect_banner_frame(ctx.style().visuals.dark_mode))
        .show_separator_line(true)
        .show(ctx, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(secondary_button("Retry"))
                    .on_hover_text("Reconnect to LinDM background service")
                    .clicked()
                {
                    retry_clicked = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(7.0, 7.0), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(dot_rect.center(), 3.5, palette.error.to_color32());
                    let msg = if reason.is_empty() {
                        "Disconnected from LinDM service".to_string()
                    } else {
                        format!("Disconnected: {reason}")
                    };
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&msg).color(palette.error.to_color32()),
                        )
                        .truncate(),
                    )
                    .on_hover_text(msg);
                });
            });
        });
    retry_clicked
}

/// Contextual transient status toast (renders nothing when idle & healthy).
pub fn render_contextual_status_toast(
    ctx: &egui::Context,
    status_text: &str,
    palette: &ThemePalette,
) {
    if status_text.is_empty() {
        return;
    }
    egui::TopBottomPanel::bottom("contextual_toast")
        .frame(status_bar_frame(palette))
        .show_separator_line(true)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(status_text).color(palette.text_muted.to_color32()),
                    )
                    .truncate(),
                )
                .on_hover_text(status_text);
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

fn extract_url_host(raw_url: &str) -> Option<&str> {
    let rest = raw_url
        .split_once("://")
        .map_or(raw_url, |(_, after)| after);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if host_port.starts_with('[') {
        host_port
            .split_once(']')
            .map(|(h, _)| h.trim_start_matches('['))
            .unwrap_or(host_port)
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    let trimmed = host.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn format_row_size_slot(view: &DownloadView) -> String {
    match view.item.status {
        PersistedStatus::Completed => format_table_size(view),
        _ => match view.item.total_bytes {
            Some(total) if total > 0 => format!(
                "{} / {}",
                format_bytes(view.item.downloaded_bytes),
                format_bytes(total)
            ),
            _ if view.item.downloaded_bytes > 0 => format_bytes(view.item.downloaded_bytes),
            _ => format_table_size(view),
        },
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
    let date = format_short_date(last_try_timestamp(&view.item));
    if date.is_empty() {
        ("-".to_string(), false)
    } else {
        (date, false)
    }
}

fn format_row_metadata(view: &DownloadView, palette: &ThemePalette) -> (String, egui::Color32) {
    let host_suffix = extract_url_host(&view.item.url)
        .map(|h| format!(" · {h}"))
        .unwrap_or_default();
    if view.verifying {
        return (
            format!("Verifying...{host_suffix}"),
            palette.text_muted.to_color32(),
        );
    }
    match view.item.status {
        PersistedStatus::Downloading => match (view.item.total_bytes, view.progress_fraction()) {
            (Some(total), Some(frac)) if total > 0 => (
                format!(
                    "Downloading · {:.1}%{host_suffix}",
                    (frac * 100.0).clamp(0.0, 100.0)
                ),
                palette.text_muted.to_color32(),
            ),
            _ => (
                format!("Downloading{host_suffix}"),
                palette.text_muted.to_color32(),
            ),
        },
        PersistedStatus::Paused => match (view.item.total_bytes, view.progress_fraction()) {
            (Some(total), Some(frac)) if total > 0 => (
                format!(
                    "Paused · {:.0}%{host_suffix}",
                    (frac * 100.0).clamp(0.0, 100.0)
                ),
                palette.text_muted.to_color32(),
            ),
            _ => (
                format!("Paused{host_suffix}"),
                palette.text_muted.to_color32(),
            ),
        },
        PersistedStatus::Queued => (
            format!("Queued{host_suffix}"),
            palette.text_muted.to_color32(),
        ),
        PersistedStatus::Completed if view.item.file_missing => (
            format!("File missing{host_suffix}"),
            palette.warning_text.to_color32(),
        ),
        PersistedStatus::Completed => (
            format!("Complete{host_suffix}"),
            palette.success.to_color32(),
        ),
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
                format!("Failed{host_suffix}")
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
                            "Add a link from the sidebar or paste a URL from your clipboard."
                                .to_string(),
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

                // Restrained, balanced centered Empty State (no competing orange primary CTA)
                let avail_h = ui.available_height();
                let est_content_h = match cta_kind {
                    EmptyCtaKind::AddUrl => 190.0,
                    EmptyCtaKind::ClearSearch | EmptyCtaKind::ResetFilter => 150.0,
                    EmptyCtaKind::None => 115.0,
                };
                let top_pad = ((avail_h - est_content_h) * 0.44).max(24.0);
                let block_w = (ui.available_width() - 48.0).clamp(240.0, 440.0);
                ui.vertical_centered(|ui| {
                    ui.add_space(top_pad);
                    ui.set_max_width(block_w);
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
                            ui.add_space(12.0);
                            // Verified keyboard shortcuts (Ctrl+N and Ctrl+V)
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let hint_row_w = 240.0;
                                let pad = ((ui.available_width() - hint_row_w) * 0.5).max(0.0);
                                ui.add_space(pad);
                                paint_keycap(ui, "Ctrl+N", palette);
                                ui.label(
                                    egui::RichText::new("Add URL")
                                        .small()
                                        .color(palette.text_muted.to_color32()),
                                );
                                ui.label(
                                    egui::RichText::new("·")
                                        .small()
                                        .color(palette.text_muted.to_color32()),
                                );
                                paint_keycap(ui, "Ctrl+V", palette);
                                ui.label(
                                    egui::RichText::new("Paste link")
                                        .small()
                                        .color(palette.text_muted.to_color32()),
                                );
                            });
                            ui.add_space(14.0);
                            if ui
                                .add(ghost_action_button("Add download URL...", palette))
                                .on_hover_text("Add download URL (Ctrl+N)")
                                .clicked()
                            {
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

                                // Left lighter file-type tonal icon box (28x28)
                                let icon_box = egui::Rect::from_min_size(
                                    egui::pos2(row_rect.left() + 18.0, row_rect.center().y - 14.0),
                                    egui::vec2(28.0, 28.0),
                                );
                                let icon_bg = if ui.visuals().dark_mode {
                                    palette.surface.to_color32()
                                } else {
                                    palette.surface_hover.to_color32()
                                };
                                ui.painter().rect_filled(
                                    icon_box,
                                    egui::CornerRadius::same(6),
                                    icon_bg,
                                );
                                paint_file_type_glyph(
                                    ui.painter(),
                                    icon_box.shrink(6.0),
                                    &view.item.filename,
                                    if is_selected {
                                        palette.text.to_color32()
                                    } else {
                                        palette.text_muted.to_color32()
                                    },
                                );

                                // Fixed 3-tier slot geometry (ZERO vertical or horizontal jumping across states)
                                let center_left = icon_box.right() + 12.0;
                                let center_right =
                                    (row_rect.right() - actions_w - 10.0).max(center_left + 40.0);
                                let center_w = (center_right - center_left).max(40.0);
                                let progress_frac = view.inline_progress_fraction();

                                // Tier 1 (fixed Y): Filename (left) | Downloaded/Total size (right, tabular)
                                let top_y = row_rect.top() + 14.0;
                                let size_text = format_row_size_slot(view);
                                let size_font = egui::TextStyle::Monospace.resolve(ui.style());
                                let size_color = palette.text_muted.to_color32();
                                let size_galley = ui
                                    .fonts(|f| f.layout_no_wrap(size_text, size_font, size_color));
                                let size_w = size_galley.size().x.min(center_w * 0.44);

                                let name_w = (center_w - size_w - 12.0).max(24.0);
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

                                let size_x = (center_right - size_galley.size().x)
                                    .max(name_rect.right() + 6.0);
                                let size_y = top_y + (name_h - size_galley.size().y) * 0.5;
                                ui.painter().galley(
                                    egui::pos2(size_x, size_y),
                                    size_galley,
                                    size_color,
                                );

                                // Tier 2 (fixed Y): Slim 4px P3 progress track ONLY when inline_progress_fraction() is Some
                                let bar_y = row_rect.top() + 42.0;
                                if let Some(frac) = progress_frac {
                                    let animated_frac = animate_value_motion(
                                        ctx,
                                        ui.id().with("row_progress_fill"),
                                        frac as f32,
                                        0.13,
                                    );
                                    let bar_h = 4.0_f32;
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
                                        let fill_w = (bar_rect.width() * animated_frac)
                                            .clamp(0.0, bar_rect.width());
                                        if fill_w > 0.5 {
                                            let fill_rect = egui::Rect::from_min_size(
                                                bar_rect.min,
                                                egui::vec2(fill_w, bar_rect.height()),
                                            );
                                            ui.painter().rect_filled(fill_rect, radius, fill_color);
                                        }
                                    }
                                }

                                // Tier 3 (fixed Y): Status + source host (left) | Active speed & ETA or date (right, tabular)
                                let meta_y = row_rect.top() + 56.0;
                                let (metric_text, metric_active) = format_row_primary_metric(view);
                                let metric_font = egui::TextStyle::Monospace.resolve(ui.style());
                                let metric_color = if metric_active {
                                    palette.accent_link.to_color32()
                                } else {
                                    palette.text_muted.to_color32()
                                };
                                let metric_galley = ui.fonts(|f| {
                                    f.layout_no_wrap(metric_text, metric_font, metric_color)
                                });
                                let metric_w = metric_galley.size().x.min(center_w * 0.44);

                                let (meta_text, meta_color) = format_row_metadata(view, palette);
                                let meta_font = egui::TextStyle::Small.resolve(ui.style());
                                let meta_w = (center_w - metric_w - 12.0).max(24.0);
                                let mut meta_job = egui::text::LayoutJob::single_section(
                                    meta_text.clone(),
                                    egui::TextFormat {
                                        font_id: meta_font,
                                        color: meta_color,
                                        ..Default::default()
                                    },
                                );
                                meta_job.wrap = egui::text::TextWrapping {
                                    max_width: meta_w,
                                    max_rows: 1,
                                    break_anywhere: true,
                                    overflow_character: Some('…'),
                                };
                                let meta_galley = ui.fonts(|f| f.layout_job(meta_job));
                                let meta_h = meta_galley.size().y;
                                ui.painter().galley(
                                    egui::pos2(center_left, meta_y),
                                    meta_galley,
                                    meta_color,
                                );

                                let metric_x = (center_right - metric_galley.size().x)
                                    .max(center_left + meta_w + 6.0);
                                let metric_y = meta_y + (meta_h - metric_galley.size().y) * 0.5;
                                ui.painter().galley(
                                    egui::pos2(metric_x, metric_y),
                                    metric_galley,
                                    metric_color,
                                );

                                // Right-aligned consistent actions: Primary contextual action + Overflow menu
                                let btn_size = 28.0_f32;
                                let btn_y = row_rect.center().y - btn_size * 0.5;
                                let more_rect = egui::Rect::from_min_size(
                                    egui::pos2(row_rect.right() - 14.0 - btn_size, btn_y),
                                    egui::vec2(btn_size, btn_size),
                                );
                                let primary_rect = egui::Rect::from_min_size(
                                    egui::pos2(more_rect.left() - 4.0 - btn_size, btn_y),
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

                                let more_lbl = format!("More actions {}", view.item.filename);
                                let more_popup_id = ui.make_persistent_id(("row_more_menu", id));
                                let more_resp = paint_row_icon_button_at(
                                    ui,
                                    more_rect,
                                    ui.id().with("row_more"),
                                    &more_lbl,
                                    true,
                                    palette,
                                    paint_more_glyph,
                                )
                                .on_hover_text("More actions");
                                if more_resp.clicked() {
                                    ui.memory_mut(|m| m.toggle_popup(more_popup_id));
                                }
                                egui::popup_below_widget(
                                    ui,
                                    more_popup_id,
                                    &more_resp,
                                    egui::PopupCloseBehavior::CloseOnClick,
                                    |ui| {
                                        ui.set_min_width(180.0);
                                        render_row_menu_items(
                                            ui,
                                            id,
                                            view,
                                            is_selected,
                                            selection,
                                            visible_ids,
                                            model,
                                            &mut actions,
                                        );
                                    },
                                );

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
                                    render_row_menu_items(
                                        ui,
                                        id,
                                        view,
                                        is_selected,
                                        selection,
                                        visible_ids,
                                        model,
                                        &mut actions,
                                    );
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

fn paint_more_glyph(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let cy = rect.center().y;
    let cx = rect.center().x;
    for dx in [-4.5_f32, 0.0, 4.5] {
        painter.circle_filled(egui::pos2(cx + dx, cy), 1.4, color);
    }
}

fn paint_copy_glyph(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.3_f32, color);
    let back = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 1.0, rect.top() + 1.0),
        egui::pos2(rect.right() - 4.0, rect.bottom() - 4.0),
    );
    let front = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 4.0, rect.top() + 4.0),
        egui::pos2(rect.right() - 1.0, rect.bottom() - 1.0),
    );
    painter.rect_stroke(
        back,
        egui::CornerRadius::same(1),
        stroke,
        egui::StrokeKind::Inside,
    );
    painter.rect_stroke(
        front,
        egui::CornerRadius::same(1),
        stroke,
        egui::StrokeKind::Inside,
    );
}

fn paint_check_glyph(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.7_f32, color);
    let mid = egui::pos2(rect.left() + rect.width() * 0.40, rect.bottom() - 2.0);
    painter.line_segment(
        [egui::pos2(rect.left() + 1.5, rect.center().y), mid],
        stroke,
    );
    painter.line_segment(
        [mid, egui::pos2(rect.right() - 1.5, rect.top() + 2.0)],
        stroke,
    );
}

fn paint_keycap(ui: &mut egui::Ui, label: &str, palette: &ThemePalette) {
    egui::Frame::NONE
        .fill(palette.surface.to_color32())
        .stroke(egui::Stroke::new(
            1.0_f32,
            palette.border_subtle.to_color32(),
        ))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(label)
                    .monospace()
                    .small()
                    .strong()
                    .color(palette.text.to_color32()),
            );
        });
}

#[allow(clippy::too_many_arguments)]
fn render_row_menu_items(
    ui: &mut egui::Ui,
    id: &str,
    view: &DownloadView,
    is_selected: bool,
    selection: &SelectionState,
    visible_ids: &[String],
    model: &DownloadTableModel,
    actions: &mut DownloadsTableActions,
) {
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
    if single_row
        && status != PersistedStatus::Completed
        && ui.button("Show Progress Window").clicked()
    {
        actions.context_show_progress = Some(id.to_string());
        ui.close_menu();
    }
    if menu_summary.pausable > 0 && ui.button("Pause").clicked() {
        actions.context_pause = Some(vec![id.to_string()]);
        ui.close_menu();
    }
    if menu_summary.resumable > 0 && ui.button("Resume").clicked() {
        actions.context_resume = Some(vec![id.to_string()]);
        ui.close_menu();
    }
    if single_row
        && status == PersistedStatus::Completed
        && ui
            .add_enabled(!file_missing, egui::Button::new("Open File"))
            .on_disabled_hover_text("Downloaded file is no longer on disk")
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
    if menu_summary.single_redownloadable && ui.button("Redownload").clicked() {
        actions.context_redownload = Some(id.to_string());
        ui.close_menu();
    }
    if single_row && ui.button("Properties").clicked() {
        actions.context_properties = Some(id.to_string());
        ui.close_menu();
    }
    ui.separator();
    if ui.button("Remove from list").clicked() {
        actions.context_delete = Some((vec![id.to_string()], RemoveMode::RemoveFromList));
        ui.close_menu();
    }
    if menu_summary.completed_present > 0 {
        if ui.button("Delete file (keep in history)").clicked() {
            actions.context_delete =
                Some((vec![id.to_string()], RemoveMode::DeleteFileKeepHistory));
            ui.close_menu();
        }
        if ui.button("Remove from list & delete file").clicked() {
            actions.context_delete = Some((vec![id.to_string()], RemoveMode::RemoveAndDeleteFile));
            ui.close_menu();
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
    let stroke = egui::Stroke::new(1.4_f32, color);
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
    } else if ext.eq_ignore_ascii_case("mp4")
        || ext.eq_ignore_ascii_case("mkv")
        || ext.eq_ignore_ascii_case("webm")
        || ext.eq_ignore_ascii_case("mov")
        || ext.eq_ignore_ascii_case("avi")
    {
        let frame = rect.shrink(1.0);
        painter.rect_stroke(
            frame,
            egui::CornerRadius::same(2),
            stroke,
            egui::StrokeKind::Inside,
        );
        let pts = vec![
            egui::pos2(c.x - 2.0, c.y - 3.0),
            egui::pos2(c.x + 3.0, c.y),
            egui::pos2(c.x - 2.0, c.y + 3.0),
        ];
        painter.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
    } else if ext.eq_ignore_ascii_case("mp3")
        || ext.eq_ignore_ascii_case("flac")
        || ext.eq_ignore_ascii_case("wav")
        || ext.eq_ignore_ascii_case("ogg")
        || ext.eq_ignore_ascii_case("m4a")
    {
        painter.circle_stroke(egui::pos2(c.x - 2.5, c.y + 3.0), 2.2, stroke);
        painter.line_segment(
            [
                egui::pos2(c.x - 0.3, c.y + 3.0),
                egui::pos2(c.x - 0.3, c.y - 4.5),
            ],
            stroke,
        );
        painter.line_segment(
            [
                egui::pos2(c.x - 0.3, c.y - 4.5),
                egui::pos2(c.x + 4.0, c.y - 3.2),
            ],
            stroke,
        );
    } else if ext.eq_ignore_ascii_case("png")
        || ext.eq_ignore_ascii_case("jpg")
        || ext.eq_ignore_ascii_case("jpeg")
        || ext.eq_ignore_ascii_case("webp")
        || ext.eq_ignore_ascii_case("svg")
        || ext.eq_ignore_ascii_case("gif")
    {
        let frame = rect.shrink(1.0);
        painter.rect_stroke(
            frame,
            egui::CornerRadius::same(2),
            stroke,
            egui::StrokeKind::Inside,
        );
        painter.circle_filled(
            egui::pos2(frame.left() + 3.5, frame.top() + 3.5),
            1.2,
            color,
        );
        painter.line_segment(
            [
                egui::pos2(frame.left() + 2.0, frame.bottom() - 2.0),
                egui::pos2(c.x, c.y + 0.5),
            ],
            stroke,
        );
        painter.line_segment(
            [
                egui::pos2(c.x, c.y + 0.5),
                egui::pos2(frame.right() - 2.0, frame.bottom() - 2.0),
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
