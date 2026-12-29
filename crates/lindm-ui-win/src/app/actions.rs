use super::*;

impl MainWindowApp {
    pub(super) fn retry_daemon_connection(&mut self, ctx: &egui::Context) {
        self.connection_state = ConnectionState::Connecting;
        let endpoint = self.endpoint.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            match DaemonClient::connect_or_spawn(endpoint).await {
                Ok(client) => {
                    let items = client.list_downloads().await.ok();
                    let _ = tx.send(UiMessage::Daemon(DaemonEvent::ClientUpdated(client)));
                    let _ = tx.send(UiMessage::Daemon(DaemonEvent::Connected));
                    if let Some(items) = items {
                        let _ = tx.send(UiMessage::Daemon(DaemonEvent::DownloadsLoaded(items)));
                    }
                }
                Err(err) => {
                    let _ = tx.send(UiMessage::Daemon(DaemonEvent::Disconnected(
                        err.to_string(),
                    )));
                }
            }
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn refresh_daemon_health(&self, ctx: &egui::Context) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client
                .health()
                .await
                .map(|h| h.version)
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::HealthLoaded(res));
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn check_updates_async(&mut self, ctx: &egui::Context, manual: bool) {
        let Some(client) = self.client.clone() else {
            if manual {
                self.update_status_text = Some("Not connected to LinDM yet.".to_string());
            }
            return;
        };
        if manual {
            self.update_checking = true;
            self.update_status_text = Some("Checking for updates...".to_string());
        }
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let result = client
                .check_updates(manual)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::UpdateChecked { manual, result });
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn dismiss_update_banner(&mut self, ctx: &egui::Context) {
        let Some((version, _)) = self.pending_update.take() else {
            return;
        };
        self.settings.general.dismissed_update_version = Some(version.clone());
        let Some(client) = self.client.clone() else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = async {
                let mut updated = client.get_settings().await?;
                updated.general.dismissed_update_version = Some(version);
                client.update_settings(&updated).await
            }
            .await
            .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::DismissSaved(res));
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn refresh_settings(&mut self, ctx: &egui::Context) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.settings_loading = true;
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client.get_settings().await.map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::SettingsRefreshed(res));
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn submit_url_update(&mut self, ctx: &egui::Context) {
        let Some(modal) = &mut self.properties_modal else {
            return;
        };
        if let Err(err) = modal.validate_url() {
            modal.error = Some(err);
            return;
        }
        let Some(client) = self.client.clone() else {
            modal.error = Some("Not connected to LinDM yet.".to_string());
            return;
        };
        let id = modal.download_id.clone();
        let new_url = modal.url.trim().to_string();
        modal.saving = true;
        modal.error = None;
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client
                .update_download_url(&id, &new_url)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::UrlUpdated(res));
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn disable_completion_dialog(&mut self, ctx: &egui::Context) {
        if !apply_never_show_completion_dialog(&mut self.settings, true) {
            return;
        }
        self.settings_draft.show_completion_dialog = false;
        let Some(client) = self.client.clone() else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            if let Err(err) = persist_disable_completion_dialog(&client).await {
                let _ = tx.send(UiMessage::Status(format!(
                    "Failed to save completion dialog preference: {err}"
                )));
                repaint_ctx.request_repaint();
            }
        });
    }

    pub(super) fn spawn_tray_async(&self) {
        let endpoint = self.endpoint.clone();
        self.rt.spawn_blocking(move || {
            spawn_tray_if_needed(&endpoint);
        });
    }

    pub(super) fn refresh_downloads(&self, ctx: &egui::Context) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(guard) = AtomicFlagGuard::try_acquire(&self.refresh_in_flight) else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let _guard = guard;
            let res = client.list_downloads().await;
            drop(_guard);
            if let Ok(items) = res {
                let _ = tx.send(UiMessage::Daemon(DaemonEvent::DownloadsLoaded(items)));
                repaint_ctx.request_repaint();
            }
        });
    }

    fn run_batch_op<F, Fut>(
        &self,
        ctx: &egui::Context,
        ids: Vec<String>,
        verb: &'static str,
        suffix: &'static str,
        mut op: F,
    ) where
        F: FnMut(DaemonClient, String) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = bool> + Send + 'static,
    {
        if ids.is_empty() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let mut ok = 0usize;
            let mut failed = 0usize;
            for id in ids {
                if op(client.clone(), id).await {
                    ok += 1;
                } else {
                    failed += 1;
                }
            }
            let _ = tx.send(UiMessage::Status(format_batch_status(
                verb, ok, failed, suffix,
            )));
            if let Ok(items) = client.list_downloads().await {
                let _ = tx.send(UiMessage::Daemon(DaemonEvent::DownloadsLoaded(items)));
            }
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn run_batch_pause(&self, ctx: &egui::Context, ids: Vec<String>) {
        self.run_batch_op(ctx, ids, "Paused", "", |client, id| async move {
            client.pause_download(&id).await.is_ok()
        });
    }

    pub(super) fn run_batch_resume(&self, ctx: &egui::Context, ids: Vec<String>) {
        self.run_batch_op(ctx, ids, "Resumed", "", |client, id| async move {
            client.resume_download(&id).await.is_ok()
        });
    }

    pub(super) fn run_batch_remove(
        &self,
        ctx: &egui::Context,
        ids: Vec<String>,
        delete_files: bool,
        completed_snapshot: HashSet<String>,
    ) {
        let suffix = if delete_files {
            " (and deleted files)"
        } else {
            ""
        };
        self.run_batch_op(ctx, ids, "Removed", suffix, move |client, id| {
            let delete_disk = should_delete_file_for(&id, delete_files, &completed_snapshot);
            async move {
                client
                    .cancel_download_with_options(&id, delete_disk)
                    .await
                    .is_ok()
            }
        });
    }

    pub(super) fn run_batch_delete_files_only(&self, ctx: &egui::Context, ids: Vec<String>) {
        self.run_batch_op(
            ctx,
            ids,
            "Deleted file for",
            " (kept in history)",
            |client, id| async move { client.delete_download_file(&id).await.is_ok() },
        );
    }

    pub(super) fn run_redownload(&self, ctx: &egui::Context, id: &str) {
        let Some(item) = self.model.get(id).map(|v| v.item.clone()) else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let req = redownload_request(&item);
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client
                .create_download(&req)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::RedownloadResult(res));
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn open_remove_modal_for_ids(&mut self, ids: Vec<String>, initial_mode: RemoveMode) {
        if ids.is_empty() {
            return;
        }
        let views: Vec<&DownloadView> = ids.iter().filter_map(|id| self.model.get(id)).collect();
        if views.is_empty() {
            return;
        }
        let first_filename = views
            .first()
            .map(|v| v.item.filename.clone())
            .unwrap_or_default();
        let first_status_subtitle = views
            .first()
            .map(|v| crate::views::format_remove_single_subtitle(v))
            .unwrap_or_default();
        let summary = SelectionSummary::from_views(&views);
        let completed_snapshot = snapshot_completed_ids(&views);
        let mode = if completed_snapshot.is_empty() {
            RemoveMode::RemoveFromList
        } else {
            initial_mode
        };
        self.remove_modal = Some(RemoveModalState {
            ids,
            first_filename,
            first_status_subtitle,
            summary,
            completed_snapshot,
            mode,
        });
    }

    pub(super) fn submit_add_url(&mut self, ctx: &egui::Context) {
        let raw_url = self.add_modal.url.trim().to_string();
        if let Err(err) = validate_download_url(&raw_url) {
            self.add_modal.error = Some(err.to_string());
            return;
        }
        let Some(client) = self.client.clone() else {
            self.add_modal.error = Some("Not connected to LinDM yet.".to_string());
            return;
        };
        let req = CreateDownloadRequest {
            url: raw_url,
            filename: non_empty_trimmed(&self.add_modal.filename),
            referer: non_empty_trimmed(&self.add_modal.referer),
            checksum: non_empty_trimmed(&self.add_modal.checksum),
            ..Default::default()
        };
        self.add_modal.submitting = true;
        self.add_modal.error = None;
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client
                .create_download(&req)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::AddDownloadResult(res));
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn pick_folder(&mut self, ctx: &egui::Context, target: FolderPickTarget) {
        if self.picking_folder {
            return;
        }
        self.picking_folder = true;
        let (title, initial) = match target {
            FolderPickTarget::DownloadDir => (
                "Select Downloads Folder",
                self.settings_draft.download_dir.trim().to_string(),
            ),
            FolderPickTarget::TempDir => (
                "Select Temporary Folder",
                self.settings_draft.temp_dir.trim().to_string(),
            ),
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn_blocking(move || {
            let mut dialog = rfd::FileDialog::new().set_title(title);
            if !initial.is_empty() && Path::new(&initial).is_dir() {
                dialog = dialog.set_directory(&initial);
            }
            let picked = dialog.pick_folder();
            let _ = tx.send(UiMessage::FolderPicked(target, picked));
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn save_settings(&mut self, ctx: &egui::Context) {
        let candidate = match self.settings_draft.apply_to(&self.settings) {
            Ok(valid) => valid,
            Err(err) => {
                self.settings_error = Some(err);
                return;
            }
        };
        let Some(client) = self.client.clone() else {
            self.settings_error = Some("Not connected to LinDM yet.".to_string());
            return;
        };
        self.settings_saving = true;
        self.settings_error = None;
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let res = client
                .update_settings(&candidate)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::SettingsSaved(res));
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn respond_to_pairing(&mut self, ctx: &egui::Context, approve: bool) {
        let Some(request_id) = self.pairing_queue.active_id().map(ToOwned::to_owned) else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        self.pairing_in_flight = true;
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            let result = if approve {
                client.approve_pairing(&request_id).await
            } else {
                client.deny_pairing(&request_id).await
            }
            .map_err(|err| err.to_string());
            let _ = tx.send(UiMessage::PairingResolved { approve, result });
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn begin_shutdown_all(&mut self, ctx: &egui::Context) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        self.confirm_quit_active = false;
        self.status_toast.set_sticky("Shutting down LinDM...");
        let client = self.client.clone();
        let endpoint = self.endpoint.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            DaemonClient::shutdown_if_running(client, endpoint).await;
            let _ = tx.send(UiMessage::ShutdownComplete);
            repaint_ctx.request_repaint();
        });
    }

    pub(super) fn prune_expired_pairing(&mut self, ctx: &egui::Context) {
        if self.pairing_in_flight {
            return;
        }
        let now = Instant::now();
        if let (Some(id), Some(received_at)) = (
            self.pairing_queue.active_id().map(ToOwned::to_owned),
            self.pairing_queue.active_received_at(),
        ) {
            let elapsed = now.saturating_duration_since(received_at);
            if elapsed >= PAIRING_BANNER_TTL {
                if self
                    .pairing_queue
                    .expire_active_and_next(&id, now, PAIRING_BANNER_TTL)
                    .is_some()
                {
                    self.set_transient_status(ctx, "Connection request expired");
                }
            } else if elapsed < PAIRING_APPROVE_DELAY {
                ctx.request_repaint_after(PAIRING_APPROVE_DELAY.saturating_sub(elapsed));
            } else {
                ctx.request_repaint_after(PAIRING_BANNER_TTL.saturating_sub(elapsed));
            }
        }
    }
}
