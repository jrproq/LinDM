use super::*;
use crate::views::{render_settings_panel, SettingsViewState};

impl MainWindowApp {
    pub(super) fn render_settings_view(&mut self, ctx: &egui::Context) {
        let connected = matches!(self.connection_state, ConnectionState::Connected);
        let mut view_state = SettingsViewState {
            tab: &mut self.settings_tab,
            draft: &mut self.settings_draft,
            dirty: &mut self.settings_dirty,
            theme_pref: self.theme_pref,
            palette: self.palette,
            loading: self.settings_loading,
            saving: self.settings_saving,
            picking_folder: self.picking_folder,
            error: self.settings_error.as_deref(),
            token_copy_feedback: self.token_copy_feedback.as_deref(),
            daemon_version: self.daemon_version.as_deref(),
            connected,
            update_checking: self.update_checking,
            can_check_updates: self.client.is_some(),
            update_status_text: self.update_status_text.as_deref(),
        };

        let actions = render_settings_panel(ctx, &mut view_state);

        if let Some(pref) = actions.next_theme {
            self.set_theme(ctx, pref);
        }
        if actions.check_updates {
            self.check_updates_async(ctx, true);
        }
        if let Some(target) = actions.pick_target {
            self.pick_folder(ctx, target);
        }
        if actions.copy_token {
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
        if let Some(url) = actions.open_link {
            open_http_url(url);
        }
        if actions.save {
            self.save_settings(ctx);
        }
        if actions.cancel {
            self.settings_draft = SettingsDraft::from_settings(&self.settings);
            self.settings_dirty = false;
            self.settings_error = None;
            self.show_settings = false;
        }
    }
}
