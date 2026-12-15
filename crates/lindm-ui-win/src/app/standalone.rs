use super::*;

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
            .with_inner_size([480.0, 210.0])
            .with_resizable(false)
            .with_icon(app_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "Download Complete",
        native_options,
        Box::new(move |cc| {
            install_windows_fonts(&cc.egui_ctx);
            let theme_pref = load_theme_preference(&config_dir);
            let (_resolved, palette) = apply_theme(&cc.egui_ctx, theme_pref);
            Ok(Box::new(StandaloneCompletionApp {
                rt,
                client,
                item,
                palette,
                never_show: false,
                persisted_never_show: false,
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
        anyhow::Ok(Some((client, item)))
    })?;

    let Some((client, item)) = loaded else {
        return Ok(());
    };
    if !should_standalone_progress_run(&endpoint.config_dir) {
        return Ok(());
    }

    let view = DownloadView::from_item(item);
    let initial_title = format_progress_window_title(&view);
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(initial_title.clone())
            .with_inner_size([PROGRESS_WINDOW_WIDTH, PROGRESS_WINDOW_HEIGHT])
            .with_min_inner_size([PROGRESS_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_MIN_HEIGHT])
            .with_resizable(true)
            .with_visible(true)
            .with_window_level(egui::WindowLevel::AlwaysOnTop)
            .with_icon(app_icon()),
        ..Default::default()
    };

    let app_title = initial_title.clone();
    eframe::run_native(
        &app_title,
        native_options,
        Box::new(move |cc| {
            install_windows_fonts(&cc.egui_ctx);
            let theme_pref = load_theme_preference(&endpoint.config_dir);
            let (_resolved, palette) = apply_theme(&cc.egui_ctx, theme_pref);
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

            let mut model = DownloadTableModel::default();
            model.upsert_item(view.item);
            Ok(Box::new(StandaloneProgressApp {
                rt,
                client,
                download_id,
                ev_rx,
                model,
                palette,
                last_title: initial_title,
                raise_pulse: Some(RaisePulse::start()),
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
        let ids = self.progress_window_ids.clone();
        let palette = self.palette;
        let mut to_close: Vec<String> = Vec::new();
        let mut to_pause: Vec<String> = Vec::new();
        let mut to_resume: Vec<String> = Vec::new();
        let mut to_cancel: Vec<String> = Vec::new();
        let mut copied_url: Option<String> = None;

        for id in ids {
            let Some(view) = self.model.get(&id).cloned() else {
                to_close.push(id);
                continue;
            };
            if view.item.status == PersistedStatus::Completed {
                to_close.push(id);
                continue;
            }
            let raise_action = self
                .progress_raise_pulses
                .get_mut(&id)
                .map(RaisePulse::step);
            let window_level = if raise_action == Some(RaiseAction::RaiseTopmost) {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            };
            let title = format_progress_window_title(&view);
            let vp_id = egui::ViewportId::from_hash_of(("lindm_progress_vp", &id));
            let builder = egui::ViewportBuilder::default()
                .with_title(title)
                .with_inner_size([PROGRESS_WINDOW_WIDTH, PROGRESS_WINDOW_HEIGHT])
                .with_min_inner_size([PROGRESS_WINDOW_MIN_WIDTH, PROGRESS_WINDOW_MIN_HEIGHT])
                .with_resizable(true)
                .with_visible(true)
                .with_window_level(window_level);

            ctx.show_viewport_immediate(vp_id, builder, |vp_ctx, _class| {
                if let Some(action) = raise_action {
                    apply_raise_action(vp_ctx, action);
                    if action == RaiseAction::RaiseTopmost {
                        ctx.request_repaint_after(RAISE_PULSE_INTERVAL);
                    }
                }
                let actions = render_progress_contents(vp_ctx, &view, &palette, &id);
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
            });

            if matches!(
                raise_action,
                Some(RaiseAction::RestoreNormal | RaiseAction::Done)
            ) {
                self.progress_raise_pulses.remove(&id);
            }
        }

        if let Some(url) = copied_url {
            ctx.copy_text(url);
            self.status_text = "URL copied to clipboard".to_string();
        }
        if !to_close.is_empty() {
            self.progress_window_ids.retain(|id| !to_close.contains(id));
            for id in &to_close {
                self.progress_raise_pulses.remove(id);
            }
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

#[derive(Default)]
struct ProgressActions {
    close: bool,
    pause: bool,
    resume: bool,
    cancel: bool,
    copied_url: Option<String>,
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

fn render_progress_contents(
    vp_ctx: &egui::Context,
    view: &DownloadView,
    palette: &ThemePalette,
    id: &str,
) -> ProgressActions {
    let mut actions = ProgressActions::default();
    if vp_ctx.input(|i| i.viewport().close_requested())
        || vp_ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        actions.close = true;
        return actions;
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
            ui.horizontal(|ui| {
                let is_active = is_pausable_status(view.item.status);
                let toggle_label = if is_active { "Pause" } else { "Resume" };
                if ui.add(secondary_button(toggle_label)).clicked() {
                    if is_active {
                        actions.pause = true;
                    } else {
                        actions.resume = true;
                    }
                }
                if ui.add(secondary_button("Cancel")).clicked() {
                    actions.cancel = true;
                }
            });
        });

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(palette.surface.to_color32())
                .inner_margin(egui::Margin::same(PROGRESS_BODY_MARGIN)),
        )
        .show(vp_ctx, |ui| {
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
                                let url_w = (ui.available_width() - 68.0).max(180.0);
                                ui.add_sized(
                                    [url_w, 20.0],
                                    egui::Label::new(&view.item.url).truncate(),
                                )
                                .on_hover_text(&view.item.url);
                                if ui.add(secondary_button("Copy")).clicked() {
                                    actions.copied_url = Some(view.item.url.clone());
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
                                palette.accent.to_color32(),
                            );
                        }
                    } else {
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
                            palette.accent.to_color32(),
                        );
                        vp_ctx.request_repaint_after(Duration::from_millis(33));
                    }

                    ui.add_space(PROGRESS_SECTION_GAP_SEGMENTS);
                    ui.label(
                        egui::RichText::new(format!("Segments: {}", view.item.segments.len()))
                            .small()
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
                            palette.accent.to_color32()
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
                        egui::Stroke::new(1.0_f32, palette.border_subtle.to_color32()),
                        egui::StrokeKind::Inside,
                    );
                });
        });

    actions
}

struct StandaloneProgressApp {
    rt: Arc<tokio::runtime::Runtime>,
    client: DaemonClient,
    download_id: String,
    ev_rx: mpsc::UnboundedReceiver<DaemonEvent>,
    model: DownloadTableModel,
    palette: ThemePalette,
    last_title: String,
    raise_pulse: Option<RaisePulse>,
    cancelling: bool,
    cancel_done: Arc<AtomicBool>,
}

impl eframe::App for StandaloneProgressApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.cancel_done.load(std::sync::atomic::Ordering::Acquire) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if let Some(pulse) = &mut self.raise_pulse {
            let action = pulse.step();
            apply_raise_action(ctx, action);
            if matches!(action, RaiseAction::RestoreNormal | RaiseAction::Done) {
                self.raise_pulse = None;
            }
        }

        let mut should_close = false;
        while let Ok(ev) = self.ev_rx.try_recv() {
            match ev {
                DaemonEvent::ClientUpdated(client) => self.client = client,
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

        let title = format_progress_window_title(&view);
        if title != self.last_title {
            self.last_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }

        let actions = render_progress_contents(ctx, &view, &self.palette, &self.download_id);
        if let Some(url) = actions.copied_url {
            ctx.copy_text(url);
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CompletionAction {
    None,
    Close,
    OpenFile,
    OpenFolder,
}

pub(super) fn render_completion_contents(
    ui: &mut egui::Ui,
    item: &DownloadItem,
    never_show: &mut bool,
    palette: &ThemePalette,
) -> CompletionAction {
    ui.label(egui::RichText::new(&item.filename).strong().size(15.0));
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new(completion_dialog_subtitle(item))
            .color(palette.text_muted.to_color32()),
    );
    ui.add_space(10.0);
    ui.checkbox(never_show, "Never show this again");
    ui.add_space(12.0);
    let mut action = CompletionAction::None;
    ui.horizontal(|ui| {
        if ui.add(primary_button("Open File", palette)).clicked() {
            action = CompletionAction::OpenFile;
        }
        if ui.add(secondary_button("Open Folder")).clicked() {
            action = CompletionAction::OpenFolder;
        }
        if ui.add(secondary_button("Close")).clicked() {
            action = CompletionAction::Close;
        }
    });
    action
}

struct StandaloneCompletionApp {
    rt: Arc<tokio::runtime::Runtime>,
    client: DaemonClient,
    item: DownloadItem,
    palette: ThemePalette,
    never_show: bool,
    persisted_never_show: bool,
}

impl StandaloneCompletionApp {
    fn persist_never_show_if_checked(&mut self) {
        if self.never_show && !self.persisted_never_show {
            self.persisted_never_show = true;
            let _ = self
                .rt
                .block_on(persist_disable_completion_dialog(&self.client));
        }
    }
}

impl eframe::App for StandaloneCompletionApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) {
            self.persist_never_show_if_checked();
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.persist_never_show_if_checked();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        let palette = self.palette;
        let mut action = CompletionAction::None;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(palette.surface.to_color32())
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ctx, |ui| {
                action = render_completion_contents(ui, &self.item, &mut self.never_show, &palette);
            });

        if action != CompletionAction::None {
            self.persist_never_show_if_checked();
            match action {
                CompletionAction::OpenFile => open_file(&self.item.dest_path),
                CompletionAction::OpenFolder => open_folder(&self.item.dest_path),
                CompletionAction::Close | CompletionAction::None => {}
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
