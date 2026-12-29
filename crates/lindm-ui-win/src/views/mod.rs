use std::collections::HashSet;
use std::path::PathBuf;

use lindm_client::{
    classify_filename, count_label, format_pairing_banner_label, format_speed, sort_option_label,
    DownloadOptions, FileKind, PairingRequest, RemoveMode, SelectionSummary, SettingsTab,
    SortColumn, SortDirection, QUEUE_SORT_OPTIONS,
};

use crate::state::{
    ConnectionState, QueueCounts, QueueFilter, SettingsDraft, NARROW_RAIL_BREAKPOINT,
    RAIL_COMPACT_WIDTH, RAIL_EXPANDED_WIDTH,
};
use crate::theme::egui_theme::{
    add_primary_button, add_primary_button_enabled, add_primary_button_sized, add_toolbar_button,
    animate_bool_motion, animate_value_motion, banner_frame, chrome_frame, disconnect_banner_frame,
    hint_text, lerp_color, paint_focus_ring, pill_frame, rail_frame, secondary_button,
    status_bar_frame, workspace_header_frame,
};
use crate::theme::{ThemePalette, ThemePreference};

mod dialogs;
mod downloads;
mod progress;
mod settings;

pub use dialogs::{
    render_add_url_modal, render_completion_modal, render_completion_modal_body,
    render_completion_window, render_properties_modal, render_quit_modal, render_remove_modal,
};
pub use downloads::render_downloads_table;
pub use lindm_client::{
    format_remove_single_subtitle, progress_window_determinate_fraction, remove_consequence_copy,
};
pub use progress::render_progress_contents;
pub use settings::render_settings_panel;

pub const SETTINGS_MAX_WIDTH: f32 = 720.0;
pub const SEARCH_BAR_MAX_WIDTH: f32 = 440.0;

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
    pub reset_defaults: bool,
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
    pub status_note: Option<&'a str>,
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
                        .selected_text(sort_option_label(state.sort_column))
                        .show_ui(ui, |ui| {
                            for (col, lbl) in QUEUE_SORT_OPTIONS {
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

fn paint_file_type_glyph(
    painter: &egui::Painter,
    rect: egui::Rect,
    filename: &str,
    color: egui::Color32,
) {
    let stroke = egui::Stroke::new(1.4_f32, color);
    let c = rect.center();
    match classify_filename(filename) {
        FileKind::DiskImage => {
            painter.circle_stroke(c, 6.0, stroke);
            painter.circle_stroke(c, 2.0, stroke);
        }
        FileKind::Archive => {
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
        }
        FileKind::Video => {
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
        }
        FileKind::Audio => {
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
        }
        FileKind::Image => {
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
        }
        FileKind::Document | FileKind::Executable | FileKind::Generic => {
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
}
