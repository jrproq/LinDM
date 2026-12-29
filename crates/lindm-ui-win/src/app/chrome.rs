use super::*;
use crate::views::{
    render_left_rail, render_search_bar, render_workspace_header, LeftRailState,
    WorkspaceHeaderState,
};

impl MainWindowApp {
    pub(super) fn render_left_rail(&mut self, ctx: &egui::Context) {
        let counts = self.ensure_queue_counts();
        let actions = render_left_rail(
            ctx,
            &LeftRailState {
                active_filter: self.active_filter,
                counts,
                show_settings: self.show_settings,
                compact_override: self.rail_compact_override,
                palette: self.palette,
            },
        );

        if actions.open_add {
            self.open_add_url_modal(None);
        }
        if let Some(filter) = actions.select_filter {
            if self.show_settings {
                self.discard_settings(ctx);
            }
            if self.active_filter != filter {
                self.active_filter = filter;
                self.selection.clear();
            }
        }
        if actions.toggle_settings {
            if self.show_settings {
                self.discard_settings(ctx);
            } else {
                self.open_settings_view(ctx);
            }
        }
        if actions.toggle_compact {
            let auto_compact = ctx.screen_rect().width() <= NARROW_RAIL_BREAKPOINT;
            let current = self.rail_compact_override.unwrap_or(auto_compact);
            self.rail_compact_override = Some(!current);
        }
    }

    pub(super) fn render_workspace_header(
        &mut self,
        ctx: &egui::Context,
        summary: SelectionSummary,
    ) {
        self.ensure_visible_ids();
        let actions = render_workspace_header(
            ctx,
            &WorkspaceHeaderState {
                active_filter: self.active_filter,
                visible_count: self.cached_visible_ids.len(),
                search_open: self.search_open,
                sort_column: self.model.sort_column(),
                sort_direction: self.model.sort_direction(),
                summary,
                connection_state: self.connection_state.clone(),
                active_count: self.model.active_count(),
                aggregate_speed_bps: self.model.aggregate_speed_bps(),
                palette: self.palette,
            },
        );

        if actions.toggle_search {
            self.search_open = !self.search_open;
            if self.search_open {
                self.focus_search = true;
            } else {
                self.search_query.clear();
            }
        }
        if let Some(col) = actions.sort_column_changed {
            self.model.set_sort(col, col.default_direction());
            self.persist_ui_layout();
        }
        if actions.toggle_sort_direction {
            let col = self.model.sort_column();
            let next_dir = self.model.sort_direction().toggle();
            self.model.set_sort(col, next_dir);
            self.persist_ui_layout();
        }
        if actions.pause_clicked {
            let pause_ids = filter_view_ids(self.selected_views(), is_pausable_status);
            self.run_batch_pause(ctx, pause_ids);
        }
        if actions.resume_clicked {
            let resume_ids = filter_view_ids(self.selected_views(), is_resumable_status);
            self.run_batch_resume(ctx, resume_ids);
        }
        if actions.delete_clicked {
            self.ensure_visible_ids();
            let visible_selected_ids = self.selection.ids_in_order(&self.cached_visible_ids);
            self.open_remove_modal_for_ids(visible_selected_ids, RemoveMode::RemoveFromList);
        }
    }

    pub(super) fn render_search_bar(&mut self, ctx: &egui::Context) {
        if !self.search_open || self.show_settings {
            return;
        }
        self.ensure_visible_ids();
        let matched = self.cached_visible_ids.len();
        let total = self.model.len();
        let palette = self.palette;
        let actions = render_search_bar(
            ctx,
            &mut self.search_query,
            &mut self.focus_search,
            matched,
            total,
            &palette,
        );
        if actions.clear_clicked {
            self.search_query.clear();
        }
        if actions.close_clicked {
            self.search_query.clear();
            self.search_open = false;
        }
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

    pub(super) fn render_disconnected_banner(&mut self, ctx: &egui::Context) {
        if crate::views::render_disconnected_banner(ctx, &self.connection_state, &self.palette) {
            self.retry_daemon_connection(ctx);
        }
    }

    pub(super) fn render_contextual_toast(&self, ctx: &egui::Context) {
        crate::views::render_contextual_status_toast(ctx, self.status_toast.text(), &self.palette);
    }
}
