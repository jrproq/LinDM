#![forbid(unsafe_code)]
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod bridge;
mod completion_window;
mod dialogs;
mod downloads;
mod instance;
mod notifications;
mod progress_window;
mod settings;
mod settings_dialogs;
mod sidebar;
mod theme;
mod titlebar;
mod tray;
#[cfg(test)]
mod ui_tests;
mod window_bounds;

use std::borrow::Cow;
#[cfg(test)]
use std::cell::Cell;
use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

use anyhow::bail;
use gpui_kit::assets::icon_assets;
use gpui_kit::component::dialog::DialogId;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme as _, ThemeMode, VirtualListScrollHandle, WindowExt as _,
};
use gpui_kit::{
    actions, px, size, AnyWindowHandle, App, AppContext as _, AssetSource, ClipboardItem, Context,
    DisplayId, Entity, FocusHandle, Focusable as _, Global, InteractiveElement as _, IntoElement,
    KeyBinding, ParentElement as _, PathPromptOptions, Pixels, QuitMode, Render, Result,
    SharedString, Size, Styled as _, Subscription, Task, WeakEntity, Window, WindowId,
};
use rustdownload_client::{
    clipboard_download_url, filter_view_ids, is_pausable_status, is_resumable_status,
    load_ui_scale_percent, load_ui_theme, run_daemon_check, save_ui_theme, CreateDownloadRequest,
    DaemonEndpoint, DaemonEvent, DownloadItem, EndpointArgs, QueueFilter, SortColumn, UiTheme,
};
use rustdownload_core::{
    clamp_ui_scale_percent, step_ui_scale_percent, DownloadOptions, PersistedStatus, Settings,
    UI_SCALE_AUTO,
};
use tokio::sync::mpsc;

use crate::bridge::{
    open_destination_folder, open_downloaded_file, BridgeEvent, BridgeState, DaemonBridge,
    FileTypeFilter, UpdateCheckState,
};
use crate::completion_window::CompletionWindowView;
use crate::instance::{acquire_or_wake_existing, InstanceCommand};
use crate::progress_window::ProgressWindowView;
use crate::settings::SettingsViewState;
use crate::theme::{
    apply_rustdownload_theme, apply_ui_scale_to_theme, detect_startup_auto_ui_scale,
    detect_startup_system_theme_mode, effective_ui_scale, effective_ui_scale_percent,
    resolve_theme_mode_with_override, scaled_rem_size,
};
use crate::tray::{SystemTray, TrayCommand};
use crate::window_bounds::{
    center_x11_window_if_applicable, completion_window_options, main_window_options,
    progress_window_options, scaled_window_dimensions, COMPLETION_WINDOW_MIN,
    COMPLETION_WINDOW_TARGET, MAIN_WINDOW_MIN, MAIN_WINDOW_TARGET, PROGRESS_WINDOW_MIN,
    PROGRESS_WINDOW_TARGET,
};

const INTER_REGULAR: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");
const INTER_MEDIUM: &[u8] = include_bytes!("../assets/fonts/Inter-Medium.ttf");
const INTER_SEMIBOLD: &[u8] = include_bytes!("../assets/fonts/Inter-SemiBold.ttf");
const INTER_BOLD: &[u8] = include_bytes!("../assets/fonts/Inter-Bold.ttf");

#[cfg(target_os = "macos")]
const ADD_SHORTCUT_KEY: &str = "cmd-n";
#[cfg(not(target_os = "macos"))]
const ADD_SHORTCUT_KEY: &str = "ctrl-n";

#[cfg(target_os = "macos")]
const SEARCH_SHORTCUT_KEY: &str = "cmd-f";
#[cfg(not(target_os = "macos"))]
const SEARCH_SHORTCUT_KEY: &str = "ctrl-f";

#[cfg(target_os = "macos")]
const PASTE_SHORTCUT_KEY: &str = "cmd-v";
#[cfg(not(target_os = "macos"))]
const PASTE_SHORTCUT_KEY: &str = "ctrl-v";

#[cfg(target_os = "macos")]
const SETTINGS_SHORTCUT_KEY: &str = "cmd-p";
#[cfg(not(target_os = "macos"))]
const SETTINGS_SHORTCUT_KEY: &str = "ctrl-p";

#[cfg(target_os = "macos")]
const QUIT_SHORTCUT_KEY: &str = "cmd-q";
#[cfg(not(target_os = "macos"))]
const QUIT_SHORTCUT_KEY: &str = "ctrl-q";

#[cfg(target_os = "macos")]
const ZOOM_IN_EQ_SHORTCUT_KEY: &str = "cmd-=";
#[cfg(not(target_os = "macos"))]
const ZOOM_IN_EQ_SHORTCUT_KEY: &str = "ctrl-=";

#[cfg(target_os = "macos")]
const ZOOM_IN_PLUS_SHORTCUT_KEY: &str = "cmd-+";
#[cfg(not(target_os = "macos"))]
const ZOOM_IN_PLUS_SHORTCUT_KEY: &str = "ctrl-+";

#[cfg(target_os = "macos")]
const ZOOM_IN_SHIFT_EQ_SHORTCUT_KEY: &str = "cmd-shift-=";
#[cfg(not(target_os = "macos"))]
const ZOOM_IN_SHIFT_EQ_SHORTCUT_KEY: &str = "ctrl-shift-=";

#[cfg(target_os = "macos")]
const ZOOM_OUT_SHORTCUT_KEY: &str = "cmd--";
#[cfg(not(target_os = "macos"))]
const ZOOM_OUT_SHORTCUT_KEY: &str = "ctrl--";

#[cfg(target_os = "macos")]
const ZOOM_RESET_SHORTCUT_KEY: &str = "cmd-0";
#[cfg(not(target_os = "macos"))]
const ZOOM_RESET_SHORTCUT_KEY: &str = "ctrl-0";

icon_assets!(
    RustdownloadLucideIcons,
    [
        Activity,
        Archive,
        ArrowDown,
        ArrowLeft,
        ArrowUp,
        ArrowUpDown,
        Bell,
        Check,
        CircleAlert,
        CircleCheck,
        Compass,
        Copy,
        Disc,
        Download,
        ExternalLink,
        File,
        FileText,
        Film,
        Folder,
        FolderOpen,
        Globe,
        Image,
        Inbox,
        Info,
        Layers,
        Moon,
        Music,
        Pause,
        Play,
        Plus,
        RotateCcw,
        Search,
        Settings,
        SlidersHorizontal,
        Sun,
        Terminal,
        Trash,
        X,
    ]
);

#[derive(Clone, Copy, Default)]
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Ok(Some(bytes)) = RustdownloadLucideIcons.load(path) {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = RustdownloadLucideIcons.list(path)?;
        items.extend(gpui_kit::assets::Assets.list(path)?);
        Ok(items)
    }
}

actions!(
    rustdownload,
    [
        OpenAddDialog,
        FocusSearch,
        PasteUrl,
        EscapeAction,
        ToggleSettings,
        QuitApp,
        ZoomIn,
        ZoomOut,
        ZoomReset
    ]
);

struct CliOptions {
    endpoint: DaemonEndpoint,
    check_only: bool,
    start_minimized: bool,
}

fn parse_cli_options() -> anyhow::Result<CliOptions> {
    parse_cli_options_from(std::env::args().skip(1))
}

fn parse_cli_options_from<I>(args: I) -> anyhow::Result<CliOptions>
where
    I: IntoIterator<Item = String>,
{
    let mut endpoint_args = EndpointArgs::from_env()?;
    let mut check_only = false;
    let mut start_minimized = false;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if endpoint_args.try_consume(&arg, &mut iter)? {
            continue;
        }
        match arg.as_str() {
            "--check" => {
                check_only = true;
            }
            "--minimized" => {
                start_minimized = true;
            }
            other => bail!("unknown argument `{other}`"),
        }
    }

    let (endpoint, _) = endpoint_args.resolve()?;
    Ok(CliOptions {
        endpoint,
        check_only,
        start_minimized,
    })
}

const SCALE_SAVE_DEBOUNCE: Duration = Duration::from_millis(300);

fn register_embedded_fonts(cx: &App) {
    let fonts = vec![
        Cow::Borrowed(INTER_REGULAR),
        Cow::Borrowed(INTER_MEDIUM),
        Cow::Borrowed(INTER_SEMIBOLD),
        Cow::Borrowed(INTER_BOLD),
    ];
    let _ = cx.text_system().add_fonts(fonts);
}

fn activate_window_foreground(window: &mut Window, cx: &mut App) {
    window.activate_window();
    cx.activate(true);
}

#[derive(Debug, Clone, Copy)]
pub struct StartupUiPrefs {
    pub theme: UiTheme,
    pub scale_percent: u16,
    pub auto_scale: f32,
    pub linux_system_theme: Option<ThemeMode>,
}

/// Retains a strong reference to `AppCore` in GPUI globals so closing the last
/// window (or starting with `--minimized`) does not drop `AppCore` and its tray handle.
struct AppCoreOwner {
    _core: Entity<AppCore>,
}

impl Global for AppCoreOwner {}

/// Application-wide state owner that outlives the main window when closed to tray.
pub struct AppCore {
    pub bridge: DaemonBridge,
    pub state: BridgeState,
    pub ui_theme: UiTheme,
    pub ui_scale_percent: u16,
    auto_ui_scale: f32,
    linux_system_theme: Option<ThemeMode>,
    settings_revision: u64,
    in_flight_settings_saves: usize,
    pending_scale_save_task: Option<Task<()>>,
    active_pairing_dialog: Option<(String, DialogId)>,
    main_window: Option<(AnyWindowHandle, WeakEntity<AppShell>)>,
    progress_windows: HashMap<String, (AnyWindowHandle, WeakEntity<ProgressWindowView>)>,
    completion_windows: HashMap<String, AnyWindowHandle>,
    tray: Option<SystemTray>,
    last_tray_active_count: Option<usize>,
    quitting: bool,
    #[cfg(test)]
    pub last_dispatched_tray_command: Option<TrayCommand>,
    #[cfg(test)]
    pub last_bulk_pause_ids: Vec<String>,
    #[cfg(test)]
    pub last_bulk_resume_ids: Vec<String>,
    #[cfg(test)]
    pub scale_save_dispatches: usize,
    _event_task: Task<()>,
    _command_task: Task<()>,
    _window_closed_sub: Subscription,
}

impl AppCore {
    pub fn new(
        endpoint: DaemonEndpoint,
        bridge: DaemonBridge,
        mut bridge_rx: mpsc::UnboundedReceiver<BridgeEvent>,
        mut cmd_rx: mpsc::UnboundedReceiver<TrayCommand>,
        ui_prefs: StartupUiPrefs,
        tray: Option<SystemTray>,
        cx: &mut Context<Self>,
    ) -> Self {
        let event_task = cx.spawn(async move |this, cx| {
            const MAX_BATCH: usize = 64;
            let mut batch = Vec::with_capacity(8);
            while let Some(first) = bridge_rx.recv().await {
                batch.clear();
                batch.push(first);
                while batch.len() < MAX_BATCH {
                    match bridge_rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                let keep_going = this.update(cx, |core, cx| {
                    core.handle_bridge_events(batch.drain(..), cx);
                });
                if keep_going.is_err() {
                    break;
                }
            }
        });

        let command_task = cx.spawn(async move |this, cx| {
            while let Some(cmd) = cmd_rx.recv().await {
                let keep_going = this.update(cx, |core, cx| {
                    core.handle_tray_command(cmd, cx);
                });
                if keep_going.is_err() {
                    break;
                }
            }
        });

        let core_weak = cx.entity().downgrade();
        let window_closed_sub = cx.on_window_closed(move |cx, window_id| {
            let core_weak = core_weak.clone();
            cx.defer(move |cx| {
                let _ = core_weak.update(cx, |core, cx| {
                    core.on_window_closed(window_id, cx);
                });
            });
        });

        Self {
            bridge,
            state: BridgeState::new(endpoint),
            ui_theme: ui_prefs.theme,
            ui_scale_percent: clamp_ui_scale_percent(ui_prefs.scale_percent),
            auto_ui_scale: ui_prefs.auto_scale,
            linux_system_theme: ui_prefs.linux_system_theme,
            settings_revision: 0,
            in_flight_settings_saves: 0,
            pending_scale_save_task: None,
            active_pairing_dialog: None,
            main_window: None,
            progress_windows: HashMap::new(),
            completion_windows: HashMap::new(),
            tray,
            last_tray_active_count: None,
            quitting: false,
            #[cfg(test)]
            last_dispatched_tray_command: None,
            #[cfg(test)]
            last_bulk_pause_ids: Vec::new(),
            #[cfg(test)]
            last_bulk_resume_ids: Vec::new(),
            #[cfg(test)]
            scale_save_dispatches: 0,
            _event_task: event_task,
            _command_task: command_task,
            _window_closed_sub: window_closed_sub,
        }
    }

    pub fn retain_in_app(core: Entity<AppCore>, cx: &mut App) {
        cx.set_global(AppCoreOwner { _core: core });
    }

    pub fn effective_ui_scale(&self) -> f32 {
        effective_ui_scale(self.ui_scale_percent, self.auto_ui_scale)
    }

    pub fn auto_ui_scale_percent(&self) -> u16 {
        effective_ui_scale_percent(UI_SCALE_AUTO, self.auto_ui_scale)
    }

    pub fn apply_ui_scale(&self, cx: &mut Context<Self>) {
        let scale = self.effective_ui_scale();
        let rem_size = scaled_rem_size(scale);
        apply_ui_scale_to_theme(scale, cx);
        if let Some((handle, _)) = &self.main_window {
            let _ = handle.update(cx, |_, window, _| {
                window.set_rem_size(rem_size);
            });
        }
        for (handle, _) in self.progress_windows.values() {
            let _ = handle.update(cx, |_, window, _| {
                window.set_rem_size(rem_size);
            });
        }
        for handle in self.completion_windows.values() {
            let _ = handle.update(cx, |_, window, _| {
                window.set_rem_size(rem_size);
            });
        }
    }

    fn dispatch_settings_save(&mut self, settings: Settings, revision: u64) {
        self.in_flight_settings_saves += 1;
        #[cfg(test)]
        {
            self.scale_save_dispatches += 1;
        }
        self.bridge
            .save_settings(self.state.client.clone(), settings, revision);
    }

    fn has_pending_local_settings_edit(&self) -> bool {
        self.pending_scale_save_task.is_some() || self.in_flight_settings_saves > 0
    }

    fn apply_ui_scale_change(&mut self, clamped: u16, debounced: bool, cx: &mut Context<Self>) {
        if self.ui_scale_percent == clamped
            && self
                .state
                .settings
                .as_ref()
                .is_none_or(|s| s.general.ui_scale_percent == clamped)
        {
            return;
        }

        self.ui_scale_percent = clamped;
        self.settings_revision = self.settings_revision.wrapping_add(1);
        let rev = self.settings_revision;

        let mut next = self.effective_settings();
        next.general.ui_scale_percent = clamped;
        self.state.settings = Some(next.clone());
        self.apply_ui_scale(cx);
        cx.notify();

        if debounced {
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SCALE_SAVE_DEBOUNCE).await;
                let _ = this.update(cx, |core, _| {
                    core.pending_scale_save_task = None;
                    if core.settings_revision == rev {
                        let snapshot = core.effective_settings();
                        core.dispatch_settings_save(snapshot, rev);
                    }
                });
            });
            self.pending_scale_save_task = Some(task);
        } else {
            self.pending_scale_save_task = None;
            self.dispatch_settings_save(next, rev);
        }
    }

    pub fn set_ui_scale_percent(&mut self, percent: u16, cx: &mut Context<Self>) {
        let clamped = clamp_ui_scale_percent(percent);
        self.apply_ui_scale_change(clamped, false, cx);
    }

    pub fn zoom_step(&mut self, zoom_in: bool, cx: &mut Context<Self>) {
        let current_pct = effective_ui_scale_percent(self.ui_scale_percent, self.auto_ui_scale);
        let next = step_ui_scale_percent(current_pct, zoom_in);
        if self.ui_scale_percent == next {
            return;
        }
        self.apply_ui_scale_change(next, true, cx);
    }

    pub fn zoom_reset(&mut self, cx: &mut Context<Self>) {
        if self.ui_scale_percent == UI_SCALE_AUTO {
            return;
        }
        self.apply_ui_scale_change(UI_SCALE_AUTO, true, cx);
    }

    #[cfg(test)]
    pub fn settings_revision(&self) -> u64 {
        self.settings_revision
    }

    pub fn effective_settings(&self) -> Settings {
        self.state.settings.clone().unwrap_or_default()
    }

    pub fn settings_cow(&self) -> Cow<'_, Settings> {
        match &self.state.settings {
            Some(s) => Cow::Borrowed(s),
            None => Cow::Owned(Settings::default()),
        }
    }

    fn default_max_connections(&self) -> u8 {
        self.state
            .settings
            .as_ref()
            .map_or(rustdownload_core::config::DEFAULT_MAX_CONNECTIONS, |s| {
                s.general.max_connections
            })
    }

    fn show_completion_dialog(&self) -> bool {
        self.state
            .settings
            .as_ref()
            .is_none_or(|s| s.general.show_completion_dialog)
    }

    pub fn tray_is_online(&self) -> bool {
        self.tray.as_ref().is_some_and(SystemTray::is_online)
    }

    fn should_keep_running_in_tray(&self) -> bool {
        !self.quitting
            && std::env::var_os("GPUI_KIT_DRIVER").is_none()
            && self
                .state
                .settings
                .as_ref()
                .is_none_or(|s| s.general.close_to_tray)
            && self.tray_is_online()
    }

    fn preferred_display_id(&self, cx: &mut Context<Self>) -> Option<DisplayId> {
        let (handle, _) = self.main_window.as_ref()?;
        handle
            .update(cx, |_, window, cx| window.display(cx).map(|d| d.id()))
            .ok()
            .flatten()
    }

    fn update_tray_active_count(&mut self) {
        let Some(tray) = &self.tray else {
            return;
        };
        let active = self.state.model.active_count();
        if self.last_tray_active_count != Some(active) {
            self.last_tray_active_count = Some(active);
            tray.set_active_downloads(active);
        }
    }

    #[cfg(test)]
    pub fn handle_bridge_event(&mut self, event: BridgeEvent, cx: &mut Context<Self>) {
        self.handle_bridge_events(std::iter::once(event), cx);
    }

    pub fn handle_bridge_events(
        &mut self,
        events: impl IntoIterator<Item = BridgeEvent>,
        cx: &mut Context<Self>,
    ) {
        let mut saw_any = false;
        let mut saw_non_progress = false;
        let mut refresh_downloads = false;
        let mut trigger_startup_update_check = false;
        let mut started_ids = Vec::new();
        let mut completed_items = Vec::new();
        let mut failed_items = Vec::new();
        let mut latest_settings_loaded: Option<Settings> = None;
        let mut pairing_changed = false;
        let mut new_active_pairing = false;

        for event in events {
            saw_any = true;
            if !matches!(event, BridgeEvent::Daemon(DaemonEvent::Progress(_))) {
                saw_non_progress = true;
            }
            let effects = self.state.apply_event(event);
            refresh_downloads |= effects.refresh_downloads;
            trigger_startup_update_check |= effects.trigger_startup_update_check;
            started_ids.extend(effects.started_ids);
            completed_items.extend(effects.completed_items);
            failed_items.extend(effects.failed_items);
            if let Some(loaded) = effects.settings_loaded {
                latest_settings_loaded = Some(loaded);
            }
            if let Some((revision, saved)) = effects.settings_saved {
                self.in_flight_settings_saves = self.in_flight_settings_saves.saturating_sub(1);
                if revision == self.settings_revision {
                    self.state.settings = Some(saved);
                    self.state.notice = None;
                }
            }
            if let Some((revision, err)) = effects.settings_save_failed {
                self.in_flight_settings_saves = self.in_flight_settings_saves.saturating_sub(1);
                if revision == self.settings_revision {
                    self.state.notice = Some(err);
                }
            }
            pairing_changed |= effects.pairing_changed;
            if effects.new_active_pairing.is_some() {
                new_active_pairing = true;
            }
        }

        if let Some(loaded) = latest_settings_loaded {
            // Ignore stale SettingsLoaded WS echoes while a local edit or debounced zoom is pending.
            if !self.has_pending_local_settings_edit() {
                trigger_startup_update_check |= self.state.apply_settings_snapshot(loaded);
            }
        }

        self.update_tray_active_count();

        if !self.has_pending_local_settings_edit() {
            if let Some(loaded_scale) = self
                .state
                .settings
                .as_ref()
                .map(|s| clamp_ui_scale_percent(s.general.ui_scale_percent))
            {
                if self.ui_scale_percent != loaded_scale {
                    self.ui_scale_percent = loaded_scale;
                    self.apply_ui_scale(cx);
                }
            }
        }

        if pairing_changed || new_active_pairing {
            self.sync_pairing_dialog(new_active_pairing, cx);
        }

        if refresh_downloads {
            if let Some(client) = self.state.client.clone() {
                self.bridge.refresh_downloads(client);
            }
        }

        if trigger_startup_update_check {
            self.check_for_updates(false, cx);
        }

        let show_completion = !completed_items.is_empty() && self.show_completion_dialog();
        let display_id = if !started_ids.is_empty() || show_completion {
            self.preferred_display_id(cx)
        } else {
            None
        };

        for id in started_ids {
            self.open_or_focus_progress_window_on_display(id, display_id, cx);
        }

        for item in completed_items {
            self.close_progress_window(&item.id, cx);
            if show_completion {
                self.open_completion_window(item.clone(), display_id, cx);
                notifications::notify_download_completed(&item);
            }
        }

        for item in failed_items {
            notifications::notify_download_failed(&item);
        }

        self.sync_progress_windows(cx);
        let settings_open = self
            .main_window
            .as_ref()
            .and_then(|(_, weak_shell)| weak_shell.upgrade())
            .is_some_and(|shell| shell.read(cx).settings_open);
        // Skip AppCore notification on progress-only ticks while Settings is open so GPUI's
        // tracked-entity invalidation does not rebuild Settings at 4 Hz.
        if saw_non_progress || (saw_any && !settings_open) {
            cx.notify();
        }
    }

    pub fn handle_tray_command(&mut self, cmd: TrayCommand, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.last_dispatched_tray_command = Some(cmd);
        }
        match cmd {
            TrayCommand::Show => {
                self.show_or_reopen_main_window(false, cx);
            }
            TrayCommand::AddUrl => {
                self.show_or_reopen_main_window(true, cx);
            }
            TrayCommand::PauseAll => {
                let ids = filter_view_ids(self.state.model.iter(), is_pausable_status);
                #[cfg(test)]
                {
                    self.last_bulk_pause_ids = ids.clone();
                }
                self.bridge.pause_all(self.state.client.clone(), ids);
            }
            TrayCommand::ResumeAll => {
                let ids = filter_view_ids(self.state.model.iter(), is_resumable_status);
                #[cfg(test)]
                {
                    self.last_bulk_resume_ids = ids.clone();
                }
                self.bridge.resume_all(self.state.client.clone(), ids);
            }
            TrayCommand::Quit => {
                self.quit(cx);
            }
        }
    }

    pub fn show_or_reopen_main_window(&mut self, open_add_dialog: bool, cx: &mut Context<Self>) {
        if let Some((handle, weak_shell)) = self.main_window.clone() {
            let focused = handle
                .update(cx, |_, window, cx| {
                    activate_window_foreground(window, cx);
                })
                .is_ok();
            if focused {
                if open_add_dialog {
                    cx.spawn(async move |_, cx| {
                        let _ = handle.update(cx, |_, window, cx| {
                            let _ = weak_shell.update(cx, |shell, cx| {
                                shell.close_settings(cx);
                                shell.open_add_dialog(None, window, cx);
                            });
                        });
                    })
                    .detach();
                }
                return;
            }
            self.main_window = None;
        }

        let core_entity = cx.entity();
        let ui_theme = self.ui_theme;
        let linux_system_theme = self.linux_system_theme;
        let ui_scale = self.effective_ui_scale();
        let rem_size = scaled_rem_size(ui_scale);
        let (scaled_target, scaled_min) =
            scaled_window_dimensions(MAIN_WINDOW_TARGET, MAIN_WINDOW_MIN, ui_scale);
        cx.spawn(async move |this, cx| {
            let task = cx.update(|cx| {
                let options = main_window_options(ui_scale, cx);
                gpui_kit::open_window(options, cx, move |window, cx| {
                    window.set_window_title("rustdownload");
                    window.set_rem_size(rem_size);
                    center_x11_window_if_applicable(window, scaled_target, scaled_min, cx);
                    if ui_theme == UiTheme::System {
                        apply_rustdownload_theme(
                            resolve_theme_mode_with_override(
                                UiTheme::System,
                                window.appearance(),
                                linux_system_theme,
                            ),
                            ui_scale,
                            cx,
                        );
                    }
                    activate_window_foreground(window, cx);
                    cx.new(|cx| {
                        let mut shell = AppShell::new(core_entity, window, cx);
                        if open_add_dialog {
                            shell.open_add_dialog(None, window, cx);
                        }
                        shell
                    })
                })
            });
            if let Ok((handle, entity)) = task.await {
                let _ = this.update(cx, |core, cx| {
                    if core.quitting {
                        let _ = handle.update(cx, |_, win, _| win.remove_window());
                        return;
                    }
                    core.main_window = Some((handle, entity.downgrade()));
                    if core.state.active_pairing().is_some() {
                        core.sync_pairing_dialog(true, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn close_active_pairing_dialog(&mut self, cx: &mut Context<Self>) {
        let Some((_, dialog_id)) = self.active_pairing_dialog.take() else {
            return;
        };
        if let Some((handle, _)) = self.main_window.as_ref() {
            let _ = handle.update(cx, |_, window, cx| {
                window.close_dialog_by_id(dialog_id, cx);
            });
        }
    }

    fn sync_pairing_dialog(&mut self, bring_to_front: bool, cx: &mut Context<Self>) {
        let active = self.state.active_pairing().cloned();
        match active {
            None => {
                self.close_active_pairing_dialog(cx);
            }
            Some(req) => {
                if self
                    .active_pairing_dialog
                    .as_ref()
                    .is_some_and(|(id, _)| id == &req.request_id)
                {
                    return;
                }
                self.close_active_pairing_dialog(cx);
                let Some((handle, weak_shell)) = self.main_window.clone() else {
                    if bring_to_front {
                        self.show_or_reopen_main_window(false, cx);
                    }
                    return;
                };
                let req_id = req.request_id.clone();
                let opened = handle.update(cx, |_, window, cx| {
                    if bring_to_front {
                        activate_window_foreground(window, cx);
                    }
                    weak_shell
                        .update(cx, |_, cx| dialogs::open_pairing_dialog(req, window, cx))
                        .ok()
                });
                if let Ok(Some(dialog_id)) = opened {
                    self.active_pairing_dialog = Some((req_id, dialog_id));
                }
            }
        }
    }

    pub fn approve_pairing(&mut self, request_id: String, cx: &mut Context<Self>) {
        if self
            .active_pairing_dialog
            .as_ref()
            .is_some_and(|(id, _)| id == &request_id)
        {
            self.close_active_pairing_dialog(cx);
        }
        self.bridge
            .approve_pairing(self.state.client.clone(), request_id);
        cx.notify();
    }

    pub fn deny_pairing(&mut self, request_id: String, cx: &mut Context<Self>) {
        if self
            .active_pairing_dialog
            .as_ref()
            .is_some_and(|(id, _)| id == &request_id)
        {
            self.close_active_pairing_dialog(cx);
        }
        self.bridge
            .deny_pairing(self.state.client.clone(), request_id);
        cx.notify();
    }

    pub fn reset_extension_pairing(&mut self, cx: &mut Context<Self>) {
        self.close_active_pairing_dialog(cx);
        self.bridge
            .reset_extension_pairing(self.state.client.clone());
        cx.notify();
    }

    pub fn copy_extension_token(&mut self, cx: &mut Context<Self>) {
        match self.state.endpoint.read_extension_token() {
            Ok(token) => {
                cx.write_to_clipboard(ClipboardItem::new_string(token));
                self.state.notice = None;
            }
            Err(err) => {
                self.state.notice = Some(format!("Could not read extension token: {err}"));
            }
        }
        cx.notify();
    }

    pub fn quit(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        if let Some(mut tray) = self.tray.take() {
            tray.shutdown();
        }
        if let Some((handle, _)) = self.main_window.take() {
            let _ = handle.update(cx, |_, win, _| win.remove_window());
        }
        for (_, (handle, _)) in self.progress_windows.drain() {
            let _ = handle.update(cx, |_, win, _| win.remove_window());
        }
        for (_, handle) in self.completion_windows.drain() {
            let _ = handle.update(cx, |_, win, _| win.remove_window());
        }
        if cx.has_global::<AppCoreOwner>() {
            cx.remove_global::<AppCoreOwner>();
        }
        cx.quit();
    }

    fn on_window_closed(&mut self, closed_id: WindowId, cx: &mut Context<Self>) {
        self.progress_windows
            .retain(|_, (handle, _)| handle.window_id() != closed_id);
        self.completion_windows
            .retain(|_, handle| handle.window_id() != closed_id);

        let closed_main = self
            .main_window
            .as_ref()
            .is_some_and(|(handle, _)| handle.window_id() == closed_id);
        if closed_main {
            self.main_window = None;
            self.active_pairing_dialog = None;
            if !self.should_keep_running_in_tray() {
                self.quit(cx);
            }
        }
    }

    pub fn set_sort_column(&mut self, col: SortColumn, cx: &mut Context<Self>) {
        self.state.set_sort(col);
        cx.notify();
    }

    pub fn set_ui_theme(&mut self, pref: UiTheme, window: &mut Window, cx: &mut Context<Self>) {
        self.ui_theme = pref;
        let _ = save_ui_theme(&self.state.endpoint.config_dir, pref);
        let scale = self.effective_ui_scale();
        apply_rustdownload_theme(
            resolve_theme_mode_with_override(pref, window.appearance(), self.linux_system_theme),
            scale,
            cx,
        );
        window.set_rem_size(scaled_rem_size(scale));
        cx.notify();
    }

    pub fn on_window_appearance_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Once the platform reports a live OS appearance change, prefer it over startup probing.
        self.linux_system_theme = None;
        if self.ui_theme == UiTheme::System {
            let scale = self.effective_ui_scale();
            apply_rustdownload_theme(
                resolve_theme_mode_with_override(UiTheme::System, window.appearance(), None),
                scale,
                cx,
            );
            window.set_rem_size(scaled_rem_size(scale));
            cx.notify();
        }
    }

    pub fn mutate_and_save_settings(
        &mut self,
        mutate: impl FnOnce(&mut Settings),
        cx: &mut Context<Self>,
    ) {
        let mut next = self.effective_settings();
        mutate(&mut next);
        if let Err(err) = next.validate() {
            self.state.notice = Some(err.to_string());
            cx.notify();
            return;
        }
        self.pending_scale_save_task = None;
        self.settings_revision = self.settings_revision.wrapping_add(1);
        let rev = self.settings_revision;
        self.state.settings = Some(next.clone());
        self.dispatch_settings_save(next, rev);
        cx.notify();
    }

    /// Resets user preferences to `Settings::default()` without touching `auth.token`
    /// or `extension.token` on disk.
    pub fn reset_settings_to_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let defaults = Settings::default();
        self.pending_scale_save_task = None;
        self.settings_revision = self.settings_revision.wrapping_add(1);
        let rev = self.settings_revision;
        self.ui_scale_percent = UI_SCALE_AUTO;
        self.state.settings = Some(defaults.clone());
        self.dispatch_settings_save(defaults, rev);
        self.apply_ui_scale(cx);
        self.set_ui_theme(UiTheme::System, window, cx);
        cx.notify();
    }

    pub fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        if self.state.notice.take().is_some() {
            cx.notify();
        }
    }

    pub fn check_for_updates(&mut self, force: bool, cx: &mut Context<Self>) {
        if force {
            self.state.update_status = UpdateCheckState::Checking;
            cx.notify();
        }
        self.bridge.check_updates(self.state.client.clone(), force);
    }

    pub fn pause_download(&mut self, id: String, _cx: &mut Context<Self>) {
        self.bridge.pause_download(self.state.client.clone(), id);
    }

    pub fn resume_download(&mut self, id: String, _cx: &mut Context<Self>) {
        self.bridge.resume_download(self.state.client.clone(), id);
    }

    pub fn confirm_remove_download(
        &mut self,
        id: String,
        delete_file: bool,
        _cx: &mut Context<Self>,
    ) {
        self.bridge
            .remove_download_with_options(self.state.client.clone(), id, delete_file);
    }

    pub fn update_download_options(
        &mut self,
        id: String,
        options: DownloadOptions,
        _cx: &mut Context<Self>,
    ) {
        self.bridge
            .update_download_options(self.state.client.clone(), id, options);
    }

    pub fn open_file(&mut self, dest_path: &Path, cx: &mut Context<Self>) {
        if let Err(err) = open_downloaded_file(dest_path) {
            self.state.notice = Some(err);
            cx.notify();
        }
    }

    pub fn open_folder(&mut self, dest_path: &Path, cx: &mut Context<Self>) {
        if let Err(err) = open_destination_folder(dest_path) {
            self.state.notice = Some(err);
            cx.notify();
        }
    }

    pub fn submit_download_request(
        &mut self,
        req: CreateDownloadRequest,
        max_connections: Option<u8>,
        cx: &mut Context<Self>,
    ) {
        self.bridge
            .create_download_request(self.state.client.clone(), req, max_connections);
        self.state.notice = None;
        cx.notify();
    }

    pub fn open_or_focus_progress_window_on_display(
        &mut self,
        download_id: String,
        display_id: Option<DisplayId>,
        cx: &mut Context<Self>,
    ) {
        if let Some((handle, _)) = self.progress_windows.get(&download_id).cloned() {
            if handle
                .update(cx, |_, progress_window, cx| {
                    activate_window_foreground(progress_window, cx);
                })
                .is_ok()
            {
                return;
            }
            self.progress_windows.remove(&download_id);
        }

        let Some(view) = self.state.model.get(&download_id).cloned() else {
            return;
        };
        let default_conns = self.default_max_connections();
        let title = rustdownload_client::format_progress_window_title(&view);
        let core_weak = cx.entity().downgrade();
        let id_for_store = download_id;
        let ui_scale = self.effective_ui_scale();
        let rem_size = scaled_rem_size(ui_scale);
        let (scaled_target, scaled_min) =
            scaled_window_dimensions(PROGRESS_WINDOW_TARGET, PROGRESS_WINDOW_MIN, ui_scale);

        cx.spawn(async move |this, cx| {
            let task = cx.update(|cx| {
                let options = progress_window_options(title, display_id, ui_scale, cx);
                gpui_kit::open_window(options, cx, move |win, cx| {
                    win.set_rem_size(rem_size);
                    center_x11_window_if_applicable(win, scaled_target, scaled_min, cx);
                    activate_window_foreground(win, cx);
                    cx.new(|cx| ProgressWindowView::new(view, default_conns, core_weak, win, cx))
                })
            });
            if let Ok((handle, entity)) = task.await {
                let _ = this.update(cx, |core, cx| {
                    let already_done = core.quitting
                        || core
                            .state
                            .model
                            .get(&id_for_store)
                            .is_none_or(|v| v.item.status == PersistedStatus::Completed);
                    if already_done {
                        let _ = handle.update(cx, |_, win, _| win.remove_window());
                    } else {
                        core.progress_windows
                            .insert(id_for_store, (handle, entity.downgrade()));
                    }
                });
            }
        })
        .detach();
    }

    pub fn close_progress_window(&mut self, download_id: &str, cx: &mut Context<Self>) {
        if let Some((handle, _)) = self.progress_windows.remove(download_id) {
            let _ = handle.update(cx, |_, win, _| win.remove_window());
        }
    }

    pub fn open_completion_window(
        &mut self,
        item: DownloadItem,
        display_id: Option<DisplayId>,
        cx: &mut Context<Self>,
    ) {
        let download_id = item.id.clone();
        if let Some(handle) = self.completion_windows.get(&download_id).copied() {
            if handle
                .update(cx, |_, win, cx| {
                    activate_window_foreground(win, cx);
                })
                .is_ok()
            {
                return;
            }
            self.completion_windows.remove(&download_id);
        }

        let title = format!("Download Complete - {}", item.filename);
        let core_weak = cx.entity().downgrade();
        let id_for_store = download_id;
        let ui_scale = self.effective_ui_scale();
        let rem_size = scaled_rem_size(ui_scale);
        let (scaled_target, scaled_min) =
            scaled_window_dimensions(COMPLETION_WINDOW_TARGET, COMPLETION_WINDOW_MIN, ui_scale);

        cx.spawn(async move |this, cx| {
            let task = cx.update(|cx| {
                let options = completion_window_options(title, display_id, ui_scale, cx);
                gpui_kit::open_window(options, cx, move |win, cx| {
                    win.set_rem_size(rem_size);
                    center_x11_window_if_applicable(win, scaled_target, scaled_min, cx);
                    activate_window_foreground(win, cx);
                    cx.new(|cx| CompletionWindowView::new(item, core_weak, win, cx))
                })
            });
            if let Ok((handle, _)) = task.await {
                let _ = this.update(cx, |core, _| {
                    core.completion_windows.insert(id_for_store, handle);
                });
            }
        })
        .detach();
    }

    fn sync_progress_windows(&mut self, cx: &mut Context<Self>) {
        if self.progress_windows.is_empty() {
            return;
        }
        let default_conns = self.default_max_connections();
        let mut stale = Vec::new();
        for (id, (handle, weak_view)) in &self.progress_windows {
            let Some(snapshot) = self.state.model.get(id) else {
                let _ = handle.update(cx, |_, win, _| win.remove_window());
                stale.push(id.clone());
                continue;
            };
            if snapshot.item.status == PersistedStatus::Completed {
                let _ = handle.update(cx, |_, win, _| win.remove_window());
                stale.push(id.clone());
                continue;
            }
            let updated = handle.update(cx, |_, win, cx| {
                weak_view
                    .update(cx, |view, cx| {
                        view.update_snapshot(snapshot, default_conns, win, cx);
                    })
                    .is_ok()
            });
            if !matches!(updated, Ok(true)) {
                stale.push(id.clone());
            }
        }
        for id in stale {
            self.progress_windows.remove(&id);
        }
    }

    #[cfg(test)]
    pub fn progress_window_count(&self) -> usize {
        self.progress_windows.len()
    }

    #[cfg(test)]
    pub fn completion_window_count(&self) -> usize {
        self.completion_windows.len()
    }

    #[cfg(test)]
    pub fn has_main_window(&self) -> bool {
        self.main_window.is_some()
    }

    #[cfg(test)]
    pub fn is_quitting(&self) -> bool {
        self.quitting
    }

    #[cfg(test)]
    pub fn main_window_handle_for_test(&self) -> Option<AnyWindowHandle> {
        self.main_window.as_ref().map(|(handle, _)| *handle)
    }

    #[cfg(test)]
    pub fn register_main_window_for_test(
        &mut self,
        handle: AnyWindowHandle,
        shell: &Entity<AppShell>,
    ) {
        self.main_window = Some((handle, shell.downgrade()));
    }
}

pub struct AppShell {
    focus_handle: FocusHandle,
    core: Entity<AppCore>,
    queue_filter: QueueFilter,
    file_type_filter: Option<FileTypeFilter>,
    search_input: Entity<InputState>,
    search_query_lower: String,
    downloads_scroll_handle: VirtualListScrollHandle,
    cached_virtual_row_sizes: (usize, Pixels, Rc<Vec<Size<Pixels>>>),
    settings_open: bool,
    settings_ui: SettingsViewState,
    #[cfg(test)]
    render_count: usize,
    #[cfg(test)]
    last_rendered_virtual_range: Cell<Option<(usize, usize)>>,
    _subscriptions: Vec<Subscription>,
}

impl AppShell {
    fn new(core: Entity<AppCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search downloads"));
        let search_sub = cx.subscribe_in(&search_input, window, |this, state, ev, _, cx| {
            if matches!(ev, InputEvent::Change) {
                let next = state.read(cx).value().trim().to_lowercase();
                if this.search_query_lower != next {
                    this.search_query_lower = next;
                    cx.notify();
                }
            }
        });

        let appearance_sub = cx.observe_window_appearance(window, |this, window, cx| {
            this.core
                .update(cx, |core, cx| core.on_window_appearance_changed(window, cx));
        });

        let core_sub = cx.observe(&core, |_, _, cx| {
            cx.notify();
        });

        Self {
            focus_handle,
            core,
            queue_filter: QueueFilter::All,
            file_type_filter: None,
            search_input,
            search_query_lower: String::new(),
            downloads_scroll_handle: VirtualListScrollHandle::new(),
            cached_virtual_row_sizes: (0, px(0.0), Rc::new(Vec::new())),
            settings_open: false,
            settings_ui: SettingsViewState::default(),
            #[cfg(test)]
            render_count: 0,
            #[cfg(test)]
            last_rendered_virtual_range: Cell::new(None),
            _subscriptions: vec![search_sub, appearance_sub, core_sub],
        }
    }

    pub(crate) fn downloads_scroll_handle(&self) -> VirtualListScrollHandle {
        self.downloads_scroll_handle.clone()
    }

    pub(crate) fn virtual_row_sizes(
        &mut self,
        count: usize,
        row_height: Pixels,
    ) -> Rc<Vec<Size<Pixels>>> {
        if self.cached_virtual_row_sizes.0 != count || self.cached_virtual_row_sizes.1 != row_height
        {
            self.cached_virtual_row_sizes = (
                count,
                row_height,
                Rc::new(vec![size(px(0.0), row_height); count]),
            );
        }
        Rc::clone(&self.cached_virtual_row_sizes.2)
    }

    #[cfg(test)]
    pub(crate) fn record_virtual_range(&self, start: usize, end: usize) {
        self.last_rendered_virtual_range.set(Some((start, end)));
    }

    #[cfg(test)]
    pub(crate) fn render_count(&self) -> usize {
        self.render_count
    }

    #[cfg(test)]
    pub(crate) fn last_rendered_virtual_range(&self) -> Option<(usize, usize)> {
        self.last_rendered_virtual_range.get()
    }

    pub fn bridge_state<'a>(&self, cx: &'a App) -> &'a BridgeState {
        &self.core.read(cx).state
    }

    pub fn ui_theme(&self, cx: &App) -> UiTheme {
        self.core.read(cx).ui_theme
    }

    pub fn ui_scale_percent(&self, cx: &App) -> u16 {
        self.core.read(cx).ui_scale_percent
    }

    pub fn auto_ui_scale_percent(&self, cx: &App) -> u16 {
        self.core.read(cx).auto_ui_scale_percent()
    }

    pub fn effective_ui_scale(&self, cx: &App) -> f32 {
        self.core.read(cx).effective_ui_scale()
    }

    pub fn set_ui_scale_percent(&mut self, percent: u16, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.set_ui_scale_percent(percent, cx));
    }

    pub fn zoom_step(&mut self, zoom_in: bool, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| core.zoom_step(zoom_in, cx));
    }

    pub fn zoom_reset(&mut self, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| core.zoom_reset(cx));
    }

    pub fn effective_settings(&self, cx: &App) -> Settings {
        self.core.read(cx).effective_settings()
    }

    pub fn settings_cow<'a>(&self, cx: &'a App) -> Cow<'a, Settings> {
        self.core.read(cx).settings_cow()
    }

    pub fn select_queue_filter(&mut self, filter: QueueFilter, cx: &mut Context<Self>) {
        if self.queue_filter != filter {
            self.queue_filter = filter;
            cx.notify();
        }
    }

    pub fn toggle_file_type_filter(&mut self, filter: FileTypeFilter, cx: &mut Context<Self>) {
        self.file_type_filter = if self.file_type_filter == Some(filter) {
            None
        } else {
            Some(filter)
        };
        cx.notify();
    }

    pub fn clear_file_type_filter(&mut self, cx: &mut Context<Self>) {
        if self.file_type_filter.take().is_some() {
            cx.notify();
        }
    }

    pub fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.queue_filter = QueueFilter::All;
        self.file_type_filter = None;
        self.search_query_lower.clear();
        self.search_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    pub fn set_sort_column(&mut self, col: SortColumn, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.set_sort_column(col, cx));
    }

    pub fn open_settings(&mut self, cx: &mut Context<Self>) {
        if !self.settings_open {
            self.settings_open = true;
            self.settings_ui.reset_position();
            cx.notify();
        }
    }

    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings_open {
            self.settings_open = false;
            cx.notify();
        }
    }

    pub fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings_open {
            self.close_settings(cx);
        } else {
            self.open_settings(cx);
        }
    }

    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_query_lower.clear();
        self.search_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub fn quit_app(&mut self, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| core.quit(cx));
    }

    pub fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.check_for_updates(true, cx));
    }

    pub fn open_properties_dialog(
        &mut self,
        download_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.bridge_state(cx).model.get(&download_id).cloned() else {
            return;
        };
        let default_conns = self.core.read(cx).default_max_connections();
        dialogs::open_properties_dialog(view, default_conns, window, cx);
    }

    pub fn set_ui_theme(&mut self, pref: UiTheme, window: &mut Window, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.set_ui_theme(pref, window, cx));
    }

    pub fn mutate_and_save_settings(
        &mut self,
        mutate: impl FnOnce(&mut Settings),
        cx: &mut Context<Self>,
    ) {
        self.core
            .update(cx, |core, cx| core.mutate_and_save_settings(mutate, cx));
    }

    pub fn reset_settings_to_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.reset_settings_to_defaults(window, cx));
    }

    pub fn approve_pairing(&mut self, request_id: String, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.approve_pairing(request_id, cx));
    }

    pub fn deny_pairing(&mut self, request_id: String, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.deny_pairing(request_id, cx));
    }

    pub fn reset_extension_pairing(&mut self, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.reset_extension_pairing(cx));
    }

    pub fn copy_extension_token(&mut self, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.copy_extension_token(cx));
    }

    pub fn choose_settings_folder(
        &mut self,
        is_download_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = if is_download_dir {
            "Select Download folder"
        } else {
            "Select Temporary parts folder"
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from(prompt)),
        });
        let _ = window;
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(chosen) = paths.into_iter().next() {
                    let _ = this.update(cx, |shell, cx| {
                        shell.mutate_and_save_settings(
                            |s| {
                                if is_download_dir {
                                    s.general.download_dir = chosen.clone();
                                } else {
                                    s.general.temp_dir = chosen.clone();
                                }
                            },
                            cx,
                        );
                    });
                }
            }
        })
        .detach();
    }

    pub fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| core.dismiss_notice(cx));
    }

    pub fn pause_download(&mut self, id: String, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| core.pause_download(id, cx));
    }

    pub fn resume_download(&mut self, id: String, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.resume_download(id, cx));
    }

    pub fn prompt_remove_download(
        &mut self,
        id: String,
        filename: String,
        can_delete_disk_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        dialogs::open_remove_dialog(id, filename, can_delete_disk_file, window, cx);
    }

    pub fn confirm_remove_download(
        &mut self,
        id: String,
        delete_file: bool,
        cx: &mut Context<Self>,
    ) {
        self.core.update(cx, |core, cx| {
            core.confirm_remove_download(id, delete_file, cx);
        });
    }

    pub fn open_file(&mut self, dest_path: &Path, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.open_file(dest_path, cx));
    }

    pub fn open_folder(&mut self, dest_path: &Path, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.open_folder(dest_path, cx));
    }

    pub fn submit_download_request(
        &mut self,
        req: CreateDownloadRequest,
        max_connections: Option<u8>,
        cx: &mut Context<Self>,
    ) {
        self.core.update(cx, |core, cx| {
            core.submit_download_request(req, max_connections, cx);
        });
    }

    pub fn open_add_dialog(
        &mut self,
        prefill_url: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        dialogs::open_add_url_dialog(self, prefill_url, window, cx);
    }

    pub fn open_or_focus_progress_window(
        &mut self,
        download_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let display_id = window.display(cx).map(|d| d.id());
        self.core.update(cx, |core, cx| {
            core.open_or_focus_progress_window_on_display(download_id, display_id, cx);
        });
    }
}

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.render_count += 1;
        }
        let aggregate_speed = if self.settings_open {
            0
        } else {
            self.bridge_state(cx).aggregate_speed_bps()
        };

        v_flex()
            .key_context("RustdownloadApp")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &ToggleSettings, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.toggle_settings(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenAddDialog, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.open_add_dialog(None, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                if !window.has_active_dialog(cx) {
                    if this.settings_open {
                        this.close_settings(cx);
                    }
                    this.search_input.focus_handle(cx).focus(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PasteUrl, window, cx| {
                if window.has_focused_input(cx)
                    || window.has_active_dialog(cx)
                    || this.settings_open
                {
                    cx.propagate();
                    return;
                }
                if let Some(url) = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .and_then(|raw| clipboard_download_url(&raw))
                {
                    this.open_add_dialog(Some(url), window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &EscapeAction, window, cx| {
                if window.has_active_dialog(cx) {
                    window.close_dialog(cx);
                } else if window.has_active_sheet(cx) {
                    window.close_sheet(cx);
                } else if this.settings_open {
                    this.close_settings(cx);
                } else if !this.search_query_lower.is_empty()
                    || !this.search_input.read(cx).value().is_empty()
                {
                    this.clear_search(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &QuitApp, _, cx| {
                this.quit_app(cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| {
                this.zoom_step(true, cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| {
                this.zoom_step(false, cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| {
                this.zoom_reset(cx);
            }))
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(titlebar::render_titlebar(
                &self.search_input,
                self.search_query_lower.is_empty(),
                aggregate_speed,
                self.settings_open,
                window,
                cx,
            ))
            .child(if self.settings_open {
                settings::render_settings_view(self, window, cx).into_any_element()
            } else {
                let (queue_counts, file_counts) = {
                    let state = self.bridge_state(cx);
                    (state.queue_counts(), state.file_type_counts())
                };
                h_flex()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(sidebar::render_sidebar(self, queue_counts, file_counts, cx))
                    .child(downloads::render_workspace(self, window, cx))
                    .into_any_element()
            })
    }
}

fn main() -> anyhow::Result<ExitCode> {
    let opts = parse_cli_options()?;
    if opts.check_only {
        run_daemon_check("rustdownload", opts.endpoint, true)?;
        return Ok(ExitCode::SUCCESS);
    }

    let endpoint = opts.endpoint;
    let is_driver_mode = std::env::var_os("GPUI_KIT_DRIVER").is_some();
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();

    let wake_tx = cmd_tx.clone();
    let _instance_guard = if is_driver_mode {
        None
    } else {
        match acquire_or_wake_existing(&endpoint.config_dir, move |cmd| {
            if cmd == InstanceCommand::Focus {
                let _ = wake_tx.send(TrayCommand::Show);
            }
        })? {
            Some(guard) => Some(guard),
            None => return Ok(ExitCode::SUCCESS),
        }
    };

    let initial_theme = load_ui_theme(&endpoint.config_dir);
    let linux_system_theme = detect_startup_system_theme_mode();
    let initial_ui_scale_percent = load_ui_scale_percent(&endpoint.config_dir);
    let auto_ui_scale = detect_startup_auto_ui_scale();
    let initial_scale = effective_ui_scale(initial_ui_scale_percent, auto_ui_scale);
    let (bridge, bridge_rx) = DaemonBridge::start(endpoint.clone())?;
    let boot_cell = std::cell::RefCell::new(Some((bridge, bridge_rx, cmd_tx, cmd_rx)));
    let start_minimized = opts.start_minimized && !is_driver_mode;

    let quit_mode = if is_driver_mode {
        QuitMode::LastWindowClosed
    } else {
        QuitMode::Explicit
    };

    gpui_kit::application()
        .with_assets(AppAssets)
        .with_quit_mode(quit_mode)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            register_embedded_fonts(cx);
            let boot_mode = match initial_theme {
                UiTheme::Light => ThemeMode::Light,
                UiTheme::Dark => ThemeMode::Dark,
                UiTheme::System => linux_system_theme.unwrap_or(ThemeMode::Dark),
            };
            apply_rustdownload_theme(boot_mode, initial_scale, cx);

            cx.bind_keys([
                KeyBinding::new(
                    SETTINGS_SHORTCUT_KEY,
                    ToggleSettings,
                    Some("RustdownloadApp"),
                ),
                KeyBinding::new(ADD_SHORTCUT_KEY, OpenAddDialog, Some("RustdownloadApp")),
                KeyBinding::new(SEARCH_SHORTCUT_KEY, FocusSearch, Some("RustdownloadApp")),
                KeyBinding::new(PASTE_SHORTCUT_KEY, PasteUrl, Some("RustdownloadApp")),
                KeyBinding::new("escape", EscapeAction, Some("RustdownloadApp")),
                KeyBinding::new(QUIT_SHORTCUT_KEY, QuitApp, Some("RustdownloadApp")),
                KeyBinding::new(ZOOM_IN_EQ_SHORTCUT_KEY, ZoomIn, Some("RustdownloadApp")),
                KeyBinding::new(ZOOM_IN_PLUS_SHORTCUT_KEY, ZoomIn, Some("RustdownloadApp")),
                KeyBinding::new(
                    ZOOM_IN_SHIFT_EQ_SHORTCUT_KEY,
                    ZoomIn,
                    Some("RustdownloadApp"),
                ),
                KeyBinding::new(ZOOM_OUT_SHORTCUT_KEY, ZoomOut, Some("RustdownloadApp")),
                KeyBinding::new(ZOOM_RESET_SHORTCUT_KEY, ZoomReset, Some("RustdownloadApp")),
            ]);

            let Some((bridge, bridge_rx, cmd_tx, cmd_rx)) = boot_cell.borrow_mut().take() else {
                return;
            };

            let tray = if is_driver_mode {
                None
            } else {
                Some(SystemTray::start(bridge.runtime(), cmd_tx))
            };

            let ui_prefs = StartupUiPrefs {
                theme: initial_theme,
                scale_percent: initial_ui_scale_percent,
                auto_scale: auto_ui_scale,
                linux_system_theme,
            };

            let core = cx.new(|cx| {
                AppCore::new(
                    endpoint.clone(),
                    bridge,
                    bridge_rx,
                    cmd_rx,
                    ui_prefs,
                    tray,
                    cx,
                )
            });
            AppCore::retain_in_app(core.clone(), cx);

            if start_minimized {
                let core_check = core.downgrade();
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(350))
                        .await;
                    let _ = core_check.update(cx, |core, cx| {
                        if !core.tray_is_online() {
                            core.show_or_reopen_main_window(false, cx);
                        }
                    });
                })
                .detach();
            } else {
                core.update(cx, |core, cx| {
                    core.show_or_reopen_main_window(false, cx);
                });
            }
        });

    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_check_minimized_and_rejects_unknown_flag() -> anyhow::Result<()> {
        let check = parse_cli_options_from(["--check".to_string()])?;
        assert!(check.check_only);
        assert!(!check.start_minimized);

        let minimized = parse_cli_options_from(["--minimized".to_string()])?;
        assert!(minimized.start_minimized);
        assert!(!minimized.check_only);

        let default = parse_cli_options_from(std::iter::empty())?;
        assert!(!default.check_only);
        assert!(!default.start_minimized);

        assert!(parse_cli_options_from(["--bogus".to_string()]).is_err());
        Ok(())
    }

    #[test]
    fn embedded_inter_font_bytes_are_valid_ttf_headers() {
        for bytes in [INTER_REGULAR, INTER_MEDIUM, INTER_SEMIBOLD, INTER_BOLD] {
            assert!(bytes.len() > 100_000);
            // TrueType sfnt version header: 0x00 0x01 0x00 0x00
            assert_eq!(&bytes[0..4], &[0x00, 0x01, 0x00, 0x00]);
        }
    }

    #[test]
    fn registered_keybinding_keystrokes_parse_cleanly() {
        for key in [
            SETTINGS_SHORTCUT_KEY,
            ADD_SHORTCUT_KEY,
            SEARCH_SHORTCUT_KEY,
            PASTE_SHORTCUT_KEY,
            QUIT_SHORTCUT_KEY,
            ZOOM_IN_EQ_SHORTCUT_KEY,
            ZOOM_IN_PLUS_SHORTCUT_KEY,
            ZOOM_IN_SHIFT_EQ_SHORTCUT_KEY,
            ZOOM_OUT_SHORTCUT_KEY,
            ZOOM_RESET_SHORTCUT_KEY,
            "ctrl-=",
            "ctrl-+",
            "ctrl-shift-=",
            "ctrl--",
            "ctrl-0",
            "cmd-=",
            "cmd-+",
            "cmd-shift-=",
            "cmd--",
            "cmd-0",
            "escape",
        ] {
            assert!(
                gpui_kit::Keystroke::parse(key).is_ok(),
                "keystroke `{key}` must parse cleanly"
            );
        }
    }
}
