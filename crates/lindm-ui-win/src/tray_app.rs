use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use anyhow::Context;
use lindm_client::{DaemonClient, DaemonEndpoint, DaemonEvent, DownloadTableModel};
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
    bind_instance, focus_existing_ui, is_instance_running, send_ui_command, InstanceCommand,
    InstanceGuard, TRAY_INSTANCE_FILE, UI_INSTANCE_FILE,
};
use crate::shell::{ensure_daemon_running, spawn_ui, spawn_ui_progress, spawn_ui_with_action};
use crate::state::{
    detect_newly_started_ids, should_tray_spawn_completion, should_tray_spawn_progress,
    AtomicFlagGuard,
};

enum TrayUserEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    Daemon(Box<DaemonEvent>),
    Exit,
}

pub fn run(opts: TrayCliOptions) -> anyhow::Result<()> {
    if is_instance_running(&opts.endpoint.config_dir, TRAY_INSTANCE_FILE) {
        return Ok(());
    }
    let _instance_guard: InstanceGuard =
        bind_instance(&opts.endpoint.config_dir, TRAY_INSTANCE_FILE, || {})?;

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .context("failed to initialize tray async runtime")?,
    );

    let initial_client = rt.block_on(ensure_daemon_running(&opts.endpoint));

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
    let loop_client = initial_client.clone();
    rt.spawn(async move {
        DaemonClient::run_events_loop_from_endpoint(loop_endpoint, loop_client, daemon_tx).await;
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
        client: initial_client,
        model: DownloadTableModel::default(),
        settings: Settings::default(),
        tray: None,
        last_tooltip_active: Some(0),
        refresh_in_flight: Arc::new(AtomicBool::new(false)),
        open_id: None,
        add_url_id: None,
        settings_id: None,
        pause_all_id: None,
        resume_all_id: None,
        quit_id: None,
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
    last_tooltip_active: Option<usize>,
    refresh_in_flight: Arc<AtomicBool>,
    open_id: Option<MenuId>,
    add_url_id: Option<MenuId>,
    settings_id: Option<MenuId>,
    pause_all_id: Option<MenuId>,
    resume_all_id: Option<MenuId>,
    quit_id: Option<MenuId>,
    quitting: bool,
}

impl TrayApp {
    fn open_or_focus_ui(&self) {
        if !focus_existing_ui(&self.endpoint.config_dir) {
            let _ = spawn_ui(&self.endpoint, None);
        }
    }

    fn open_ui_with_action(&self, action: StartupAction) {
        let cmd = match action {
            StartupAction::AddUrl => InstanceCommand::OpenAddUrl,
            StartupAction::Settings => InstanceCommand::OpenSettings,
        };
        if !send_ui_command(&self.endpoint.config_dir, cmd) {
            let _ = spawn_ui_with_action(&self.endpoint, None, Some(action));
        }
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
        let ui_open = is_instance_running(&self.endpoint.config_dir, UI_INSTANCE_FILE);
        if should_tray_spawn_completion(self.settings.general.show_completion_dialog, ui_open) {
            let _ = spawn_ui(&self.endpoint, Some(download_id));
        }
    }

    fn maybe_spawn_progress(&self, download_id: &str) {
        let ui_open = is_instance_running(&self.endpoint.config_dir, UI_INSTANCE_FILE);
        if should_tray_spawn_progress(self.settings.general.show_progress_window, ui_open) {
            let _ = spawn_ui_progress(&self.endpoint, download_id);
        }
    }

    fn pause_all(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let ids: Vec<String> = self
            .model
            .iter()
            .filter(|v| {
                matches!(
                    v.item.status,
                    PersistedStatus::Downloading | PersistedStatus::Queued
                )
            })
            .map(|v| v.item.id.clone())
            .collect();
        self.rt.spawn(async move {
            for id in ids {
                let _ = client.pause_download(&id).await;
            }
        });
    }

    fn resume_all(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let ids: Vec<String> = self
            .model
            .iter()
            .filter(|v| {
                matches!(
                    v.item.status,
                    PersistedStatus::Paused | PersistedStatus::Failed
                )
            })
            .map(|v| v.item.id.clone())
            .collect();
        self.rt.spawn(async move {
            for id in ids {
                let _ = client.resume_download(&id).await;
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
            let resolved = match client {
                Some(c) => Some(c),
                None => DaemonClient::try_connect_existing(endpoint)
                    .await
                    .ok()
                    .flatten(),
            };
            if let Some(c) = resolved {
                let _ = c.shutdown_daemon().await;
            }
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
}

impl ApplicationHandler<TrayUserEvent> for TrayApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.tray.is_some() {
            return;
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
            event_loop.exit();
            return;
        }

        self.open_id = Some(open_item.id().clone());
        self.add_url_id = Some(add_url_item.id().clone());
        self.settings_id = Some(settings_item.id().clone());
        self.pause_all_id = Some(pause_item.id().clone());
        self.resume_all_id = Some(resume_item.id().clone());
        self.quit_id = Some(quit_item.id().clone());

        let Ok(icon) = Icon::from_rgba(generate_rgba_icon(), ICON_SIZE, ICON_SIZE) else {
            event_loop.exit();
            return;
        };

        let Ok(tray) = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("LinDM")
            .with_icon(icon)
            .build()
        else {
            event_loop.exit();
            return;
        };

        self.tray = Some(tray);
        self.update_tooltip();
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
                let id = menu_ev.id();
                if self.open_id.as_ref() == Some(id) {
                    self.open_or_focus_ui();
                } else if self.add_url_id.as_ref() == Some(id) {
                    self.open_ui_with_action(StartupAction::AddUrl);
                } else if self.settings_id.as_ref() == Some(id) {
                    self.open_ui_with_action(StartupAction::Settings);
                } else if self.pause_all_id.as_ref() == Some(id) {
                    self.pause_all();
                } else if self.resume_all_id.as_ref() == Some(id) {
                    self.resume_all();
                } else if self.quit_id.as_ref() == Some(id) {
                    self.quit_all();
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
                    self.update_tooltip();
                    for id in newly_started {
                        self.maybe_spawn_progress(&id);
                    }
                    for item in completed {
                        self.maybe_spawn_completion(&item.id);
                    }
                }
                DaemonEvent::Progress(frame) => {
                    let (needs_refresh, completed) = self.model.apply_progress(&frame);
                    self.update_tooltip();
                    if needs_refresh {
                        self.refresh_downloads();
                    }
                    if let Some(item) = completed {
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
            TrayUserEvent::Exit => {
                self.tray = None;
                event_loop.exit();
            }
        }
    }
}
