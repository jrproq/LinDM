use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use lindm_client::{
    detect_newly_started_ids, filter_view_ids, is_pausable_status, is_resumable_status,
    DaemonClient, DaemonEndpoint, DaemonEvent, DownloadTableModel,
};
use lindm_core::{PersistedStatus, Settings};
use tokio::sync::mpsc;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::cli::{StartupAction, TrayCliOptions};
use crate::icon::{generate_rgba_icon, ICON_SIZE};
use crate::instance::{
    is_instance_running, send_ui_command, try_bind_instance_with_commands, InstanceCommand,
    InstanceGuard, TRAY_INSTANCE_FILE, UI_INSTANCE_FILE,
};
use crate::shell::{spawn_ui, UiLaunchMode};
use crate::state::{should_tray_spawn_popup, AtomicFlagGuard, ProgressDispatchTracker};

#[derive(Clone, Copy)]
enum TrayMenuAction {
    Open,
    AddUrl,
    Settings,
    PauseAll,
    ResumeAll,
    Quit,
}

const TRAY_INIT_MAX_ATTEMPTS: usize = 40;

enum TrayUserEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    Daemon(Box<DaemonEvent>),
    ReleaseProgressClaim(String),
    RetryTrayInit,
    Exit,
}

pub fn run(opts: TrayCliOptions) -> anyhow::Result<()> {
    let Some(_instance_guard): Option<InstanceGuard> =
        try_bind_instance_with_commands(&opts.endpoint.config_dir, TRAY_INSTANCE_FILE, |_| {})?
    else {
        return Ok(());
    };

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .context("failed to initialize tray async runtime")?,
    );

    let event_loop = EventLoop::<TrayUserEvent>::with_user_event()
        .build()
        .context("failed to create Win32 event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);

    let proxy = event_loop.create_proxy();

    let tray_proxy = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |ev| {
        let _ = tray_proxy.send_event(TrayUserEvent::Tray(ev));
    }));

    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |ev| {
        let _ = menu_proxy.send_event(TrayUserEvent::Menu(ev));
    }));

    let (daemon_tx, mut daemon_rx) = mpsc::unbounded_channel();
    let loop_endpoint = opts.endpoint.clone();
    rt.spawn(async move {
        DaemonClient::run_events_loop_from_endpoint(loop_endpoint, None, true, daemon_tx).await;
    });

    let daemon_proxy = proxy.clone();
    rt.spawn(async move {
        while let Some(ev) = daemon_rx.recv().await {
            if daemon_proxy
                .send_event(TrayUserEvent::Daemon(Box::new(ev)))
                .is_err()
            {
                break;
            }
        }
    });

    let mut app = TrayApp {
        endpoint: opts.endpoint,
        rt,
        proxy,
        client: None,
        model: DownloadTableModel::default(),
        settings: Settings::default(),
        tray: None,
        tray_init_attempts: 0,
        last_tooltip_active: Some(0),
        refresh_in_flight: Arc::new(AtomicBool::new(false)),
        progress_dispatch: ProgressDispatchTracker::default(),
        menu_actions: HashMap::new(),
        quitting: false,
    };

    event_loop
        .run_app(&mut app)
        .context("tray event loop failed")?;
    Ok(())
}

struct TrayApp {
    endpoint: DaemonEndpoint,
    rt: Arc<tokio::runtime::Runtime>,
    proxy: EventLoopProxy<TrayUserEvent>,
    client: Option<DaemonClient>,
    model: DownloadTableModel,
    settings: Settings,
    tray: Option<TrayIcon>,
    tray_init_attempts: usize,
    last_tooltip_active: Option<usize>,
    refresh_in_flight: Arc<AtomicBool>,
    progress_dispatch: ProgressDispatchTracker,
    menu_actions: HashMap<MenuId, TrayMenuAction>,
    quitting: bool,
}

impl TrayApp {
    fn open_or_focus_ui(&self) {
        let endpoint = self.endpoint.clone();
        self.rt.spawn_blocking(move || {
            if !send_ui_command(&endpoint.config_dir, InstanceCommand::Focus) {
                let _ = spawn_ui(&endpoint, UiLaunchMode::Normal);
            }
        });
    }

    fn open_ui_with_action(&self, action: StartupAction) {
        let cmd = match action {
            StartupAction::AddUrl => InstanceCommand::OpenAddUrl,
            StartupAction::Settings => InstanceCommand::OpenSettings,
        };
        let endpoint = self.endpoint.clone();
        self.rt.spawn_blocking(move || {
            if !send_ui_command(&endpoint.config_dir, cmd) {
                let _ = spawn_ui(&endpoint, UiLaunchMode::Action(action));
            }
        });
    }

    fn update_tooltip(&mut self) {
        let Some(tray) = &self.tray else {
            return;
        };
        let active = self.model.active_count();
        if self.last_tooltip_active == Some(active) {
            return;
        }
        self.last_tooltip_active = Some(active);
        let text = if active == 0 {
            "LinDM".to_string()
        } else {
            format!("LinDM ({active} active)")
        };
        let _ = tray.set_tooltip(Some(text));
    }

    fn maybe_spawn_completion(&self, download_id: &str) {
        if !self.settings.general.show_completion_dialog {
            return;
        }
        let endpoint = self.endpoint.clone();
        let id = download_id.to_string();
        self.rt.spawn_blocking(move || {
            let ui_open = is_instance_running(&endpoint.config_dir, UI_INSTANCE_FILE);
            if should_tray_spawn_popup(true, ui_open) {
                let _ = spawn_ui(&endpoint, UiLaunchMode::Completed(&id));
            }
        });
    }

    fn maybe_spawn_progress(&mut self, download_id: &str) {
        if !self.settings.general.show_progress_window
            || !self.progress_dispatch.claim_once(download_id)
        {
            return;
        }
        let endpoint = self.endpoint.clone();
        let id = download_id.to_string();
        let proxy = self.proxy.clone();
        self.rt.spawn_blocking(move || {
            let ui_open = is_instance_running(&endpoint.config_dir, UI_INSTANCE_FILE);
            let spawned = should_tray_spawn_popup(true, ui_open)
                && spawn_ui(&endpoint, UiLaunchMode::Progress(&id)).is_ok();
            if !spawned {
                let _ = proxy.send_event(TrayUserEvent::ReleaseProgressClaim(id));
            }
        });
    }

    fn run_all(&self, pause: bool) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let pred = if pause {
            is_pausable_status
        } else {
            is_resumable_status
        };
        let ids = filter_view_ids(self.model.iter(), pred);
        self.rt.spawn(async move {
            for id in ids {
                if pause {
                    let _ = client.pause_download(&id).await;
                } else {
                    let _ = client.resume_download(&id).await;
                }
            }
        });
    }

    fn quit_all(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        let client = self.client.clone();
        let endpoint = self.endpoint.clone();
        let proxy = self.proxy.clone();
        self.rt.spawn(async move {
            DaemonClient::shutdown_if_running(client, endpoint).await;
            let _ = proxy.send_event(TrayUserEvent::Exit);
        });
    }

    fn refresh_downloads(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(guard) = AtomicFlagGuard::try_acquire(&self.refresh_in_flight) else {
            return;
        };
        let proxy = self.proxy.clone();
        self.rt.spawn(async move {
            let _guard = guard;
            let res = client.list_downloads().await;
            drop(_guard);
            if let Ok(items) = res {
                let _ = proxy.send_event(TrayUserEvent::Daemon(Box::new(
                    DaemonEvent::DownloadsLoaded(items),
                )));
            }
        });
    }
    fn try_init_tray(&mut self) -> bool {
        if self.tray.is_some() {
            return true;
        }

        let menu = Menu::new();
        let open_item = MenuItem::new("Open LinDM", true, None);
        let add_url_item = MenuItem::new("Add URL...", true, None);
        let settings_item = MenuItem::new("Settings...", true, None);
        let pause_item = MenuItem::new("Pause All", true, None);
        let resume_item = MenuItem::new("Resume All", true, None);
        let quit_item = MenuItem::new("Quit LinDM", true, None);
        let sep1 = PredefinedMenuItem::separator();
        let sep2 = PredefinedMenuItem::separator();

        if menu
            .append_items(&[
                &open_item,
                &add_url_item,
                &settings_item,
                &sep1,
                &pause_item,
                &resume_item,
                &sep2,
                &quit_item,
            ])
            .is_err()
        {
            return false;
        }

        let menu_actions: HashMap<MenuId, TrayMenuAction> = [
            (open_item.id().clone(), TrayMenuAction::Open),
            (add_url_item.id().clone(), TrayMenuAction::AddUrl),
            (settings_item.id().clone(), TrayMenuAction::Settings),
            (pause_item.id().clone(), TrayMenuAction::PauseAll),
            (resume_item.id().clone(), TrayMenuAction::ResumeAll),
            (quit_item.id().clone(), TrayMenuAction::Quit),
        ]
        .into_iter()
        .collect();

        let Ok(icon) = Icon::from_rgba(generate_rgba_icon(), ICON_SIZE, ICON_SIZE) else {
            return false;
        };

        let Ok(tray) = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("LinDM")
            .with_icon(icon)
            .build()
        else {
            return false;
        };

        self.menu_actions = menu_actions;
        self.tray = Some(tray);
        self.last_tooltip_active = None;
        self.update_tooltip();
        true
    }

    fn schedule_tray_init_retry(&mut self) {
        if self.quitting || self.tray.is_some() || self.tray_init_attempts >= TRAY_INIT_MAX_ATTEMPTS
        {
            return;
        }
        self.tray_init_attempts += 1;
        // Explorer's Shell_TrayWnd may not be initialized yet at Windows sign-in.
        let delay_ms = (500u64.saturating_mul(self.tray_init_attempts.min(4) as u64)).min(2_000);
        let proxy = self.proxy.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            let _ = proxy.send_event(TrayUserEvent::RetryTrayInit);
        });
    }
}

impl ApplicationHandler<TrayUserEvent> for TrayApp {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {
        if self.tray.is_some() {
            return;
        }
        if !self.try_init_tray() {
            self.schedule_tray_init_retry();
        }
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        _event: WindowEvent,
    ) {
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: TrayUserEvent) {
        match event {
            TrayUserEvent::Tray(TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }) => {
                self.open_or_focus_ui();
            }
            TrayUserEvent::Tray(_) => {}
            TrayUserEvent::Menu(menu_ev) => {
                if let Some(action) = self.menu_actions.get(menu_ev.id()).copied() {
                    match action {
                        TrayMenuAction::Open => self.open_or_focus_ui(),
                        TrayMenuAction::AddUrl => self.open_ui_with_action(StartupAction::AddUrl),
                        TrayMenuAction::Settings => {
                            self.open_ui_with_action(StartupAction::Settings);
                        }
                        TrayMenuAction::PauseAll => self.run_all(true),
                        TrayMenuAction::ResumeAll => self.run_all(false),
                        TrayMenuAction::Quit => self.quit_all(),
                    }
                }
            }
            TrayUserEvent::Daemon(ev) => match *ev {
                DaemonEvent::ClientUpdated(client) => {
                    self.client = Some(client);
                }
                DaemonEvent::SettingsLoaded(settings) => {
                    self.settings = settings;
                }
                DaemonEvent::DownloadsLoaded(items) => {
                    let was_initialized = self.model.is_initialized();
                    let prev_ids: HashSet<String> =
                        self.model.iter().map(|v| v.item.id.clone()).collect();
                    let newly_started =
                        detect_newly_started_ids(was_initialized, &prev_ids, &items);
                    let completed = self.model.sync_downloads(items);
                    let active_ids: HashSet<String> = self
                        .model
                        .iter()
                        .filter(|v| v.item.status != PersistedStatus::Completed)
                        .map(|v| v.item.id.clone())
                        .collect();
                    self.progress_dispatch.retain_existing(&active_ids);
                    self.update_tooltip();
                    for id in newly_started {
                        self.maybe_spawn_progress(&id);
                    }
                    for item in completed {
                        self.progress_dispatch.release(&item.id);
                        self.maybe_spawn_completion(&item.id);
                    }
                }
                DaemonEvent::Progress(frame) => {
                    let (needs_refresh, completed) = self.model.apply_progress(&frame);
                    if frame.status == "cancelled" {
                        self.progress_dispatch.release(&frame.download_id);
                    }
                    self.update_tooltip();
                    if needs_refresh {
                        self.refresh_downloads();
                    }
                    if let Some(item) = completed {
                        self.progress_dispatch.release(&item.id);
                        self.maybe_spawn_completion(&item.id);
                    }
                }
                DaemonEvent::Shutdown => {
                    self.tray = None;
                    event_loop.exit();
                }
                DaemonEvent::PairingRequested(_) => {
                    self.open_or_focus_ui();
                }
                DaemonEvent::Connected | DaemonEvent::Disconnected(_) => {}
            },
            TrayUserEvent::ReleaseProgressClaim(id) => {
                self.progress_dispatch.release(&id);
            }
            TrayUserEvent::RetryTrayInit => {
                if !self.quitting && !self.try_init_tray() {
                    self.schedule_tray_init_retry();
                }
            }
            TrayUserEvent::Exit => {
                self.tray = None;
                event_loop.exit();
            }
        }
    }
}
