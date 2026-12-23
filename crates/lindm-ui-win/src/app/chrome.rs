use super::*;
use crate::views::{render_search_bar, render_top_bar, TopBarState};

impl MainWindowApp {
    pub(super) fn render_top_bar(&mut self, ctx: &egui::Context) {
        let selected_views = self.selected_views();
        let summary = SelectionSummary::from_views(&selected_views);
        let pause_ids = filter_view_ids(selected_views.iter().copied(), is_pausable_status);
        let resume_ids = filter_view_ids(selected_views.iter().copied(), is_resumable_status);
        let visible_selected_ids = self.selection.ids_in_order(&self.visible_ids());

        let actions = render_top_bar(
            ctx,
            &TopBarState {
                show_settings: self.show_settings,
                search_open: self.search_open,
                summary,
                palette: self.palette,
            },
        );

        if actions.open_add {
            self.open_add_url_modal(None);
        }
        if actions.toggle_settings {
            if self.show_settings {
                self.settings_draft = SettingsDraft::from_settings(&self.settings);
                self.settings_dirty = false;
                self.settings_error = None;
                self.show_settings = false;
            } else {
                self.open_settings_view(ctx);
            }
        }
        if actions.toggle_search {
            self.search_open = !self.search_open;
            if self.search_open {
                self.focus_search = true;
            } else {
                self.search_query.clear();
            }
        }
        if actions.pause_clicked {
            self.run_batch_pause(ctx, pause_ids);
        }
        if actions.resume_clicked {
            self.run_batch_resume(ctx, resume_ids);
        }
        if actions.delete_clicked {
            self.open_remove_modal_for_ids(visible_selected_ids, RemoveMode::RemoveFromList);
        }
    }

    pub(super) fn render_search_bar(&mut self, ctx: &egui::Context) {
        if !self.search_open || self.show_settings {
            return;
        }
        let matched = self.visible_ids().len();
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

    pub(super) fn render_status_bar(&self, ctx: &egui::Context) {
        crate::views::render_status_bar(
            ctx,
            self.status_toast.text(),
            &self.connection_state,
            self.selected_views().len(),
            self.show_settings,
            self.model.active_count(),
            self.model.len(),
            &self.palette,
        );
    }
}
