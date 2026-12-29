use super::*;
use crate::views::render_downloads_table;

impl MainWindowApp {
    pub(super) fn render_downloads_view(&mut self, ctx: &egui::Context) {
        self.ensure_visible_ids();
        self.table_state.search_active = !self.search_query.trim().is_empty();
        self.table_state.queue_filter = self.active_filter;
        let palette = self.palette;
        let allow_keyboard_nav = !self.has_active_modal() && !self.show_settings;

        let actions = render_downloads_table(
            ctx,
            &self.model,
            &self.cached_visible_ids,
            &mut self.selection,
            &mut self.table_state,
            &self.connection_state,
            &palette,
            allow_keyboard_nav,
        );

        if let Some(col) = actions.sort_clicked {
            self.model.toggle_sort(col);
            self.persist_ui_layout();
        }
        if actions.layout_changed {
            self.persist_ui_layout();
        }

        if let Some((id, ctrl, shift)) = actions.click_event {
            self.selection
                .click_row(&id, &self.cached_visible_ids, ctrl, shift);
        }
        if let Some(id) = actions.activate_id {
            self.selection.select_single(&id);
            let status = self.model.get(&id).map(|v| v.item.status);
            if matches!(
                status,
                Some(
                    PersistedStatus::Downloading
                        | PersistedStatus::Paused
                        | PersistedStatus::Queued
                        | PersistedStatus::Failed
                )
            ) {
                self.open_or_focus_progress_window(ctx, &id);
            } else {
                self.open_properties_modal(&id);
            }
        }
        if let Some(id) = actions.context_show_progress {
            self.selection.select_single(&id);
            self.open_or_focus_progress_window(ctx, &id);
        }
        if let Some(id) = actions.context_properties {
            self.selection.select_single(&id);
            self.open_properties_modal(&id);
        }
        if let Some(id) = actions.row_pause_id {
            self.run_batch_pause(ctx, vec![id]);
        }
        if let Some(id) = actions.row_resume_id {
            self.run_batch_resume(ctx, vec![id]);
        }
        if let Some(id) = actions.toggle_pause_id {
            if !self.selection.is_selected(&id) {
                self.selection.select_single(&id);
            }
            let views = self.selected_views();
            let summary = SelectionSummary::from_views(&views);
            if summary.pausable > 0 {
                let ids = filter_view_ids(views, is_pausable_status);
                self.run_batch_pause(ctx, ids);
            } else if summary.resumable > 0 {
                let ids = filter_view_ids(views, is_resumable_status);
                self.run_batch_resume(ctx, ids);
            }
        }
        if let Some(ids) = actions.context_pause {
            let target_ids = resolve_context_batch_ids(
                &self.model,
                &mut self.selection,
                &self.cached_visible_ids,
                &ids,
                is_pausable_status,
            );
            if !target_ids.is_empty() {
                self.run_batch_pause(ctx, target_ids);
            }
        }
        if let Some(ids) = actions.context_resume {
            let target_ids = resolve_context_batch_ids(
                &self.model,
                &mut self.selection,
                &self.cached_visible_ids,
                &ids,
                is_resumable_status,
            );
            if !target_ids.is_empty() {
                self.run_batch_resume(ctx, target_ids);
            }
        }
        if let Some(id) = actions.context_redownload {
            self.run_redownload(ctx, &id);
        }
        if let Some(path) = actions.open_file {
            open_file(&path);
        }
        if let Some(path) = actions.open_folder {
            open_folder(&path);
        }
        if let Some((ids, mode)) = actions.context_delete {
            if let Some(first) = ids.first() {
                if !self.selection.is_selected(first) {
                    self.selection.select_single(first);
                }
            }
            let target_ids = self.selection.ids_in_order(&self.cached_visible_ids);
            self.open_remove_modal_for_ids(
                if target_ids.is_empty() {
                    ids
                } else {
                    target_ids
                },
                mode,
            );
        }
        if let Some(url) = actions.copied_url {
            ctx.copy_text(url);
            self.set_transient_status(ctx, "URL copied to clipboard");
        }
        if actions.open_add_clicked {
            self.open_add_url_modal(None);
        }
        if actions.reset_search_clicked {
            self.search_query.clear();
            self.search_open = false;
        }
        if actions.reset_filter_clicked {
            self.active_filter = QueueFilter::All;
        }
    }
}
