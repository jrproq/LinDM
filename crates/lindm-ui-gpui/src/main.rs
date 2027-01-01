#![forbid(unsafe_code)]

mod bridge;
mod dialogs;
mod downloads;
mod progress_window;
mod settings;
mod settings_dialogs;
mod sidebar;
mod theme;
mod titlebar;
#[cfg(test)]
mod ui_tests;
mod window_bounds;

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;

use anyhow::bail;
use gpui_kit::assets::icon_assets;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, ThemeMode, WindowExt as _};
use gpui_kit::{
    actions, AnyWindowHandle, App, AppContext as _, AssetSource, Context, DisplayId, Entity,
    FocusHandle, Focusable as _, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, PathPromptOptions, Render, Result, SharedString, Styled as _, Subscription,
    Task, TaskExt as _, WeakEntity, Window,
};
use lindm_client::{
    clipboard_download_url, load_ui_theme, run_daemon_check, save_ui_theme, CreateDownloadRequest,
    DaemonEndpoint, EndpointArgs, QueueFilter, SortColumn, UiTheme, UI_THEME_FILENAME,
};
use lindm_core::{DownloadOptions, Settings};
use tokio::sync::mpsc;

use crate::bridge::{
    open_destination_folder, open_downloaded_file, BridgeEffect, BridgeEvent, BridgeState,
    DaemonBridge, FileTypeFilter,
};
use crate::progress_window::ProgressWindowView;
use crate::settings::SettingsViewState;
use crate::theme::{apply_lindm_theme, resolve_theme_mode};
use crate::window_bounds::{
    center_x11_window_if_applicable, main_window_options, progress_window_options, MAIN_WINDOW_MIN,
    MAIN_WINDOW_TARGET, PROGRESS_WINDOW_MIN, PROGRESS_WINDOW_TARGET,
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

icon_assets!(
    LindmLucideIcons,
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
        if let Ok(Some(bytes)) = LindmLucideIcons.load(path) {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = LindmLucideIcons.list(path)?;
        items.extend(gpui_kit::assets::Assets.list(path)?);
        Ok(items)
    }
}

actions!(lindm, [OpenAddDialog, FocusSearch, PasteUrl, EscapeAction]);

struct CliOptions {
    endpoint: DaemonEndpoint,
    check_only: bool,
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

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if endpoint_args.try_consume(&arg, &mut iter)? {
            continue;
        }
        match arg.as_str() {
            "--check" => {
                check_only = true;
            }
            other => bail!("unknown argument `{other}`"),
        }
    }

    let (endpoint, _) = endpoint_args.resolve()?;
    Ok(CliOptions {
        endpoint,
        check_only,
    })
}

fn load_initial_ui_theme(config_dir: &Path) -> UiTheme {
    if config_dir.join(UI_THEME_FILENAME).is_file() {
        load_ui_theme(config_dir)
    } else {
        UiTheme::Dark
    }
}

fn register_embedded_fonts(cx: &App) {
    let fonts = vec![
        Cow::Borrowed(INTER_REGULAR),
        Cow::Borrowed(INTER_MEDIUM),
        Cow::Borrowed(INTER_SEMIBOLD),
        Cow::Borrowed(INTER_BOLD),
    ];
    let _ = cx.text_system().add_fonts(fonts);
}

pub struct AppShell {
    focus_handle: FocusHandle,
    bridge: DaemonBridge,
    state: BridgeState,
    queue_filter: QueueFilter,
    file_type_filter: Option<FileTypeFilter>,
    search_input: Entity<InputState>,
    search_query_lower: String,
    settings_open: bool,
    settings_ui: SettingsViewState,
    ui_theme: UiTheme,
    progress_windows: HashMap<String, (AnyWindowHandle, WeakEntity<ProgressWindowView>)>,
    _event_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl AppShell {
    fn new(
        endpoint: DaemonEndpoint,
        bridge: DaemonBridge,
        mut rx: mpsc::UnboundedReceiver<BridgeEvent>,
        initial_theme: UiTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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
            if this.ui_theme == UiTheme::System {
                apply_lindm_theme(resolve_theme_mode(UiTheme::System, window.appearance()), cx);
                cx.notify();
            }
        });

        let main_handle = window.window_handle();
        let event_task = cx.spawn(async move |this, cx| {
            while let Some(event) = rx.recv().await {
                let keep_going = this.update(cx, |shell, cx| {
                    let effect = shell.state.apply_event(event);
                    match effect {
                        BridgeEffect::None => {}
                        BridgeEffect::RefreshDownloads => {
                            if let Some(client) = shell.state.client.clone() {
                                shell.bridge.refresh_downloads(client);
                            }
                        }
                        BridgeEffect::DownloadCreated(id) => {
                            let display_id = main_handle
                                .update(cx, |_, window, cx| window.display(cx).map(|d| d.id()))
                                .ok()
                                .flatten();
                            shell.open_or_focus_progress_window_on_display(id, display_id, cx);
                        }
                    }
                    shell.sync_progress_windows(cx);
                    cx.notify();
                });
                if keep_going.is_err() {
                    break;
                }
            }
        });

        Self {
            focus_handle,
            bridge,
            state: BridgeState::new(endpoint),
            queue_filter: QueueFilter::All,
            file_type_filter: None,
            search_input,
            search_query_lower: String::new(),
            settings_open: false,
            settings_ui: SettingsViewState::default(),
            ui_theme: initial_theme,
            progress_windows: HashMap::new(),
            _event_task: event_task,
            _subscriptions: vec![search_sub, appearance_sub],
        }
    }

    pub fn effective_settings(&self) -> Settings {
        self.state.settings.clone().unwrap_or_default()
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
        self.state.set_sort(col);
        cx.notify();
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

    pub fn set_ui_theme(&mut self, pref: UiTheme, window: &mut Window, cx: &mut Context<Self>) {
        self.ui_theme = pref;
        let _ = save_ui_theme(&self.state.endpoint.config_dir, pref);
        apply_lindm_theme(resolve_theme_mode(pref, window.appearance()), cx);
        cx.notify();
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
        self.state.settings = Some(next.clone());
        self.bridge.save_settings(self.state.client.clone(), next);
        cx.notify();
    }

    /// Resets user preferences to `Settings::default()` without touching `auth.token`
    /// or `extension.token` on disk.
    pub fn reset_settings_to_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let defaults = Settings::default();
        self.state.settings = Some(defaults.clone());
        self.bridge
            .save_settings(self.state.client.clone(), defaults);
        self.set_ui_theme(UiTheme::Dark, window, cx);
        cx.notify();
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
        if self.state.notice.take().is_some() {
            cx.notify();
        }
    }

    pub fn pause_download(&mut self, id: String, _cx: &mut Context<Self>) {
        self.bridge.pause_download(self.state.client.clone(), id);
    }

    pub fn resume_download(&mut self, id: String, _cx: &mut Context<Self>) {
        self.bridge.resume_download(self.state.client.clone(), id);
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
        self.open_or_focus_progress_window_on_display(download_id, display_id, cx);
    }

    pub fn open_or_focus_progress_window_on_display(
        &mut self,
        download_id: String,
        display_id: Option<DisplayId>,
        cx: &mut Context<Self>,
    ) {
        if let Some((handle, _)) = self.progress_windows.get(&download_id).cloned() {
            if handle
                .update(cx, |_, progress_window, _| {
                    progress_window.activate_window();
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
        let default_conns = self.effective_settings().general.max_connections;
        let title = lindm_client::format_progress_window_title(&view);
        let options = progress_window_options(title, display_id, cx);
        let shell_weak = cx.entity().downgrade();
        let id_for_store = download_id.clone();

        let task = gpui_kit::open_window(options, cx, move |win, cx| {
            center_x11_window_if_applicable(win, PROGRESS_WINDOW_TARGET, PROGRESS_WINDOW_MIN, cx);
            cx.new(|cx| ProgressWindowView::new(view, default_conns, shell_weak, win, cx))
        });

        cx.spawn(async move |this, cx| {
            if let Ok((handle, entity)) = task.await {
                let _ = this.update(cx, |shell, _| {
                    shell
                        .progress_windows
                        .insert(id_for_store, (handle, entity.downgrade()));
                });
            }
        })
        .detach();
    }

    fn sync_progress_windows(&mut self, cx: &mut Context<Self>) {
        let default_conns = self.effective_settings().general.max_connections;
        let mut stale = Vec::new();
        for (id, (handle, weak_view)) in &self.progress_windows {
            let Some(snapshot) = self.state.model.get(id).cloned() else {
                let _ = handle.update(cx, |_, win, _| win.remove_window());
                stale.push(id.clone());
                continue;
            };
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
}

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let queue_counts = self.state.queue_counts();
        let file_counts = self.state.file_type_counts();
        let visible_ids = self.state.filtered_ids(
            self.queue_filter,
            self.file_type_filter,
            &self.search_query_lower,
        );
        let aggregate_speed = self.state.aggregate_speed_bps();

        v_flex()
            .key_context("LindmApp")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &OpenAddDialog, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.open_add_dialog(None, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                if !this.settings_open && !window.has_active_dialog(cx) {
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
                if this.settings_open
                    && !window.has_active_dialog(cx)
                    && !window.has_active_sheet(cx)
                {
                    this.close_settings(cx);
                } else {
                    cx.propagate();
                }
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
                h_flex()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(sidebar::render_sidebar(self, queue_counts, file_counts, cx))
                    .child(downloads::render_workspace(self, &visible_ids, cx))
                    .into_any_element()
            })
    }
}

fn main() -> anyhow::Result<ExitCode> {
    let opts = parse_cli_options()?;
    if opts.check_only {
        run_daemon_check("lindm-ui-gpui", opts.endpoint, true)?;
        return Ok(ExitCode::SUCCESS);
    }

    let endpoint = opts.endpoint;
    let initial_theme = load_initial_ui_theme(&endpoint.config_dir);
    let (bridge, rx) = DaemonBridge::start(endpoint.clone())?;
    let bridge_cell = std::cell::RefCell::new(Some((bridge, rx)));

    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            register_embedded_fonts(cx);
            let boot_mode = match initial_theme {
                UiTheme::Light => ThemeMode::Light,
                UiTheme::Dark | UiTheme::System => ThemeMode::Dark,
            };
            apply_lindm_theme(boot_mode, cx);

            cx.bind_keys([
                KeyBinding::new(ADD_SHORTCUT_KEY, OpenAddDialog, Some("LindmApp")),
                KeyBinding::new(SEARCH_SHORTCUT_KEY, FocusSearch, Some("LindmApp")),
                KeyBinding::new(PASTE_SHORTCUT_KEY, PasteUrl, Some("LindmApp")),
                KeyBinding::new("escape", EscapeAction, Some("LindmApp")),
            ]);

            let options = main_window_options(cx);
            let endpoint_for_window = endpoint.clone();
            let pair = bridge_cell.borrow_mut().take();
            gpui_kit::open_window(options, cx, move |window, cx| {
                window.set_window_title("rustdownload");
                center_x11_window_if_applicable(window, MAIN_WINDOW_TARGET, MAIN_WINDOW_MIN, cx);
                if initial_theme == UiTheme::System {
                    apply_lindm_theme(resolve_theme_mode(UiTheme::System, window.appearance()), cx);
                }
                cx.new(|cx| {
                    let (bridge, rx) = match pair {
                        Some(p) => p,
                        None => match DaemonBridge::start(endpoint_for_window.clone()) {
                            Ok(p) => p,
                            Err(err) => {
                                eprintln!("failed to restart daemon bridge: {err}");
                                std::process::exit(1);
                            }
                        },
                    };
                    AppShell::new(endpoint_for_window, bridge, rx, initial_theme, window, cx)
                })
            })
            .detach_and_log_err(cx);
        });

    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_check_and_rejects_unknown_flag() -> anyhow::Result<()> {
        let check = parse_cli_options_from(["--check".to_string()])?;
        assert!(check.check_only);

        let default = parse_cli_options_from(std::iter::empty())?;
        assert!(!default.check_only);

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
        assert!(gpui_kit::Keystroke::parse(ADD_SHORTCUT_KEY).is_ok());
        assert!(gpui_kit::Keystroke::parse(SEARCH_SHORTCUT_KEY).is_ok());
        assert!(gpui_kit::Keystroke::parse(PASTE_SHORTCUT_KEY).is_ok());
        assert!(gpui_kit::Keystroke::parse("escape").is_ok());
    }
}
