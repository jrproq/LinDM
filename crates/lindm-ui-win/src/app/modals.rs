use super::*;
use crate::views::{
    render_add_url_modal, render_completion_modal, render_properties_modal, render_quit_modal,
    render_remove_modal, AddUrlModalAction, CompletionAction,
};

impl MainWindowApp {
    pub(super) fn render_modals(&mut self, ctx: &egui::Context) {
        let palette = self.palette;

        if self.add_modal.open {
            match render_add_url_modal(ctx, &mut self.add_modal, &palette) {
                AddUrlModalAction::Cancel => {
                    if !self.add_modal.submitting {
                        self.add_modal.open = false;
                    }
                }
                AddUrlModalAction::Submit => {
                    self.submit_add_url(ctx);
                }
                AddUrlModalAction::None => {}
            }
        }

        if let Some(modal) = &mut self.remove_modal {
            match render_remove_modal(ctx, modal, &palette) {
                Some(true) => {
                    if let Some(taken) = self.remove_modal.take() {
                        match taken.mode {
                            RemoveMode::RemoveFromList => {
                                self.run_batch_remove(
                                    ctx,
                                    taken.ids,
                                    false,
                                    taken.completed_snapshot,
                                );
                            }
                            RemoveMode::DeleteFileKeepHistory => {
                                let file_ids: Vec<String> = taken
                                    .ids
                                    .into_iter()
                                    .filter(|id| taken.completed_snapshot.contains(id))
                                    .collect();
                                self.run_batch_delete_files_only(ctx, file_ids);
                            }
                            RemoveMode::RemoveAndDeleteFile => {
                                self.run_batch_remove(
                                    ctx,
                                    taken.ids,
                                    true,
                                    taken.completed_snapshot,
                                );
                            }
                        }
                    }
                }
                Some(false) => {
                    self.remove_modal = None;
                }
                None => {}
            }
        }

        if let Some(front) = self.completion_popups.front_mut() {
            let dest_path = front.item.dest_path.clone();
            let action = render_completion_modal(ctx, &front.item, &mut front.never_show, &palette);
            if action != CompletionAction::None {
                if let Some(popped) = self.completion_popups.pop_front() {
                    if popped.never_show {
                        self.disable_completion_dialog(ctx);
                    }
                }
                match action {
                    CompletionAction::OpenFile => open_file(&dest_path),
                    CompletionAction::OpenFolder => open_folder(&dest_path),
                    CompletionAction::Close | CompletionAction::None => {}
                }
            }
        }

        if let Some(modal) = &mut self.properties_modal {
            let item_opt = self.model.get(&modal.download_id).map(|v| v.item.clone());
            if let Some(item) = item_opt {
                let actions = render_properties_modal(ctx, &item, modal, &palette);
                if let Some(path) = actions.open_folder {
                    open_folder(&path);
                }
                if let Some(path) = actions.open_file {
                    open_file(&path);
                }
                if let Some(page) = actions.open_page {
                    open_http_url(&page);
                }
                if let Some(url) = actions.copy_url {
                    ctx.copy_text(url);
                    self.set_transient_status(ctx, "URL copied to clipboard");
                }
                if actions.save {
                    self.submit_url_update(ctx);
                } else if actions.close {
                    self.properties_modal = None;
                }
            } else {
                self.properties_modal = None;
            }
        }

        if self.confirm_quit_active {
            let active_count = self.model.active_or_queued_count();
            match render_quit_modal(ctx, active_count, &palette) {
                Some(true) => self.begin_shutdown_all(ctx),
                Some(false) => self.confirm_quit_active = false,
                None => {}
            }
        }
    }
}
