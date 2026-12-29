use super::*;
use crate::views::{render_completion_window, render_progress_contents, CompletionAction};

pub(super) fn run_completed_dialog(
    endpoint: DaemonEndpoint,
    download_id: String,
) -> anyhow::Result<()> {
    if !should_standalone_progress_run(&endpoint.config_dir) {
        return Ok(());
    }
    let rt = build_runtime(1)?;

    let config_dir = endpoint.config_dir.clone();
    let loaded = rt.block_on(async {
        let Some(client) = DaemonClient::try_connect_existing(endpoint).await? else {
            return Ok(None);
        };
        let downloads = client.list_downloads().await?;
        let Some(item) = downloads.into_iter().find(|d| d.id == download_id) else {
            return Ok(None);
        };
        let settings = client.get_settings().await?;
        anyhow::Ok(Some((client, item, settings)))
    })?;

    let Some((client, item, settings)) = loaded else {
        return Ok(());
    };
    if !settings.general.show_completion_dialog || !should_standalone_progress_run(&config_dir) {
        return Ok(());
    }

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([COMPLETION_WINDOW_MIN_WIDTH, COMPLETION_WINDOW_MIN_HEIGHT])
            .with_min_inner_size([COMPLETION_WINDOW_MIN_WIDTH, COMPLETION_WINDOW_MIN_HEIGHT])
            .with_resizable(true)
            .with_icon(app_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "Download Complete",
        native_options,
        Box::new(move |cc| {
            install_windows_fonts(&cc.egui_ctx);
            let theme_pref = load_theme_preference(&config_dir);
            let (resolved_theme, palette) = apply_theme(&cc.egui_ctx, theme_pref);
            Ok(Box::new(StandaloneCompletionApp {
                rt,
                client,
                item,
                theme_pref,
                resolved_theme,
                palette,
                never_show: false,
                persisting_never_show: false,
                persist_done: Arc::new(AtomicBool::new(false)),
            }))
        }),
    )
    .map_err(|err| anyhow::anyhow!("eframe completion dialog error: {err}"))
}

pub(super) fn run_progress_dialog(
    endpoint: DaemonEndpoint,
    download_id: String,
) -> anyhow::Result<()> {
    if !should_standalone_progress_run(&endpoint.config_dir) {
        return Ok(());
    }

    let rt = build_runtime(1)?;

    let loaded = rt.block_on(async {
        let Some(client) = DaemonClient::try_connect_existing(endpoint.clone()).await? else {
            return Ok(None);
        };
        let settings = client.get_settings().await.unwrap_or_default();
        if !settings.general.show_progress_window {
            return Ok(None);
        }
        let downloads = client.list_downloads().await?;
        let Some(item) = downloads.into_iter().find(|d| d.id == download_id) else {
            return Ok(None);
        };
        if item.status == PersistedStatus::Completed {
            return Ok(None);
        }
        anyhow::Ok(Some((client, item, settings)))
    })?;

    let Some((client, item, settings)) = loaded else {
        return Ok(());
    };
    if !should_standalone_progress_run(&endpoint.config_dir) {
        return Ok(());
    }

    let view = DownloadView::from_item(item);
    let initial_title = format_progress_window_title(&view);
    let native_options = eframe::NativeOptions {
        viewport: progress_viewport_builder(
            initial_title.clone(),
            egui::WindowLevel::AlwaysOnTop,
            app_icon(),
            None,
        ),
        ..Default::default()
    };

    let app_title = initial_title.clone();
    eframe::run_native(
        &app_title,
        native_options,
        Box::new(move |cc| {
            install_windows_fonts(&cc.egui_ctx);
            let theme_pref = load_theme_preference(&endpoint.config_dir);
            let (resolved_theme, palette) = apply_theme(&cc.egui_ctx, theme_pref);
            let (ev_tx, ev_rx) = mpsc::unbounded_channel();
            spawn_daemon_event_bridge(
                &rt,
                endpoint.clone(),
                Some(client.clone()),
                false,
                ev_tx,
                cc.egui_ctx.clone(),
                |ev| ev,
            );

            let mut ui_state = ProgressUiState::default();
            ui_state.sync_from_item(&view.item.options, settings.general.max_connections);
            let mut model = DownloadTableModel::default();
            model.upsert_item(view.item);
            let (opt_tx, opt_rx) = mpsc::unbounded_channel();
            Ok(Box::new(StandaloneProgressApp {
                rt,
                client,
                download_id,
                ev_rx,
                opt_tx,
                opt_rx,
                model,
                settings,
                ui_state,
                theme_pref,
                resolved_theme,
                palette,
                last_title: initial_title,
                raise_pulse: Some(RaisePulse::start()),
                applied_monitor_size: false,
                cancelling: false,
                cancel_done: Arc::new(AtomicBool::new(false)),
            }))
        }),
    )
    .map_err(|err| anyhow::anyhow!("eframe progress dialog error: {err}"))
}

impl MainWindowApp {
    pub(super) fn render_progress_viewports(&mut self, ctx: &egui::Context) {
        if self.progress_window_ids.is_empty() {
            return;
        }
        let palette = self.palette;
        let mut to_close: Vec<String> = Vec::new();
        let mut to_pause: Vec<String> = Vec::new();
        let mut to_resume: Vec<String> = Vec::new();
        let mut to_cancel: Vec<String> = Vec::new();
        let mut to_open_folder: Vec<PathBuf> = Vec::new();
        let mut to_save_options: Vec<(String, DownloadOptions, bool, &'static str)> = Vec::new();
        let mut copied_url: Option<String> = None;

        for id in &self.progress_window_ids {
            let Some(view) = self.model.get(id) else {
                to_close.push(id.clone());
                continue;
            };
            if view.item.status == PersistedStatus::Completed {
                to_close.push(id.clone());
                continue;
            }
            let ui_state = self.progress_ui_states.entry(id.clone()).or_default();
            ui_state.sync_from_item(&view.item.options, self.settings.general.max_connections);

            let raise_action = self.progress_raise_pulses.get_mut(id).map(RaisePulse::step);
            let window_level = if raise_action == Some(RaiseAction::RaiseTopmost) {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            };
            let parent_monitor = ctx.input(|i| i.viewport().monitor_size);
            let initial_size = *ui_state
                .initial_inner_size
                .get_or_insert_with(|| progress_window_default_size(parent_monitor));
            let title = format_progress_window_title(view);
            let vp_id = egui::ViewportId::from_hash_of(("lindm_progress_vp", id));
            let builder = progress_viewport_builder(title, window_level, app_icon(), None)
                .with_inner_size(initial_size);

            ctx.show_viewport_immediate(vp_id, builder, |vp_ctx, _class| {
                if let Some(action) = raise_action {
                    apply_raise_action(vp_ctx, action);
                    if action == RaiseAction::RaiseTopmost {
                        ctx.request_repaint_after(RAISE_PULSE_INTERVAL);
                    }
                }
                let actions = render_progress_contents(
                    vp_ctx,
                    view,
                    ui_state,
                    &self.settings,
                    &palette,
                    id,
                    false,
                );
                if actions.close {
                    to_close.push(id.clone());
                }
                if actions.pause {
                    to_pause.push(id.clone());
                }
                if actions.resume {
                    to_resume.push(id.clone());
                }
                if actions.cancel {
                    to_cancel.push(id.clone());
                    to_close.push(id.clone());
                }
                if let Some(url) = actions.copied_url {
                    copied_url = Some(url);
                }
                if let Some(path) = actions.open_folder {
                    to_open_folder.push(path);
                }
                if let Some((opts, from_conn, msg)) = actions.save_options {
                    to_save_options.push((id.clone(), opts, from_conn, msg));
                }
            });

            if matches!(
                raise_action,
                Some(RaiseAction::RestoreNormal | RaiseAction::Done)
            ) {
                self.progress_raise_pulses.remove(id);
            }
        }

        if let Some(url) = copied_url {
            ctx.copy_text(url);
            self.set_transient_status(ctx, "URL copied to clipboard");
        }
        for path in to_open_folder {
            open_folder(&path);
        }
        for (id, opts, from_conn, msg) in to_save_options {
            self.submit_download_options(ctx, id, opts, from_conn, msg);
        }
        if !to_close.is_empty() {
            self.progress_window_ids.retain(|id| !to_close.contains(id));
            for id in &to_close {
                self.progress_raise_pulses.remove(id);
                self.progress_ui_states.remove(id);
            }
            ctx.request_repaint();
        }
        if !to_pause.is_empty() {
            self.run_batch_pause(ctx, to_pause);
        }
        if !to_resume.is_empty() {
            self.run_batch_resume(ctx, to_resume);
        }
        if !to_cancel.is_empty() {
            self.run_batch_remove(ctx, to_cancel, false, HashSet::new());
        }
    }
}

pub(super) fn apply_raise_action(ctx: &egui::Context, action: RaiseAction) {
    match action {
        RaiseAction::RaiseTopmost => {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::AlwaysOnTop,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint_after(RAISE_PULSE_INTERVAL);
        }
        RaiseAction::RestoreNormal => {
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::Normal,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        RaiseAction::Done => {}
    }
}

struct StandaloneProgressApp {
    rt: Arc<tokio::runtime::Runtime>,
    client: DaemonClient,
    download_id: String,
    ev_rx: mpsc::UnboundedReceiver<DaemonEvent>,
    opt_tx: mpsc::UnboundedSender<(bool, &'static str, Result<DownloadItem, String>)>,
    opt_rx: mpsc::UnboundedReceiver<(bool, &'static str, Result<DownloadItem, String>)>,
    model: DownloadTableModel,
    settings: Settings,
    ui_state: ProgressUiState,
    theme_pref: ThemePreference,
    resolved_theme: ResolvedTheme,
    palette: ThemePalette,
    last_title: String,
    raise_pulse: Option<RaisePulse>,
    applied_monitor_size: bool,
    cancelling: bool,
    cancel_done: Arc<AtomicBool>,
}

impl eframe::App for StandaloneProgressApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.applied_monitor_size {
            if let Some(monitor_size) = ctx.input(|i| i.viewport().monitor_size) {
                self.applied_monitor_size = true;
                let target = progress_window_default_size(Some(monitor_size));
                let fallback = progress_window_default_size(None);
                if (target - fallback).length() > 1.0 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target));
                }
            }
        }
        sync_system_theme_if_needed(
            ctx,
            self.theme_pref,
            &mut self.resolved_theme,
            &mut self.palette,
        );
        if self.cancel_done.load(std::sync::atomic::Ordering::Acquire) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if should_cancel_standalone_close(self.cancelling, close_requested) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if let Some(pulse) = &mut self.raise_pulse {
            let action = pulse.step();
            apply_raise_action(ctx, action);
            if matches!(action, RaiseAction::RestoreNormal | RaiseAction::Done) {
                self.raise_pulse = None;
            }
        }

        while let Ok((from_conn, msg, res)) = self.opt_rx.try_recv() {
            self.ui_state.saving_options = false;
            match res {
                Ok(item) => {
                    if from_conn {
                        self.ui_state.connections_dirty = false;
                        self.ui_state.connections_feedback = Some((msg.to_string(), false));
                    } else {
                        self.ui_state.options_dirty = false;
                        self.ui_state.options_feedback = Some((msg.to_string(), false));
                    }
                    self.ui_state
                        .sync_from_item(&item.options, self.settings.general.max_connections);
                    self.model.upsert_item(item);
                }
                Err(err) => {
                    let fb = (format!("Save failed: {err}"), true);
                    if from_conn {
                        self.ui_state.connections_feedback = Some(fb);
                    } else {
                        self.ui_state.options_feedback = Some(fb);
                    }
                }
            }
        }

        let mut should_close = false;
        while let Ok(ev) = self.ev_rx.try_recv() {
            match ev {
                DaemonEvent::ClientUpdated(client) => self.client = client,
                DaemonEvent::SettingsLoaded(settings) => self.settings = settings,
                DaemonEvent::DownloadsLoaded(items) => {
                    self.model.sync_downloads(items);
                    if !self
                        .model
                        .get(&self.download_id)
                        .is_some_and(|v| v.item.status != PersistedStatus::Completed)
                    {
                        should_close = true;
                    }
                }
                DaemonEvent::Progress(frame) if frame.download_id == self.download_id => {
                    let (_, completed) = self.model.apply_progress(&frame);
                    if let Some(ref done_item) = completed {
                        if done_item.options.open_folder_on_complete {
                            open_folder(&done_item.dest_path);
                        }
                    }
                    if frame.status == "cancelled"
                        || frame.status == "completed"
                        || completed.is_some()
                    {
                        should_close = true;
                    }
                }
                DaemonEvent::Shutdown => should_close = true,
                _ => {}
            }
        }

        if should_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        let Some(view) = self.model.get(&self.download_id).cloned() else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        };
        self.ui_state
            .sync_from_item(&view.item.options, self.settings.general.max_connections);

        let title = format_progress_window_title(&view);
        if title != self.last_title {
            self.last_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }

        let actions = render_progress_contents(
            ctx,
            &view,
            &mut self.ui_state,
            &self.settings,
            &self.palette,
            &self.download_id,
            self.cancelling,
        );
        if let Some(url) = actions.copied_url {
            ctx.copy_text(url);
        }
        if let Some(path) = actions.open_folder {
            open_folder(&path);
        }
        if let Some((opts, from_conn, msg)) = actions.save_options {
            if !self.ui_state.saving_options {
                self.ui_state.saving_options = true;
                let client = self.client.clone();
                let id = self.download_id.clone();
                let tx = self.opt_tx.clone();
                let repaint_ctx = ctx.clone();
                self.rt.spawn(async move {
                    let res = client
                        .update_download_options(&id, &opts)
                        .await
                        .map_err(|err| err.to_string());
                    let _ = tx.send((from_conn, msg, res));
                    repaint_ctx.request_repaint();
                });
            }
        }
        if actions.pause && !self.cancelling {
            let client = self.client.clone();
            let id = self.download_id.clone();
            self.rt.spawn(async move {
                let _ = client.pause_download(&id).await;
            });
        }
        if actions.resume && !self.cancelling {
            let client = self.client.clone();
            let id = self.download_id.clone();
            self.rt.spawn(async move {
                let _ = client.resume_download(&id).await;
            });
        }
        if actions.cancel && !self.cancelling {
            self.cancelling = true;
            let client = self.client.clone();
            let id = self.download_id.clone();
            let done = Arc::clone(&self.cancel_done);
            let ctx_done = ctx.clone();
            self.rt.spawn(async move {
                let _ = client.cancel_download_with_options(&id, false).await;
                done.store(true, std::sync::atomic::Ordering::Release);
                ctx_done.request_repaint();
            });
            return;
        }
        if actions.close && !self.cancelling {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

struct StandaloneCompletionApp {
    rt: Arc<tokio::runtime::Runtime>,
    client: DaemonClient,
    item: DownloadItem,
    theme_pref: ThemePreference,
    resolved_theme: ResolvedTheme,
    palette: ThemePalette,
    never_show: bool,
    persisting_never_show: bool,
    persist_done: Arc<AtomicBool>,
}

impl StandaloneCompletionApp {
    fn begin_close(&mut self, ctx: &egui::Context, from_viewport_close: bool) {
        if should_cancel_standalone_close(self.persisting_never_show, from_viewport_close) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            return;
        }
        if self.persisting_never_show {
            return;
        }
        if self.never_show {
            self.persisting_never_show = true;
            if from_viewport_close {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            let client = self.client.clone();
            let done = Arc::clone(&self.persist_done);
            let repaint_ctx = ctx.clone();
            self.rt.spawn(async move {
                let _ = persist_disable_completion_dialog(&client).await;
                done.store(true, std::sync::atomic::Ordering::Release);
                repaint_ctx.request_repaint();
            });
        } else if !from_viewport_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for StandaloneCompletionApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        sync_system_theme_if_needed(
            ctx,
            self.theme_pref,
            &mut self.resolved_theme,
            &mut self.palette,
        );
        if self.persist_done.load(std::sync::atomic::Ordering::Acquire) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            self.begin_close(ctx, true);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.begin_close(ctx, false);
            return;
        }

        let palette = self.palette;
        let action = render_completion_window(ctx, &self.item, &mut self.never_show, &palette);

        if action != CompletionAction::None && !self.persisting_never_show {
            match action {
                CompletionAction::OpenFile => open_file(&self.item.dest_path),
                CompletionAction::OpenFolder => open_folder(&self.item.dest_path),
                CompletionAction::Close | CompletionAction::None => {}
            }
            self.begin_close(ctx, false);
        }
    }
}
