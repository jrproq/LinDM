use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use gtk4::gdk;
use gtk4::gio::{self, ApplicationFlags, ApplicationHoldGuard};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, BitsetIter, Box as GtkBox, Button, CallbackAction,
    CheckButton, CssProvider, CustomFilter, CustomSorter, DrawingArea, DropDown, Entry,
    EventControllerKey, FilterChange, FilterListModel, GestureClick, Grid, Image, Label, ListItem,
    ListView, MultiSelection, Orientation, Overlay, PackType, PolicyType, PopoverMenu, ProgressBar,
    PropagationPhase, Revealer, RevealerTransitionType, ScrolledWindow, SearchEntry, Separator,
    Shortcut, ShortcutController, ShortcutScope, ShortcutTrigger, SignalListItemFactory,
    SortListModel, SorterChange, SpinButton, Stack, StackTransitionType, StringList, StringObject,
    Switch, ToggleButton, Window, WindowControls, WindowGroup, WindowHandle, INVALID_LIST_POSITION,
};
use lindm_client::{
    apply_never_show_completion_dialog, clipboard_download_url, compare_download_views,
    completion_dialog_subtitle, count_label, detect_newly_started_ids, filter_view_ids,
    format_bandwidth, format_batch_status, format_bytes, format_bytes_precise, format_eta_verbose,
    format_last_try, format_pairing_banner_label, format_progress_window_title,
    format_properties_file_size, format_properties_status, format_remaining_time, format_speed,
    format_speed_precise, format_table_size, format_timestamp_local, is_pausable_status,
    is_resumable_status, last_try_timestamp, load_ui_layout, load_ui_theme, matches_search,
    non_empty_trimmed, parent_folder, persist_disable_completion_dialog, redownload_request,
    sanitize_disconnect_message, save_ui_layout, segment_bar_slices, segment_fraction,
    should_delete_file_for, snapshot_completed_ids, CreateDownloadRequest, DaemonClient,
    DaemonEndpoint, DaemonEvent, DownloadItem, DownloadOptions, DownloadTableModel, DownloadView,
    PairingQueue, PairingRequest, RemoveMode, SelectionSummary, SettingsTab, SortColumn,
    SortDirection, UiLayoutPrefs, UiTheme, PAIRING_APPROVE_DELAY, PAIRING_BANNER_TTL,
};
use lindm_core::{
    validate_download_url, PersistedStatus, ProxyMode, ProxySettings, SegmentSnapshot, Settings,
    MAX_CONNECTIONS, MIN_CONNECTIONS,
};
use tokio::sync::{mpsc, watch};

use crate::settings_dialog::{build_inline_settings_view, InlineSettingsView};
use crate::tray::{
    open_http_url, open_with_default_app, send_completion_notification, spawn_tray, LindmTray,
    TrayCommand,
};

pub const APP_ID: &str = "io.github.lindm.ui";
pub const APP_ICON_NAME: &str = "lindm";
pub const MAIN_WINDOW_DEFAULT_WIDTH: i32 = 980;
pub const PROGRESS_WINDOW_DEFAULT_WIDTH: i32 = 580;
pub const PROGRESS_WINDOW_DEFAULT_HEIGHT: i32 = 384;
pub const NARROW_RAIL_BREAKPOINT: i32 = 780;
const RAIL_EXPANDED_WIDTH: i32 = 224;
const RAIL_COMPACT_WIDTH: i32 = 56;
const STACK_TRANSITION_MS: u32 = 140;
const REVEALER_TRANSITION_MS: u32 = 160;
const LINUX_UPDATE_COMMAND: &str =
    "curl -fsSL https://raw.githubusercontent.com/jrproq/LinDM/main/install.sh | bash";
const STATUS_TRANSIENT_TTL: Duration = Duration::from_secs(4);
const LAYOUT_SAVE_DEBOUNCE: Duration = Duration::from_millis(250);

pub(crate) fn animations_enabled() -> bool {
    gtk4::Settings::default().is_none_or(|s| s.is_gtk_enable_animations())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueueFilter {
    #[default]
    All,
    Active,
    Paused,
    Completed,
    Failed,
}

impl QueueFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Active,
        Self::Paused,
        Self::Completed,
        Self::Failed,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All Downloads",
            Self::Active => "Active",
            Self::Paused => "Paused",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
        }
    }

    pub const fn icon_name(self) -> &'static str {
        match self {
            Self::All => "folder-download-symbolic",
            Self::Active => "media-playback-start-symbolic",
            Self::Paused => "media-playback-pause-symbolic",
            Self::Completed => "object-select-symbolic",
            Self::Failed => "dialog-error-symbolic",
        }
    }

    pub fn matches(self, view: &DownloadView) -> bool {
        match self {
            Self::All => true,
            Self::Active => matches!(
                view.item.status,
                PersistedStatus::Downloading | PersistedStatus::Queued
            ),
            Self::Paused => view.item.status == PersistedStatus::Paused,
            Self::Completed => view.item.status == PersistedStatus::Completed,
            Self::Failed => view.item.status == PersistedStatus::Failed,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueueCounts {
    pub all: usize,
    pub active: usize,
    pub paused: usize,
    pub completed: usize,
    pub failed: usize,
}

impl QueueCounts {
    pub fn from_model(model: &DownloadTableModel) -> Self {
        let mut counts = Self::default();
        for view in model.iter() {
            counts.all += 1;
            match view.item.status {
                PersistedStatus::Downloading | PersistedStatus::Queued => counts.active += 1,
                PersistedStatus::Paused => counts.paused += 1,
                PersistedStatus::Completed => counts.completed += 1,
                PersistedStatus::Failed => counts.failed += 1,
            }
        }
        counts
    }

    pub const fn for_filter(self, filter: QueueFilter) -> usize {
        match filter {
            QueueFilter::All => self.all,
            QueueFilter::Active => self.active,
            QueueFilter::Paused => self.paused,
            QueueFilter::Completed => self.completed,
            QueueFilter::Failed => self.failed,
        }
    }
}

const SORT_OPTIONS: [(SortColumn, &str); 5] = [
    (SortColumn::LastTry, "Recent"),
    (SortColumn::FileName, "Name"),
    (SortColumn::Size, "Size"),
    (SortColumn::Status, "Status"),
    (SortColumn::Bandwidth, "Speed"),
];

fn sort_index_for_column(col: SortColumn) -> u32 {
    SORT_OPTIONS
        .iter()
        .position(|(c, _)| *c == col)
        .unwrap_or(0) as u32
}

fn sort_column_for_index(idx: u32) -> SortColumn {
    SORT_OPTIONS
        .get(idx as usize)
        .map_or(SortColumn::LastTry, |(c, _)| *c)
}

pub fn isolate_window_in_group(win: &Window) -> WindowGroup {
    let group = WindowGroup::new();
    group.add_window(win);
    group
}

// Unhides, unminimizes, and re-presents once mapped so X11/Wayland WMs raise
// newly spawned or background windows over a foreground browser.
fn bring_window_to_front(win: &impl IsA<Window>) {
    let win: &Window = win.upcast_ref();
    win.set_visible(true);
    win.unminimize();
    win.present();
    let win_idle = win.downgrade();
    glib::idle_add_local_once(move || {
        if let Some(w) = win_idle.upgrade() {
            if w.is_visible() {
                w.unminimize();
                w.present();
            }
        }
    });
}

pub(crate) fn spawn_rt_local<F, T, C>(rt: &Arc<tokio::runtime::Runtime>, task: F, on_done: C)
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
    C: FnOnce(Result<T, tokio::task::JoinError>) + 'static,
{
    let rt = Arc::clone(rt);
    glib::MainContext::default().spawn_local(async move {
        let res = rt.spawn(task).await;
        on_done(res);
    });
}

pub(crate) fn copy_to_clipboard(text: &str) -> bool {
    if let Some(display) = gdk::Display::default() {
        display.clipboard().set_text(text);
        true
    } else {
        false
    }
}

pub(crate) fn set_margins(widget: &impl WidgetExt, margin: i32) {
    widget.set_margin_top(margin);
    widget.set_margin_bottom(margin);
    widget.set_margin_start(margin);
    widget.set_margin_end(margin);
}

fn open_path_async(rt: &Arc<tokio::runtime::Runtime>, path: PathBuf) {
    rt.spawn(async move {
        open_with_default_app(&path).await;
    });
}

pub(crate) fn attach_escape_close(dialog: &Window) {
    let sc = ShortcutController::new();
    sc.set_scope(ShortcutScope::Local);
    let dlg = dialog.downgrade();
    sc.add_shortcut(Shortcut::new(
        ShortcutTrigger::parse_string("Escape"),
        Some(CallbackAction::new(move |_, _| {
            if let Some(d) = dlg.upgrade() {
                d.close();
            }
            glib::Propagation::Stop
        })),
    ));
    dialog.add_controller(sc);
}

fn is_editable_focused(window: &ApplicationWindow) -> bool {
    GtkWindowExt::focus(window).is_some_and(|w| w.is::<gtk4::Editable>())
}

fn is_focus_inside_list_row(widget: &gtk4::Widget, list_view: &ListView) -> bool {
    let mut cur = Some(widget.clone());
    while let Some(w) = cur {
        if w == *list_view {
            return false;
        }
        if w.css_name() == "row" {
            return true;
        }
        cur = w.parent();
    }
    false
}

fn should_send_completion_notification(show_dialog: bool, app_active: bool) -> bool {
    !show_dialog || !app_active
}

const COMPACT_CSS: &str = r#"
/* LinDM Obsidian Slate & Signal Tangerine Transfer Workbench (GTK4, Light/Dark/HighContrast) */

/* Base Light Theme (Clean Paper & Obsidian Ink) */
window.lindm-light:not(.lindm-hc) {
    background-color: #FFFFFF;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) .dim-label {
    color: #4E5B6E;
    opacity: 1.0;
}
window.lindm-light:not(.lindm-hc) separator {
    background-color: #E2E7EF;
    min-height: 1px;
    min-width: 1px;
}
window.lindm-light:not(.lindm-hc) entry,
window.lindm-light:not(.lindm-hc) passwordentry,
window.lindm-light:not(.lindm-hc) spinbutton {
    background-image: none;
    background-color: #FFFFFF;
    color: #111621;
    border: 1px solid #687486;
    border-radius: 6px;
    box-shadow: none;
    transition: border-color 120ms ease-out, box-shadow 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) entry:disabled,
window.lindm-light:not(.lindm-hc) passwordentry:disabled,
window.lindm-light:not(.lindm-hc) spinbutton:disabled {
    background-color: #F4F6F9;
    color: #4E5B6E;
    border-color: #CBD5E1;
}
window.lindm-light:not(.lindm-hc) entry placeholder,
window.lindm-light:not(.lindm-hc) passwordentry placeholder {
    color: #4E5B6E;
}
window.lindm-light:not(.lindm-hc) spinbutton > text {
    background-color: transparent;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) spinbutton > button {
    background-image: none;
    background-color: transparent;
    color: #111621;
    border: none;
    box-shadow: none;
    transition: background-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) spinbutton > button:hover {
    background-color: #ECEFF5;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link) {
    background-image: none;
    background-color: #F6F8FB;
    color: #111621;
    border: 1px solid #687486;
    border-radius: 6px;
    box-shadow: none;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:hover,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):hover {
    background-color: #ECEFF5;
    border-color: #111621;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:active,
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:checked,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):active {
    background-color: #DDE4EE;
    border-color: #111621;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:disabled,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):disabled {
    background-color: #F4F6F9;
    color: #4E5B6E;
    border-color: #CBD5E1;
    opacity: 0.72;
}
window.lindm-light:not(.lindm-hc) popover > contents {
    background-image: none;
    background-color: #FFFFFF;
    color: #111621;
    border: 1px solid #687486;
    border-radius: 8px;
}
window.lindm-light:not(.lindm-hc) popover listview,
window.lindm-light:not(.lindm-hc) popover listview > row,
window.lindm-light:not(.lindm-hc) popover.menu modelbutton {
    background-color: transparent;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) popover listview > row:hover,
window.lindm-light:not(.lindm-hc) popover.menu modelbutton:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) popover.menu modelbutton:focus-visible {
    background-color: #ECEFF5;
    outline: 1.5px solid #334155;
    outline-offset: -2px;
}
window.lindm-light:not(.lindm-hc) popover.menu modelbutton:disabled {
    color: #4E5B6E;
    opacity: 0.48;
}
window.lindm-light:not(.lindm-hc) popover listview > row:selected,
window.lindm-light:not(.lindm-hc) popover listview > row:selected:hover {
    background-color: #E6ECF4;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) checkbutton > label {
    color: #111621;
}
window.lindm-light:not(.lindm-hc) checkbutton > check {
    background-image: none;
    background-color: #FFFFFF;
    border: 1.5px solid #687486;
    border-radius: 4px;
    color: transparent;
    box-shadow: none;
    min-width: 16px;
    min-height: 16px;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) checkbutton:hover > check {
    border-color: #111621;
    background-color: #F4F6F9;
}
window.lindm-light:not(.lindm-hc) checkbutton:checked > check {
    background-image: none;
    background-color: #334155;
    border-color: #334155;
    color: #FFFFFF;
    -gtk-icon-source: -gtk-icontheme("object-select-symbolic");
}
window.lindm-light:not(.lindm-hc) checkbutton:checked:hover > check {
    background-color: #1E293B;
    border-color: #1E293B;
    color: #FFFFFF;
}
window.lindm-light:not(.lindm-hc) checkbutton:disabled > check,
window.lindm-light:not(.lindm-hc) checkbutton:disabled > radio {
    opacity: 0.5;
}
window.lindm-light:not(.lindm-hc) checkbutton > radio {
    background-image: none;
    background-color: #FFFFFF;
    border: 1.5px solid #687486;
    border-radius: 999px;
    box-shadow: none;
    min-width: 16px;
    min-height: 16px;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) checkbutton:hover > radio {
    border-color: #111621;
    background-color: #F4F6F9;
}
window.lindm-light:not(.lindm-hc) checkbutton:checked > radio {
    background-image: none;
    background-color: #334155;
    border-color: #334155;
    color: #FFFFFF;
}
window.lindm-light:not(.lindm-hc) checkbutton:checked:hover > radio {
    background-color: #1E293B;
    border-color: #1E293B;
    color: #FFFFFF;
}
window.lindm-light:not(.lindm-hc) switch.lindm-switch {
    background-image: none;
    background-color: #CBD5E1;
    border: 1px solid #687486;
    border-radius: 999px;
    min-width: 38px;
    min-height: 22px;
    padding: 2px;
    box-shadow: none;
    color: transparent;
    transition: background-color 140ms ease-out, border-color 140ms ease-out;
}
window.lindm-light:not(.lindm-hc) switch.lindm-switch > slider {
    background-image: none;
    background-color: #FFFFFF;
    border: none;
    border-radius: 999px;
    min-width: 16px;
    min-height: 16px;
    box-shadow: 0 1px 2px rgba(17, 22, 33, 0.20);
    transition: transform 140ms ease-out, background-color 140ms ease-out;
}
window.lindm-light:not(.lindm-hc) switch.lindm-switch:checked {
    background-color: #334155;
    border-color: #334155;
}
window.lindm-light:not(.lindm-hc) switch.lindm-switch:disabled {
    opacity: 0.45;
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header windowcontrols > button {
    background-image: none;
    background-color: transparent;
    color: #4E5B6E;
    border: none;
    border-radius: 6px;
    box-shadow: none;
    min-width: 26px;
    min-height: 26px;
    padding: 2px;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header windowcontrols > button:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header windowcontrols > button.close:hover {
    background-color: #B91C1C;
    color: #FFFFFF;
}

/* Base Dark Theme (Obsidian Slate Workbench) */
window.lindm-dark:not(.lindm-hc) {
    background-color: #0F131A;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) .dim-label {
    color: #9CA8BC;
    opacity: 1.0;
}
window.lindm-dark:not(.lindm-hc) separator {
    background-color: #202736;
    min-height: 1px;
    min-width: 1px;
}
window.lindm-dark:not(.lindm-hc) entry,
window.lindm-dark:not(.lindm-hc) passwordentry,
window.lindm-dark:not(.lindm-hc) spinbutton {
    background-image: none;
    background-color: #0C1016;
    color: #EDF1F7;
    border: 1px solid #6D7A8E;
    border-radius: 6px;
    box-shadow: none;
    transition: border-color 120ms ease-out, box-shadow 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) entry:disabled,
window.lindm-dark:not(.lindm-hc) passwordentry:disabled,
window.lindm-dark:not(.lindm-hc) spinbutton:disabled {
    background-color: #141923;
    color: #9CA8BC;
    border-color: rgba(255, 255, 255, 0.12);
}
window.lindm-dark:not(.lindm-hc) entry placeholder,
window.lindm-dark:not(.lindm-hc) passwordentry placeholder {
    color: #9CA8BC;
}
window.lindm-dark:not(.lindm-hc) spinbutton > text {
    background-color: transparent;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) spinbutton > button {
    background-image: none;
    background-color: transparent;
    color: #EDF1F7;
    border: none;
    box-shadow: none;
    transition: background-color 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) spinbutton > button:hover {
    background-color: #1A202D;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link) {
    background-image: none;
    background-color: #181E2A;
    color: #EDF1F7;
    border: 1px solid #6D7A8E;
    border-radius: 6px;
    box-shadow: none;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:hover,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):hover {
    background-color: #1E2636;
    border-color: #9CA8BC;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:active,
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:checked,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):active {
    background-color: #242D40;
    border-color: #9CA8BC;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:disabled,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):disabled {
    background-color: #141923;
    color: #9CA8BC;
    border-color: rgba(255, 255, 255, 0.12);
    opacity: 0.72;
}
window.lindm-dark:not(.lindm-hc) popover > contents {
    background-image: none;
    background-color: #181E2A;
    color: #EDF1F7;
    border: 1px solid #6D7A8E;
    border-radius: 8px;
}
window.lindm-dark:not(.lindm-hc) popover listview,
window.lindm-dark:not(.lindm-hc) popover listview > row,
window.lindm-dark:not(.lindm-hc) popover.menu modelbutton {
    background-color: transparent;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) popover listview > row:hover,
window.lindm-dark:not(.lindm-hc) popover.menu modelbutton:hover {
    background-color: #1E2636;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) popover.menu modelbutton:focus-visible {
    background-color: #1E2636;
    outline: 1.5px solid #CBD5E1;
    outline-offset: -2px;
}
window.lindm-dark:not(.lindm-hc) popover.menu modelbutton:disabled {
    color: #9CA8BC;
    opacity: 0.48;
}
window.lindm-dark:not(.lindm-hc) popover listview > row:selected,
window.lindm-dark:not(.lindm-hc) popover listview > row:selected:hover {
    background-color: #242D40;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) checkbutton > label {
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) checkbutton > check {
    background-image: none;
    background-color: #0C1016;
    border: 1.5px solid #6D7A8E;
    border-radius: 4px;
    color: transparent;
    box-shadow: none;
    min-width: 16px;
    min-height: 16px;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) checkbutton:hover > check {
    border-color: #EDF1F7;
    background-color: #181E2A;
}
window.lindm-dark:not(.lindm-hc) checkbutton:checked > check {
    background-image: none;
    background-color: #5E718D;
    border-color: #5E718D;
    color: #EDF1F7;
    -gtk-icon-source: -gtk-icontheme("object-select-symbolic");
}
window.lindm-dark:not(.lindm-hc) checkbutton:checked:hover > check {
    background-color: #6E82A0;
    border-color: #6E82A0;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) checkbutton:disabled > check,
window.lindm-dark:not(.lindm-hc) checkbutton:disabled > radio {
    opacity: 0.5;
}
window.lindm-dark:not(.lindm-hc) checkbutton > radio {
    background-image: none;
    background-color: #0C1016;
    border: 1.5px solid #6D7A8E;
    border-radius: 999px;
    box-shadow: none;
    min-width: 16px;
    min-height: 16px;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) checkbutton:hover > radio {
    border-color: #EDF1F7;
    background-color: #181E2A;
}
window.lindm-dark:not(.lindm-hc) checkbutton:checked > radio {
    background-image: none;
    background-color: #5E718D;
    border-color: #5E718D;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) checkbutton:checked:hover > radio {
    background-color: #6E82A0;
    border-color: #6E82A0;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) switch.lindm-switch {
    background-image: none;
    background-color: #202736;
    border: 1px solid #6D7A8E;
    border-radius: 999px;
    min-width: 38px;
    min-height: 22px;
    padding: 2px;
    box-shadow: none;
    color: transparent;
    transition: background-color 140ms ease-out, border-color 140ms ease-out;
}
window.lindm-dark:not(.lindm-hc) switch.lindm-switch > slider {
    background-image: none;
    background-color: #EDF1F7;
    border: none;
    border-radius: 999px;
    min-width: 16px;
    min-height: 16px;
    box-shadow: none;
    transition: transform 140ms ease-out, background-color 140ms ease-out;
}
window.lindm-dark:not(.lindm-hc) switch.lindm-switch:checked {
    background-color: #5E718D;
    border-color: #6D7A8E;
}
window.lindm-dark:not(.lindm-hc) switch.lindm-switch:disabled {
    opacity: 0.45;
}
window.lindm-dark:not(.lindm-hc) .lindm-workspace-header windowcontrols > button {
    background-image: none;
    background-color: transparent;
    color: #9CA8BC;
    border: none;
    border-radius: 6px;
    box-shadow: none;
    min-width: 26px;
    min-height: 26px;
    padding: 2px;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) .lindm-workspace-header windowcontrols > button:hover {
    background-color: #1A202D;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) .lindm-workspace-header windowcontrols > button.close:hover {
    background-color: #C82333;
    color: #FFFFFF;
}

/* Split Shell Titlebar + Left Navigation Rail */
.lindm-titlebar {
    padding: 0;
    margin: 0;
}
.lindm-rail-top,
.lindm-rail {
    border-right: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-rail-top,
window.lindm-light:not(.lindm-hc) .lindm-rail {
    background-color: #F4F6F9;
    border-right-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-rail-top,
window.lindm-dark:not(.lindm-hc) .lindm-rail {
    background-color: #0B0E13;
    border-right-color: #1C2230;
}
.lindm-rail-top {
    padding: 8px 12px;
    min-height: 46px;
}
.lindm-rail-compact .lindm-rail-top {
    padding: 0 10px;
}
.lindm-rail {
    padding: 8px 10px 10px 10px;
}
.lindm-rail-compact .lindm-rail {
    padding: 8px 6px 10px 6px;
}
.lindm-brand-wordmark {
    font-weight: 700;
    font-size: 1.02em;
    letter-spacing: -0.015em;
}
.lindm-rail-toggle-btn {
    min-width: 28px;
    min-height: 28px;
    padding: 2px;
    border-radius: 6px;
}

/* Workspace Header (open surface continuity, no harsh full-width bottom rule) */
.lindm-workspace-header {
    padding: 8px 18px;
    min-height: 46px;
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header {
    background-color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) .lindm-workspace-header {
    background-color: #0F131A;
}
.lindm-view-title {
    font-weight: 700;
    font-size: 1.10em;
    letter-spacing: -0.015em;
}
.lindm-count-pill {
    background-color: alpha(currentColor, 0.08);
    border-radius: 5px;
    padding: 1px 7px;
    font-size: 0.80em;
    font-weight: 600;
}
window.lindm-light:not(.lindm-hc) .lindm-count-pill {
    background-color: #ECEFF5;
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-count-pill {
    background-color: #181E2A;
    color: #9CA8BC;
}
.lindm-header-throughput {
    border-radius: 6px;
    padding: 3px 9px;
    font-size: 0.84em;
}
window.lindm-light:not(.lindm-hc) .lindm-header-throughput {
    background-color: #F6F8FB;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-throughput {
    background-color: #141923;
}

/* Primary CTA Button: Deepened Tangerine in Light, Signal Tangerine/Obsidian Ink in Dark */
button.suggested-action.lindm-primary-btn {
    border-radius: 6px;
    font-weight: 600;
    padding: 4px 10px;
    min-height: 30px;
    transition: background-color 110ms ease-out, border-color 110ms ease-out;
}
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn {
    background-image: none;
    background-color: #B54D04;
    color: #FFFFFF;
    border: 1px solid #B54D04;
}
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn:hover {
    background-color: #9E4303;
    border-color: #9E4303;
}
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn:active {
    background-color: #863802;
    border-color: #863802;
}
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn {
    background-image: none;
    background-color: #F1892D;
    color: #0B0E13;
    border: 1px solid #F1892D;
}
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn:hover {
    background-color: #F59A47;
    border-color: #F59A47;
}
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn:active {
    background-color: #D9751E;
    border-color: #D9751E;
}
button.suggested-action.lindm-primary-btn:disabled,
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn:disabled,
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn:disabled {
    background-image: none;
    background-color: alpha(currentColor, 0.10);
    color: alpha(currentColor, 0.45);
    border-color: alpha(currentColor, 0.12);
}

/* Rail Navigation Buttons with Detached 3px x 16px Selection Pill */
.lindm-nav-btn {
    border-radius: 6px;
    padding: 0;
    min-height: 34px;
    -gtk-icon-palette: error currentColor, warning currentColor, success currentColor;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window:not(.lindm-hc) .lindm-nav-btn {
    border: none;
    box-shadow: none;
    background-image: none;
    background-color: transparent;
}
.lindm-nav-inner {
    padding: 6px 10px 6px 12px;
}
.lindm-rail-compact .lindm-nav-inner {
    padding: 6px;
}
.lindm-nav-indicator {
    min-width: 3px;
    min-height: 16px;
    border-radius: 2px;
    margin-left: 2px;
    background-color: transparent;
    opacity: 0.0;
    transition: opacity 130ms ease-out, background-color 130ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:checked .lindm-nav-indicator {
    background-color: #B54D04;
    opacity: 1.0;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:checked .lindm-nav-indicator {
    background-color: #F1892D;
    opacity: 1.0;
}
window.lindm-hc .lindm-nav-btn:checked .lindm-nav-indicator {
    background-color: currentColor;
    opacity: 1.0;
}
.lindm-rail.lindm-settings-open .lindm-nav-btn:checked:not(.lindm-settings-nav) .lindm-nav-indicator {
    opacity: 0.0;
}
window:not(.lindm-hc) .lindm-nav-btn:hover {
    background-color: alpha(currentColor, 0.06);
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn {
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn {
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:hover {
    background-color: #1A202D;
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:active {
    background-color: #DDE4EE;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:active {
    background-color: #242D40;
    color: #FFFFFF;
}
.lindm-nav-btn:checked {
    font-weight: 600;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:checked {
    background-color: #E6ECF4;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:checked {
    background-color: #1E2636;
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:focus-visible {
    outline: 1.5px solid #334155;
    outline-offset: -2px;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:focus-visible {
    outline: 1.5px solid #CBD5E1;
    outline-offset: -2px;
}
window.lindm-light:not(.lindm-hc) .lindm-rail.lindm-settings-open .lindm-nav-btn:checked:not(.lindm-settings-nav),
window.lindm-dark:not(.lindm-hc) .lindm-rail.lindm-settings-open .lindm-nav-btn:checked:not(.lindm-settings-nav),
.lindm-rail.lindm-settings-open .lindm-nav-btn:checked:not(.lindm-settings-nav) {
    background-color: transparent;
    font-weight: 500;
}
window.lindm-dark:not(.lindm-hc) *:focus-visible {
    outline-color: #CBD5E1;
}
window.lindm-light:not(.lindm-hc) *:focus-visible {
    outline-color: #334155;
}
window.lindm-dark:not(.lindm-hc) entry:focus-within,
window.lindm-dark:not(.lindm-hc) passwordentry:focus-within,
window.lindm-dark:not(.lindm-hc) spinbutton:focus-within {
    border-color: #9CA8BC;
    box-shadow: inset 0 0 0 1px #9CA8BC;
}
window.lindm-light:not(.lindm-hc) entry:focus-within,
window.lindm-light:not(.lindm-hc) passwordentry:focus-within,
window.lindm-light:not(.lindm-hc) spinbutton:focus-within {
    border-color: #334155;
    box-shadow: inset 0 0 0 1px #334155;
}
.lindm-nav-count {
    font-size: 0.78em;
    font-weight: 600;
    padding: 1px 6px;
    border-radius: 4px;
    background-color: alpha(currentColor, 0.08);
}

/* Flat Header Controls (borderless at rest, hover wash only) */
.lindm-header-flat-btn {
    border-radius: 6px;
    min-height: 28px;
    padding: 3px 8px;
    border: none;
    background-image: none;
    background-color: transparent;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
.lindm-header-flat-btn:hover {
    background-color: alpha(currentColor, 0.07);
}
window.lindm-light:not(.lindm-hc) .lindm-header-flat-btn {
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn {
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-header-flat-btn:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn:hover {
    background-color: #1A202D;
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-header-flat-btn:active {
    background-color: #DDE4EE;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn:active {
    background-color: #242D40;
    color: #FFFFFF;
}
.lindm-header-flat-btn:disabled {
    opacity: 0.45;
}
.lindm-header-flat-btn:checked {
    background-color: alpha(currentColor, 0.12);
}
window.lindm-light:not(.lindm-hc) .lindm-header-flat-btn:checked {
    background-color: #E6ECF4;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn:checked {
    background-color: #1E2636;
    color: #EDF1F7;
}
.lindm-icon-btn {
    min-width: 28px;
    min-height: 28px;
    padding: 2px 6px;
}
.lindm-sort-dropdown > button {
    min-height: 28px;
    padding: 2px 8px;
    border-radius: 6px;
    border: none;
    box-shadow: none;
    background-image: none;
    background-color: transparent;
    transition: background-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) dropdown.lindm-sort-dropdown > button {
    border: none;
    background-color: transparent;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) dropdown.lindm-sort-dropdown > button {
    border: none;
    background-color: transparent;
    color: #EDF1F7;
}
.lindm-sort-dropdown > button:hover {
    background-color: alpha(currentColor, 0.07);
}
window.lindm-light:not(.lindm-hc) dropdown.lindm-sort-dropdown > button:hover {
    background-color: #ECEFF5;
}
window.lindm-dark:not(.lindm-hc) dropdown.lindm-sort-dropdown > button:hover {
    background-color: #1A202D;
}

/* Search Bar */
.lindm-search-bar {
    padding: 8px 18px;
    border-bottom: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-search-bar {
    background-color: #F6F8FB;
    border-bottom-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-search-bar {
    background-color: #141923;
    border-bottom-color: #202736;
}

/* Transfer List (scannable dense rows, fixed slot geometry) */
window:not(.lindm-hc) listview.lindm-transfer-list {
    background-color: transparent;
}
listview.lindm-transfer-list > row {
    padding: 0;
    margin: 0;
    min-height: 88px;
    border-bottom: 1px solid alpha(currentColor, 0.07);
    transition: background-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row {
    background-color: transparent;
    border-bottom-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row {
    background-color: transparent;
    border-bottom-color: #1C2230;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:hover:not(:selected) {
    background-color: #F6F8FB;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:hover:not(:selected) {
    background-color: #141923;
}
window.lindm-hc.lindm-light listview.lindm-transfer-list > row:selected {
    background-color: #000000;
    color: #FFFFFF;
    box-shadow: inset 3px 0 0 #FFFFFF;
}
window.lindm-hc.lindm-dark listview.lindm-transfer-list > row:selected {
    background-color: #FFFFFF;
    color: #000000;
    box-shadow: inset 3px 0 0 #000000;
}
window.lindm-hc listview.lindm-transfer-list > row:selected .dim-label,
window.lindm-hc listview.lindm-transfer-list > row:selected .lindm-row-action-btn,
window.lindm-hc listview.lindm-transfer-list > row:selected .lindm-file-icon-box,
window.lindm-hc listview.lindm-transfer-list > row:selected .lindm-inline-progress {
    color: inherit;
    opacity: 1.0;
}
window.lindm-hc .lindm-inline-progress trough {
    background-color: alpha(currentColor, 0.28);
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected {
    background-color: #E6ECF4;
    color: #111621;
    box-shadow: inset 3px 0 0 #B54D04;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected {
    background-color: #1E2636;
    color: #EDF1F7;
    box-shadow: inset 3px 0 0 #F1892D;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:focus-visible {
    outline: 1.5px solid #334155;
    outline-offset: -2px;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:focus-visible {
    outline: 1.5px solid #CBD5E1;
    outline-offset: -2px;
}

.lindm-transfer-row {
    padding: 12px 18px;
}
.lindm-file-icon-box {
    min-width: 28px;
    min-height: 28px;
    border-radius: 6px;
    background-color: alpha(currentColor, 0.05);
}
window.lindm-light:not(.lindm-hc) .lindm-file-icon-box {
    background-color: #F0F3F8;
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-file-icon-box {
    background-color: #141923;
    color: #9CA8BC;
}
.lindm-filename-label {
    font-weight: 600;
    font-size: 0.96em;
}
.lindm-row-size {
    font-size: 0.85em;
    font-weight: 500;
}
.lindm-row-metric {
    font-size: 0.84em;
    font-weight: 600;
}
.lindm-row-meta {
    font-size: 0.84em;
}
.lindm-row-progress-slot {
    min-height: 8px;
}
.lindm-row-action-btn {
    min-width: 28px;
    min-height: 28px;
    padding: 4px;
    border-radius: 6px;
    border: none;
    background-image: none;
    background-color: transparent;
    transition: background-color 110ms ease-out, color 110ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-row-action-btn {
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-row-action-btn {
    color: #9CA8BC;
}
.lindm-row-action-btn:hover {
    background-color: alpha(currentColor, 0.10);
}
window.lindm-light:not(.lindm-hc) .lindm-row-action-btn:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-row-action-btn:hover {
    background-color: #242D40;
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-row-action-btn:active {
    background-color: #DDE4EE;
}
window.lindm-dark:not(.lindm-hc) .lindm-row-action-btn:active {
    background-color: #2A3449;
}
.lindm-row-action-btn:disabled {
    opacity: 0.4;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-row-action-btn,
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-file-icon-box {
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-row-action-btn,
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-file-icon-box {
    color: #EDF1F7;
}

/* Inline Progress Track (4px sleek horizontal bar, exact P3 semantics) */
.lindm-inline-progress {
    min-width: 0;
    min-height: 4px;
    margin: 2px 0;
    padding: 0;
}
.lindm-inline-progress trough {
    min-width: 0;
    min-height: 4px;
    margin: 0;
    padding: 0;
    border-radius: 2px;
    background-color: alpha(currentColor, 0.14);
    border: none;
}
window.lindm-light:not(.lindm-hc) .lindm-inline-progress trough {
    background-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-inline-progress trough {
    background-color: #222938;
}
.lindm-inline-progress progress {
    min-width: 0;
    min-height: 4px;
    margin: 0;
    padding: 0;
    border-radius: 2px;
    background-color: currentColor;
    border: none;
    transition: background-color 140ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-inline-progress progress {
    background-color: #B54D04;
}
window.lindm-dark:not(.lindm-hc) .lindm-inline-progress progress {
    background-color: #F1892D;
}
window.lindm-light:not(.lindm-hc) .lindm-inline-progress.lindm-inline-paused progress {
    background-color: #5A677A;
}
window.lindm-dark:not(.lindm-hc) .lindm-inline-progress.lindm-inline-paused progress {
    background-color: #909EB2;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-inline-progress trough {
    background-color: #CED6E4;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-inline-progress trough {
    background-color: #111621;
}

/* Semantic Status Colors (WCAG AA Verified on Canvas, Rail, and Selected Row) */
.lindm-numeric {
    font-variant-numeric: tabular-nums;
}
window.lindm-light:not(.lindm-hc) .lindm-status-complete {
    color: #137538;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-complete {
    color: #4ADE80;
}
window.lindm-light:not(.lindm-hc) .lindm-status-downloading {
    color: #A84704;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-downloading {
    color: #F1892D;
}
window.lindm-light:not(.lindm-hc) .lindm-status-warning {
    color: #9A4506;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-warning {
    color: #FBBF24;
}
window.lindm-light:not(.lindm-hc) .lindm-status-error {
    color: #B91C1C;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-error {
    color: #F87171;
}
window.lindm-dark:not(.lindm-hc) button.destructive-action.flat {
    color: #F87171;
}

/* Modern Inline Settings & Tonal Preference Groups */
.lindm-settings-header {
    padding: 4px 16px 8px 16px;
}
.lindm-tab-btn {
    border-radius: 6px;
    padding: 6px 12px;
    min-height: 30px;
    border: none;
    background-image: none;
    background-color: transparent;
    font-weight: 500;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-tab-btn {
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-tab-btn {
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-tab-btn:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-tab-btn:hover {
    background-color: #1A202D;
    color: #EDF1F7;
}
.lindm-tab-btn:checked {
    font-weight: 600;
}
window.lindm-light:not(.lindm-hc) .lindm-tab-btn:checked {
    background-color: #E6ECF4;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-tab-btn:checked {
    background-color: #1E2636;
    color: #EDF1F7;
}
.lindm-pref-group {
    border-radius: 8px;
}
window.lindm-light:not(.lindm-hc) .lindm-pref-group {
    background-color: #F6F8FB;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.70);
}
window.lindm-dark:not(.lindm-hc) .lindm-pref-group {
    background-color: #141923;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.05);
}
.lindm-pref-row {
    padding: 12px 14px;
    min-height: 44px;
}
.lindm-pref-title {
    font-weight: 500;
    font-size: 0.94em;
}
.lindm-pref-desc {
    font-size: 0.82em;
}
.lindm-pref-sep {
    margin: 0 14px;
}
window.lindm-light:not(.lindm-hc) .lindm-pref-sep {
    background-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-pref-sep {
    background-color: #202736;
}

/* Segmented Theme Control (System | Light | Dark) */
.lindm-segmented {
    border-radius: 7px;
    padding: 2px;
}
window.lindm-light:not(.lindm-hc) .lindm-segmented {
    background-color: #E6ECF4;
}
window.lindm-dark:not(.lindm-hc) .lindm-segmented {
    background-color: #0C1016;
}
.lindm-seg-btn {
    border-radius: 5px;
    padding: 4px 12px;
    min-height: 26px;
    border: none;
    box-shadow: none;
    background-image: none;
    background-color: transparent;
    font-size: 0.88em;
    font-weight: 500;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-seg-btn {
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-seg-btn {
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-seg-btn:hover {
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-seg-btn:hover {
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-seg-btn:checked {
    background-color: #FFFFFF;
    color: #111621;
    font-weight: 600;
    box-shadow: 0 1px 2px rgba(17, 22, 33, 0.08);
}
window.lindm-dark:not(.lindm-hc) .lindm-seg-btn:checked {
    background-color: #1E2636;
    color: #EDF1F7;
    font-weight: 600;
}

/* Conditional Unsaved-Changes Settings Footer */
.lindm-settings-footer {
    padding: 10px 16px;
    border-top: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-settings-footer {
    background-color: #F4F6F9;
    border-top-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-settings-footer {
    background-color: #141923;
    border-top-color: #202736;
}
.lindm-plain-list {
    background-color: transparent;
}
.lindm-plain-list > row {
    padding: 0;
    border-bottom: 1px solid alpha(currentColor, 0.08);
    background-color: transparent;
}
.lindm-plain-list > row:last-child {
    border-bottom: none;
}

/* About Page Identity & Clickable Link Rows */
.lindm-about-hero {
    padding: 8px 0 16px 0;
}
.lindm-about-title {
    font-weight: 700;
    font-size: 1.32em;
    letter-spacing: -0.02em;
}
.lindm-version-pill {
    border-radius: 999px;
    padding: 3px 10px;
    font-size: 0.82em;
    font-weight: 600;
}
window.lindm-light:not(.lindm-hc) .lindm-version-pill {
    background-color: #E6ECF4;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-version-pill {
    background-color: #181E2A;
    color: #EDF1F7;
}
.lindm-link-row {
    border-radius: 0;
    padding: 11px 14px;
    min-height: 40px;
    border: none;
    background-image: none;
    background-color: transparent;
    transition: background-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-link-row {
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-link-row {
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-link-row:hover {
    background-color: #ECEFF5;
}
window.lindm-dark:not(.lindm-hc) .lindm-link-row:hover {
    background-color: #1A202D;
}
window.lindm-light:not(.lindm-hc) .lindm-link-row:active {
    background-color: #DDE4EE;
}
window.lindm-dark:not(.lindm-hc) .lindm-link-row:active {
    background-color: #242D40;
}
.lindm-link-arrow {
    font-size: 0.92em;
}

/* Segments Drawer & Progress Strip */
.lindm-seg-progress trough,
.lindm-seg-progress progress {
    min-height: 6px;
    margin: 0;
    border-radius: 3px;
}
.lindm-drawer {
    border-top: 1px solid alpha(currentColor, 0.08);
    padding: 12px 18px;
}
window.lindm-light:not(.lindm-hc) .lindm-drawer {
    background-color: #F6F8FB;
    border-top-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-drawer {
    background-color: #141923;
    border-top-color: #202736;
}

/* Contextual Connection Warning & Transient Toast Bars (hidden when idle & healthy) */
.lindm-conn-bar {
    padding: 8px 18px;
    border-bottom: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-conn-bar {
    background-color: #FEF2F2;
    border-bottom-color: #FECACA;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-bar {
    background-color: #1C151A;
    border-bottom-color: #3B232B;
}
.lindm-toast-bar {
    padding: 8px 18px;
    border-top: 1px solid alpha(currentColor, 0.08);
    font-size: 0.86em;
}
window.lindm-light:not(.lindm-hc) .lindm-toast-bar {
    background-color: #F6F8FB;
    border-top-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-toast-bar {
    background-color: #141923;
    border-top-color: #202736;
}
.lindm-speed-badge {
    font-weight: 700;
}
.lindm-status-dot {
    min-width: 7px;
    min-height: 7px;
    border-radius: 999px;
}
.lindm-dot-connecting {
    background-color: #9A4506;
}
window.lindm-dark:not(.lindm-hc) .lindm-dot-connecting {
    background-color: #FBBF24;
}
.lindm-dot-error {
    background-color: #B91C1C;
}
window.lindm-dark:not(.lindm-hc) .lindm-dot-error {
    background-color: #F87171;
}

/* Restrained Unboxed Empty State */
.lindm-empty-box {
    padding: 28px 32px;
}
.lindm-empty-icon {
    opacity: 0.65;
}
.lindm-empty-icon.lindm-empty-icon-error {
    color: #B91C1C;
    opacity: 1.0;
}
window.lindm-dark:not(.lindm-hc) .lindm-empty-icon.lindm-empty-icon-error {
    color: #F87171;
}
.lindm-empty-title {
    font-weight: 700;
    font-size: 1.15em;
    letter-spacing: -0.015em;
}
.lindm-kbd {
    font-family: monospace;
    font-size: 0.82em;
    font-weight: 600;
    padding: 2px 6px;
    border-radius: 4px;
}
window.lindm-light:not(.lindm-hc) .lindm-kbd {
    background-color: #ECEFF5;
    color: #111621;
    border: 1px solid #D5DCE6;
}
window.lindm-dark:not(.lindm-hc) .lindm-kbd {
    background-color: #181E2A;
    color: #EDF1F7;
    border: 1px solid #2A3449;
}
.lindm-empty-action-btn {
    border-radius: 6px;
    padding: 5px 12px;
    min-height: 30px;
    font-weight: 500;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-empty-action-btn {
    background-color: #F0F3F8;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) .lindm-empty-action-btn:hover {
    background-color: #E6ECF4;
}
window.lindm-dark:not(.lindm-hc) .lindm-empty-action-btn {
    background-color: #181E2A;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) .lindm-empty-action-btn:hover {
    background-color: #1E2636;
}

/* Pairing & Update Banners (3px Signal Tangerine Left Rail) */
.lindm-pair-bar,
.lindm-update-bar {
    padding: 8px 18px;
    border-bottom: 1px solid alpha(currentColor, 0.08);
    box-shadow: inset 3px 0 0 #B54D04;
}
window.lindm-light:not(.lindm-hc) .lindm-pair-bar,
window.lindm-light:not(.lindm-hc) .lindm-update-bar {
    background-color: #FDF6EE;
    border-bottom-color: #F2D7BF;
    box-shadow: inset 3px 0 0 #B54D04;
}
window.lindm-dark:not(.lindm-hc) .lindm-pair-bar,
window.lindm-dark:not(.lindm-hc) .lindm-update-bar {
    background-color: #151B26;
    border-bottom-color: #202736;
    box-shadow: inset 3px 0 0 #F1892D;
}
.lindm-pair-code {
    font-family: monospace;
    font-weight: 700;
    font-variant-numeric: tabular-nums;
    letter-spacing: 0.10em;
    background-color: alpha(currentColor, 0.08);
    border-radius: 4px;
    padding: 2px 8px;
    color: #A84704;
}
window.lindm-dark:not(.lindm-hc) .lindm-pair-code {
    background-color: #0C1016;
    color: #F1892D;
}

/* Shared Typography & Dividers */
.lindm-kv-key {
    font-weight: 600;
}
.lindm-mono {
    font-family: monospace;
    font-variant-numeric: tabular-nums;
}
.lindm-prop-title {
    font-weight: 700;
    font-size: 1.10em;
    letter-spacing: -0.01em;
}
.lindm-section-heading {
    font-weight: 600;
    font-size: 0.88em;
    letter-spacing: 0.01em;
    opacity: 0.86;
}

/* Semantic Destructive Buttons (solid for irreversible confirms, subtle for first-step cancel) */
button.destructive-action:not(.flat) {
    border-radius: 6px;
    font-weight: 600;
    padding: 4px 12px;
    min-height: 30px;
    transition: background-color 110ms ease-out, border-color 110ms ease-out;
}
window.lindm-light:not(.lindm-hc) button.destructive-action:not(.flat) {
    background-image: none;
    background-color: #B91C1C;
    color: #FFFFFF;
    border: 1px solid #B91C1C;
}
window.lindm-light:not(.lindm-hc) button.destructive-action:not(.flat):hover {
    background-color: #991B1B;
    border-color: #991B1B;
}
window.lindm-light:not(.lindm-hc) button.destructive-action:not(.flat):active {
    background-color: #7F1D1D;
    border-color: #7F1D1D;
}
window.lindm-dark:not(.lindm-hc) button.destructive-action:not(.flat) {
    background-image: none;
    background-color: #C82333;
    color: #FFFFFF;
    border: 1px solid #C82333;
}
window.lindm-dark:not(.lindm-hc) button.destructive-action:not(.flat):hover {
    background-color: #B21E2D;
    border-color: #B21E2D;
}
window.lindm-dark:not(.lindm-hc) button.destructive-action:not(.flat):active {
    background-color: #991926;
    border-color: #991926;
}
button.destructive-action:not(.flat):disabled {
    opacity: 0.45;
}
button.lindm-danger-subtle {
    border-radius: 6px;
    font-weight: 500;
    padding: 4px 10px;
    min-height: 30px;
    transition: background-color 110ms ease-out, border-color 110ms ease-out, color 110ms ease-out;
}
window.lindm-light:not(.lindm-hc) button.lindm-danger-subtle {
    background-image: none;
    background-color: transparent;
    color: #B91C1C;
    border: 1px solid #E5B8B8;
}
window.lindm-light:not(.lindm-hc) button.lindm-danger-subtle:hover {
    background-color: #FEF2F2;
    border-color: #B91C1C;
}
window.lindm-light:not(.lindm-hc) button.lindm-danger-subtle:active {
    background-color: #FEE2E2;
    border-color: #991B1B;
}
window.lindm-dark:not(.lindm-hc) button.lindm-danger-subtle {
    background-image: none;
    background-color: transparent;
    color: #F87171;
    border: 1px solid #4A252C;
}
window.lindm-dark:not(.lindm-hc) button.lindm-danger-subtle:hover {
    background-color: #26161B;
    border-color: #F87171;
}
window.lindm-dark:not(.lindm-hc) button.lindm-danger-subtle:active {
    background-color: #341A21;
    border-color: #F87171;
}
button.lindm-danger-subtle:disabled {
    opacity: 0.45;
}

/* Download Progress Window Surfaces & Typography */
.lindm-progress-header {
    padding: 8px 18px;
    border-bottom: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-progress-header {
    background-color: #F4F6F9;
    border-bottom-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-header {
    background-color: #0B0E13;
    border-bottom-color: #1C2230;
}
.lindm-progress-title {
    font-weight: 700;
    font-size: 1.10em;
    letter-spacing: -0.015em;
}
.lindm-status-pill {
    border-radius: 999px;
    padding: 2px 9px;
    font-size: 0.78em;
    font-weight: 600;
}
window.lindm-light:not(.lindm-hc) .lindm-pill-downloading {
    background-color: #FDF1E6;
    color: #A84704;
}
window.lindm-dark:not(.lindm-hc) .lindm-pill-downloading {
    background-color: #241B14;
    color: #F1892D;
}
window.lindm-light:not(.lindm-hc) .lindm-pill-neutral {
    background-color: #ECEFF5;
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-pill-neutral {
    background-color: #181E2A;
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-pill-complete {
    background-color: #E8F6EE;
    color: #137538;
}
window.lindm-dark:not(.lindm-hc) .lindm-pill-complete {
    background-color: #13261C;
    color: #4ADE80;
}
window.lindm-light:not(.lindm-hc) .lindm-pill-error {
    background-color: #FCECEC;
    color: #B91C1C;
}
window.lindm-dark:not(.lindm-hc) .lindm-pill-error {
    background-color: #2A171B;
    color: #F87171;
}
.lindm-progress-divider {
    min-height: 1px;
    background-color: alpha(currentColor, 0.12);
}
window.lindm-light:not(.lindm-hc) .lindm-progress-divider {
    background-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-divider {
    background-color: #202736;
}
.lindm-progress-opt-row {
    padding: 5px 0;
}
.lindm-progress-main {
    min-width: 0;
    min-height: 11px;
    margin: 0;
    padding: 0;
}
.lindm-progress-main trough {
    min-width: 0;
    min-height: 11px;
    margin: 0;
    padding: 0;
    border-radius: 6px;
    background-color: alpha(currentColor, 0.14);
    border: none;
}
window.lindm-light:not(.lindm-hc) .lindm-progress-main trough {
    background-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-main trough {
    background-color: #222938;
}
.lindm-progress-main progress {
    min-width: 0;
    min-height: 11px;
    margin: 0;
    padding: 0;
    border-radius: 6px;
    background-color: currentColor;
    border: none;
    transition: background-color 140ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-progress-main progress {
    background-color: #B54D04;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-main progress {
    background-color: #F1892D;
}
window.lindm-light:not(.lindm-hc) .lindm-progress-main.lindm-inline-paused progress {
    background-color: #5A677A;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-main.lindm-inline-paused progress {
    background-color: #909EB2;
}
window.lindm-light:not(.lindm-hc) .lindm-progress-main.lindm-inline-complete progress {
    background-color: #137538;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-main.lindm-inline-complete progress {
    background-color: #4ADE80;
}
.lindm-metric-primary {
    font-size: 0.98em;
    font-weight: 600;
}
.lindm-metric-pct {
    font-size: 0.98em;
    font-weight: 700;
}
.lindm-metric-label {
    font-size: 0.78em;
}
.lindm-metric-value {
    font-size: 0.92em;
    font-weight: 600;
}
.lindm-adaptive-notice {
    border-radius: 6px;
    padding: 6px 10px;
    font-size: 0.84em;
}
window.lindm-light:not(.lindm-hc) .lindm-adaptive-notice {
    background-color: #FDF6EE;
    border: 1px solid #E8C49B;
    color: #9A4506;
}
window.lindm-dark:not(.lindm-hc) .lindm-adaptive-notice {
    background-color: #211B14;
    border: 1px solid #593E1F;
    color: #FBBF24;
}
.lindm-conn-table {
    border-top: 1px solid alpha(currentColor, 0.10);
}
window.lindm-light:not(.lindm-hc) .lindm-conn-table {
    border-top-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-table {
    border-top-color: #202736;
}
.lindm-conn-header {
    padding: 6px 8px;
    font-size: 0.78em;
    font-weight: 600;
    border-bottom: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-conn-header {
    background-color: #F4F6F9;
    color: #4E5B6E;
    border-bottom-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-header {
    background-color: #0B0E13;
    color: #9CA8BC;
    border-bottom-color: #1C2230;
}
.lindm-conn-row {
    padding: 6px 8px;
    border-bottom: 1px solid alpha(currentColor, 0.05);
}
window.lindm-light:not(.lindm-hc) .lindm-conn-row {
    border-bottom-color: #E8EDF4;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-row {
    border-bottom-color: #1B2230;
}
.lindm-conn-progress {
    min-width: 0;
    min-height: 6px;
}
.lindm-conn-progress trough {
    min-width: 0;
    min-height: 6px;
    border-radius: 3px;
}
.lindm-conn-progress progress {
    min-width: 0;
    min-height: 6px;
    border-radius: 3px;
}
window.lindm-light:not(.lindm-hc) .lindm-conn-progress trough {
    background-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-progress trough {
    background-color: #222938;
}
window.lindm-light:not(.lindm-hc) .lindm-conn-progress progress {
    background-color: #2563EB;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-progress progress {
    background-color: #60A5FA;
}
window.lindm-light:not(.lindm-hc) .lindm-conn-progress.lindm-conn-done progress {
    background-color: #137538;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-progress.lindm-conn-done progress {
    background-color: #4ADE80;
}
.lindm-progress-footer {
    padding: 10px 18px;
    border-top: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-progress-footer {
    background-color: #F4F6F9;
    border-top-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-footer {
    background-color: #0B0E13;
    border-top-color: #1C2230;
}

/* Confirmation Dialog Callout & Consequence Notice */
.lindm-dialog-callout {
    border-radius: 8px;
    padding: 10px 12px;
}
window.lindm-light:not(.lindm-hc) .lindm-dialog-callout {
    background-color: #F6F8FB;
    border: 1px solid #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-dialog-callout {
    background-color: #141923;
    border: 1px solid #202736;
}
.lindm-dialog-notice {
    border-radius: 7px;
    padding: 9px 12px;
    font-size: 0.88em;
}
window.lindm-light:not(.lindm-hc) .lindm-dialog-notice {
    background-color: #F6F8FB;
    border: 1px solid #E2E7EF;
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-dialog-notice {
    background-color: #141923;
    border: 1px solid #202736;
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-dialog-notice.lindm-dialog-notice-danger {
    background-color: #FEF2F2;
    border-color: #FECACA;
    color: #B91C1C;
}
window.lindm-dark:not(.lindm-hc) .lindm-dialog-notice.lindm-dialog-notice-danger {
    background-color: #1F1519;
    border-color: #4A252C;
    color: #F87171;
}
.lindm-radio-row {
    padding: 8px 12px;
    min-height: 36px;
}

/* Reduced Motion Override (synced with gtk-enable-animations=false) */
window.lindm-reduced-motion * {
    transition: none;
}
"#;

pub fn app_css() -> &'static str {
    COMPACT_CSS
}

fn is_high_contrast_active() -> bool {
    if let Ok(env_theme) = std::env::var("GTK_THEME") {
        let lower = env_theme.to_ascii_lowercase();
        if lower.contains("highcontrast") || lower.ends_with(":hc") || lower.contains(":hc-") {
            return true;
        }
    }
    let Some(settings) = gtk4::Settings::default() else {
        return false;
    };
    if let Some(name) = settings.gtk_theme_name() {
        let lower = name.as_str().to_ascii_lowercase();
        if lower.contains("highcontrast") || lower.ends_with(":hc") || lower.contains(":hc-") {
            return true;
        }
    }
    if settings.find_property("gtk-interface-contrast").is_some() {
        let current = settings.property_value("gtk-interface-contrast");
        if let Some((_, val)) = glib::EnumValue::from_value(&current) {
            if matches!(val.nick(), "more" | "high") {
                return true;
            }
        }
    }
    false
}

thread_local! {
    static ACTIVE_UI_THEME: Cell<Option<UiTheme>> = const { Cell::new(None) };
}

fn explicit_gtk_dark_preference(settings: &gtk4::Settings) -> Option<bool> {
    if settings
        .find_property("gtk-interface-color-scheme")
        .is_some()
    {
        let current = settings.property_value("gtk-interface-color-scheme");
        if let Some((_, val)) = glib::EnumValue::from_value(&current) {
            match val.nick() {
                "dark" => return Some(true),
                "light" => return Some(false),
                _ => {}
            }
        }
    }
    if settings.is_gtk_application_prefer_dark_theme() {
        return Some(true);
    }
    let theme_name = std::env::var("GTK_THEME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| settings.gtk_theme_name().map(|s| s.to_string()));
    if let Some(name) = theme_name {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(":dark") || lower.ends_with("-dark") {
            return Some(true);
        }
        if lower.ends_with(":light") || lower.ends_with("-light") {
            return Some(false);
        }
    }
    None
}

fn resolve_dark_mode(widget: &gtk4::Widget) -> bool {
    match ACTIVE_UI_THEME.with(|c| c.get()) {
        Some(UiTheme::Dark) => return true,
        Some(UiTheme::Light) => return false,
        Some(UiTheme::System) | None => {}
    }
    if let Some(settings) = gtk4::Settings::default() {
        if let Some(explicit) = explicit_gtk_dark_preference(&settings) {
            return explicit;
        }
    }
    // Never sample our own .lindm-dark/.lindm-light text color when resolving System mode.
    if widget.has_css_class("lindm-dark") || widget.has_css_class("lindm-light") {
        return false;
    }
    let fg = widget.color();
    (0.2126 * fg.red() + 0.7152 * fg.green() + 0.0722 * fg.blue()) > 0.5
}

fn sync_theme_classes_from_widget(widget: &gtk4::Widget) {
    let is_hc = is_high_contrast_active();
    let is_dark = resolve_dark_mode(widget);
    let reduced_motion = !animations_enabled();

    let set_cls = |cls: &str, active: bool| {
        if active {
            if !widget.has_css_class(cls) {
                widget.add_css_class(cls);
            }
        } else if widget.has_css_class(cls) {
            widget.remove_css_class(cls);
        }
    };
    set_cls("lindm-hc", is_hc);
    set_cls("lindm-dark", is_dark);
    set_cls("lindm-light", !is_dark);
    set_cls("lindm-reduced-motion", reduced_motion);
}

fn sync_all_toplevel_theme_classes() {
    for widget in Window::list_toplevels() {
        sync_theme_classes_from_widget(&widget);
    }
}

pub(crate) fn attach_dark_class_sync(widget: &impl IsA<gtk4::Widget>) {
    let w: &gtk4::Widget = widget.upcast_ref();
    sync_theme_classes_from_widget(w);
    w.connect_realize(sync_theme_classes_from_widget);
    if let Some(settings) = gtk4::Settings::default() {
        let schedule_sync = |weak: glib::WeakRef<gtk4::Widget>| {
            if let Some(widget) = weak.upgrade() {
                sync_theme_classes_from_widget(&widget);
                let idle_w = widget.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(widget) = idle_w.upgrade() {
                        sync_theme_classes_from_widget(&widget);
                    }
                });
            }
        };
        let mut handler_ids = Vec::with_capacity(4);
        let w_dark = w.downgrade();
        handler_ids.push(
            settings.connect_gtk_application_prefer_dark_theme_notify(move |_| {
                schedule_sync(w_dark.clone());
            }),
        );
        let w_theme = w.downgrade();
        handler_ids.push(settings.connect_gtk_theme_name_notify(move |_| {
            schedule_sync(w_theme.clone());
        }));
        if settings
            .find_property("gtk-interface-color-scheme")
            .is_some()
        {
            let w_scheme = w.downgrade();
            handler_ids.push(settings.connect_notify_local(
                Some("gtk-interface-color-scheme"),
                move |_, _| {
                    schedule_sync(w_scheme.clone());
                },
            ));
        }
        if settings.find_property("gtk-interface-contrast").is_some() {
            let w_contrast = w.downgrade();
            handler_ids.push(settings.connect_notify_local(
                Some("gtk-interface-contrast"),
                move |_, _| {
                    schedule_sync(w_contrast.clone());
                },
            ));
        }
        let w_anim = w.downgrade();
        handler_ids.push(settings.connect_gtk_enable_animations_notify(move |_| {
            schedule_sync(w_anim.clone());
        }));
        let ids = RefCell::new(Some((settings, handler_ids)));
        w.connect_destroy(move |_| {
            if let Some((s, ids)) = ids.borrow_mut().take() {
                for id in ids {
                    s.disconnect(id);
                }
            }
        });
    }
}

fn gtk_theme_exists(name: &str) -> bool {
    if name.eq_ignore_ascii_case("Adwaita") {
        return true;
    }
    let mut dirs = vec![
        PathBuf::from("/usr/share/themes"),
        PathBuf::from("/usr/local/share/themes"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        let home = PathBuf::from(home);
        dirs.push(home.join(".themes"));
        dirs.push(home.join(".local/share/themes"));
    }
    dirs.into_iter()
        .any(|root| root.join(name).join("gtk-4.0").is_dir())
}

fn resolve_light_theme_fallback(theme_name: &str) -> Option<String> {
    let base = theme_name
        .strip_suffix("-dark")
        .or_else(|| theme_name.strip_suffix("-Dark"))
        .or_else(|| theme_name.strip_suffix("-DARK"))?;
    for candidate in [
        base.to_string(),
        format!("{base}-Light"),
        format!("{base}-light"),
    ] {
        if !candidate.is_empty() && gtk_theme_exists(&candidate) {
            return Some(candidate);
        }
    }
    Some("Adwaita".to_string())
}

fn apply_gtk_color_scheme_property(settings: &gtk4::Settings, theme: UiTheme) -> bool {
    let Some(pspec) = settings.find_property("gtk-interface-color-scheme") else {
        return false;
    };
    let Some(enum_class) = glib::EnumClass::with_type(pspec.value_type()) else {
        return false;
    };
    match theme {
        UiTheme::Light => {
            if let Some(val) = enum_class.value_by_nick("light") {
                settings.set_property_from_value(
                    "gtk-interface-color-scheme",
                    &val.to_value(&enum_class),
                );
                return true;
            }
        }
        UiTheme::Dark => {
            if let Some(val) = enum_class.value_by_nick("dark") {
                settings.set_property_from_value(
                    "gtk-interface-color-scheme",
                    &val.to_value(&enum_class),
                );
                return true;
            }
        }
        UiTheme::System => {
            settings.reset_property("gtk-interface-color-scheme");
            return true;
        }
    }
    false
}

pub fn is_gtk_dark_requested(settings: &gtk4::Settings) -> bool {
    if settings
        .find_property("gtk-interface-color-scheme")
        .is_some()
    {
        let current = settings.property_value("gtk-interface-color-scheme");
        if let Some((_, val)) = glib::EnumValue::from_value(&current) {
            match val.nick() {
                "dark" => return true,
                "light" => return false,
                _ => {}
            }
        }
    }
    settings.is_gtk_application_prefer_dark_theme()
}

pub fn apply_gtk_theme(theme: UiTheme) {
    ACTIVE_UI_THEME.with(|c| c.set(Some(theme)));
    if let Some(settings) = gtk4::Settings::default() {
        let used_color_scheme = apply_gtk_color_scheme_property(&settings, theme);
        let preserve_hc = is_high_contrast_active();
        match theme {
            UiTheme::Light => {
                if !used_color_scheme {
                    settings.set_gtk_application_prefer_dark_theme(false);
                }
                if !preserve_hc {
                    if let Some(current) = settings.gtk_theme_name() {
                        if let Some(fallback) = resolve_light_theme_fallback(current.as_str()) {
                            settings.set_gtk_theme_name(Some(&fallback));
                        }
                    }
                }
            }
            UiTheme::Dark => {
                if !preserve_hc {
                    settings.reset_property("gtk-theme-name");
                }
                if !used_color_scheme {
                    settings.set_gtk_application_prefer_dark_theme(true);
                }
            }
            UiTheme::System => {
                if !preserve_hc {
                    settings.reset_property("gtk-theme-name");
                }
                if !used_color_scheme {
                    settings.reset_property("gtk-application-prefer-dark-theme");
                }
            }
        }
    }
    sync_all_toplevel_theme_classes();
}

pub fn configure_app_icon() {
    Window::set_default_icon_name(APP_ICON_NAME);
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let theme = gtk4::IconTheme::for_display(&display);
    if !theme.has_icon(APP_ICON_NAME) {
        if let Some(icon_dir) = dev_icon_search_path() {
            theme.add_search_path(&icon_dir);
        }
    }
}

fn dev_icon_search_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    let manifest_icons = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/icons");
    candidates.push(manifest_icons);
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("packaging/icons"));
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(5) {
            candidates.push(ancestor.join("packaging/icons"));
        }
    }
    candidates.into_iter().find(|dir| {
        dir.join("hicolor/48x48/apps/lindm.png").is_file()
            || dir.join("hicolor/scalable/apps/lindm.svg").is_file()
    })
}

pub fn run_ui(endpoint: DaemonEndpoint, non_unique: bool) -> anyhow::Result<i32> {
    run_ui_with_options(endpoint, non_unique, false)
}

pub fn run_ui_with_options(
    endpoint: DaemonEndpoint,
    non_unique: bool,
    start_minimized: bool,
) -> anyhow::Result<i32> {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?,
    );

    glib::set_prgname(Some(APP_ID));
    let flags = if non_unique {
        ApplicationFlags::NON_UNIQUE
    } else {
        ApplicationFlags::FLAGS_NONE
    };
    let app = Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();

    let state_slot: Rc<RefCell<Option<Rc<UiController>>>> = Rc::new(RefCell::new(None));
    let state_activate = state_slot.clone();
    let rt_activate = rt.clone();

    app.connect_activate(move |gtk_app| {
        if let Some(existing) = state_activate.borrow().as_ref() {
            bring_window_to_front(&existing.window);
            if let Some(modal) = existing.active_modal_window() {
                bring_window_to_front(&modal);
            }
            return;
        }

        install_css();
        configure_app_icon();
        apply_gtk_theme(load_ui_theme(&endpoint.config_dir));
        let controller = UiController::new(gtk_app, endpoint.clone(), rt_activate.clone());
        controller.start_backend();
        if !start_minimized {
            controller.window.present();
        }
        *state_activate.borrow_mut() = Some(controller);
    });

    let exit_code = app.run_with_args::<&str>(&[]);
    Ok(exit_code.into())
}

fn install_css() {
    let provider = CssProvider::new();
    provider.load_from_data(COMPACT_CSS);
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FooterConnection {
    Connecting,
    Ready,
    Disconnected,
}

#[derive(Clone)]
struct BoundTransferRow {
    row_id: Rc<RefCell<String>>,
    file_icon: Image,
    filename_label: Label,
    size_label: Label,
    progress_bar: ProgressBar,
    meta_label: Label,
    metric_label: Label,
    primary_action_btn: Button,
}

impl BoundTransferRow {
    fn apply_view(&self, view: &DownloadView) {
        let icon_name = icon_name_for_filename(&view.item.filename);
        if self.file_icon.icon_name().as_deref() != Some(icon_name) {
            self.file_icon.set_icon_name(Some(icon_name));
        }
        if self.filename_label.text().as_str() != view.item.filename {
            self.filename_label.set_text(&view.item.filename);
        }
        let dest = view.item.dest_path.to_string_lossy();
        if self.filename_label.tooltip_text().as_deref() != Some(dest.as_ref()) {
            self.filename_label.set_tooltip_text(Some(dest.as_ref()));
        }
        self.apply_progress_view(view);
        self.apply_primary_action(view);
    }

    fn apply_progress_view(&self, view: &DownloadView) {
        let size_text = format_row_size_slot(view);
        if self.size_label.text().as_str() != size_text {
            self.size_label.set_text(&size_text);
        }

        let (metric_text, metric_active) = format_row_primary_metric(view);
        if self.metric_label.text().as_str() != metric_text {
            self.metric_label.set_text(&metric_text);
        }
        if metric_active {
            if !self.metric_label.has_css_class("lindm-status-downloading") {
                self.metric_label.add_css_class("lindm-status-downloading");
            }
            self.metric_label.remove_css_class("dim-label");
        } else {
            self.metric_label
                .remove_css_class("lindm-status-downloading");
            if !self.metric_label.has_css_class("dim-label") {
                self.metric_label.add_css_class("dim-label");
            }
        }

        if let Some(frac) = view.inline_progress_fraction() {
            let is_paused = view.item.status == PersistedStatus::Paused;
            if is_paused {
                if !self.progress_bar.has_css_class("lindm-inline-paused") {
                    self.progress_bar.add_css_class("lindm-inline-paused");
                }
            } else if self.progress_bar.has_css_class("lindm-inline-paused") {
                self.progress_bar.remove_css_class("lindm-inline-paused");
            }
            self.progress_bar.set_fraction(frac);
            if !self.progress_bar.is_visible() {
                self.progress_bar.set_visible(true);
            }
        } else {
            reset_status_bar_widget(&self.progress_bar);
        }

        let (meta_text, meta_cls) = format_row_metadata(view);
        if self.meta_label.text().as_str() != meta_text {
            self.meta_label.set_text(&meta_text);
        }
        for cls in [
            "lindm-status-complete",
            "lindm-status-downloading",
            "lindm-status-warning",
            "lindm-status-error",
            "dim-label",
        ] {
            if cls == meta_cls {
                if !self.meta_label.has_css_class(cls) {
                    self.meta_label.add_css_class(cls);
                }
            } else if self.meta_label.has_css_class(cls) {
                self.meta_label.remove_css_class(cls);
            }
        }
        let error_tip = (view.item.status == PersistedStatus::Failed)
            .then_some(view.item.last_error.as_deref())
            .flatten();
        if self.meta_label.tooltip_text().as_deref() != error_tip {
            self.meta_label.set_tooltip_text(error_tip);
        }
    }

    fn apply_primary_action(&self, view: &DownloadView) {
        match view.item.status {
            PersistedStatus::Downloading | PersistedStatus::Queued => {
                self.primary_action_btn
                    .set_icon_name("media-playback-pause-symbolic");
                self.primary_action_btn.set_tooltip_text(Some("Pause"));
                self.primary_action_btn
                    .update_property(&[gtk4::accessible::Property::Label("Pause")]);
                self.primary_action_btn.set_visible(true);
                self.primary_action_btn.set_sensitive(true);
            }
            PersistedStatus::Paused | PersistedStatus::Failed => {
                self.primary_action_btn
                    .set_icon_name("media-playback-start-symbolic");
                self.primary_action_btn.set_tooltip_text(Some("Resume"));
                self.primary_action_btn
                    .update_property(&[gtk4::accessible::Property::Label("Resume")]);
                self.primary_action_btn.set_visible(true);
                self.primary_action_btn.set_sensitive(true);
            }
            PersistedStatus::Completed => {
                self.primary_action_btn
                    .set_icon_name("folder-open-symbolic");
                self.primary_action_btn
                    .set_tooltip_text(Some("Open Folder"));
                self.primary_action_btn
                    .update_property(&[gtk4::accessible::Property::Label("Open Folder")]);
                self.primary_action_btn.set_visible(true);
                self.primary_action_btn
                    .set_sensitive(!view.item.file_missing);
            }
        }
    }
}

fn format_short_date(unix_secs: i64) -> String {
    let full = format_last_try(unix_secs);
    // format_last_try produces "Mon DD HH:MM:SS"; keep concise "Mon DD" for clean row scanability.
    let mut parts = full.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(mon), Some(day)) => format!("{mon} {day}"),
        _ => String::new(),
    }
}

fn extract_url_host(raw_url: &str) -> Option<&str> {
    let rest = raw_url
        .split_once("://")
        .map_or(raw_url, |(_, after)| after);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if host_port.starts_with('[') {
        host_port
            .split_once(']')
            .map(|(h, _)| h.trim_start_matches('['))
            .unwrap_or(host_port)
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    let trimmed = host.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn format_row_size_slot(view: &DownloadView) -> String {
    match view.item.status {
        PersistedStatus::Completed => format_table_size(view),
        _ => match view.item.total_bytes {
            Some(total) if total > 0 => format!(
                "{} / {}",
                format_bytes(view.item.downloaded_bytes),
                format_bytes(total)
            ),
            _ if view.item.downloaded_bytes > 0 => format_bytes(view.item.downloaded_bytes),
            _ => format_table_size(view),
        },
    }
}

fn format_row_primary_metric(view: &DownloadView) -> (String, bool) {
    if view.verifying {
        return ("Verifying".to_string(), false);
    }
    if view.item.status == PersistedStatus::Downloading {
        let speed = format_bandwidth(view);
        let eta = format_remaining_time(view);
        return match (speed.is_empty(), eta.is_empty()) {
            (false, false) => (format!("{speed} · {eta} left"), true),
            (false, true) => (speed, true),
            (true, _) => ("Starting".to_string(), false),
        };
    }
    let date = format_short_date(last_try_timestamp(&view.item));
    if date.is_empty() {
        ("-".to_string(), false)
    } else {
        (date, false)
    }
}

fn format_row_metadata(view: &DownloadView) -> (String, &'static str) {
    let host_suffix = extract_url_host(&view.item.url)
        .map(|h| format!(" · {h}"))
        .unwrap_or_default();
    if view.verifying {
        return (format!("Verifying...{host_suffix}"), "dim-label");
    }
    match view.item.status {
        PersistedStatus::Downloading => match (view.item.total_bytes, view.progress_fraction()) {
            (Some(total), Some(frac)) if total > 0 => (
                format!(
                    "Downloading · {:.1}%{host_suffix}",
                    (frac * 100.0).clamp(0.0, 100.0)
                ),
                "dim-label",
            ),
            _ => (format!("Downloading{host_suffix}"), "dim-label"),
        },
        PersistedStatus::Paused => match (view.item.total_bytes, view.progress_fraction()) {
            (Some(total), Some(frac)) if total > 0 => (
                format!(
                    "Paused · {:.0}%{host_suffix}",
                    (frac * 100.0).clamp(0.0, 100.0)
                ),
                "dim-label",
            ),
            _ => (format!("Paused{host_suffix}"), "dim-label"),
        },
        PersistedStatus::Queued => (format!("Queued{host_suffix}"), "dim-label"),
        PersistedStatus::Completed if view.item.file_missing => {
            (format!("File missing{host_suffix}"), "lindm-status-warning")
        }
        PersistedStatus::Completed => (format!("Complete{host_suffix}"), "lindm-status-complete"),
        PersistedStatus::Failed => {
            if let Some(err) = view
                .item
                .last_error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                (format!("Failed · {err}"), "lindm-status-error")
            } else {
                (format!("Failed{host_suffix}"), "lindm-status-error")
            }
        }
    }
}

type ContextMenuCallback = Rc<RefCell<Option<Rc<dyn Fn(u32, i32, i32)>>>>;
type RowQuickActionCallback = Rc<RefCell<Option<Rc<dyn Fn(String)>>>>;

struct SegmentRowWidgets {
    container: GtkBox,
    id_label: Label,
    range_label: Label,
    progress_bar: ProgressBar,
    detail_label: Label,
}

struct ProgressConnRow {
    container: GtkBox,
    id_label: Label,
    range_label: Label,
    progress_bar: ProgressBar,
    downloaded_label: Label,
    speed_label: Label,
    status_label: Label,
}

#[derive(Clone)]
struct ProgressSegmentsRenderData {
    segments: Vec<SegmentSnapshot>,
    total_bytes: Option<u64>,
    status: PersistedStatus,
    verifying: bool,
}

#[derive(Clone)]
struct ProgressWindowState {
    window: Window,
    _window_group: WindowGroup,
    tab_stack: Stack,
    #[cfg(test)]
    tab_buttons: [ToggleButton; 3],
    filename_label: Label,
    status_badge: Label,
    error_detail_label: Label,
    url_label: Label,
    downloaded_label: Label,
    percent_label: Label,
    speed_label: Label,
    eta_label: Label,
    resumable_label: Label,
    connections_label: Label,
    progress_bar: ProgressBar,
    segments_title_label: Label,
    segments_summary_label: Label,
    segment_strip: DrawingArea,
    segments_data: Rc<RefCell<ProgressSegmentsRenderData>>,
    opt_speed_enable: Switch,
    opt_speed_spin: SpinButton,
    opt_speed_hint: Label,
    opt_proxy_dropdown: DropDown,
    opt_proxy_host: Entry,
    opt_proxy_port: SpinButton,
    opt_proxy_note: Label,
    opt_dest_label: Label,
    opt_open_folder_check: CheckButton,
    opt_apply_btn: Button,
    opt_feedback_label: Label,
    options_dirty: Rc<Cell<bool>>,
    options_syncing: Rc<Cell<bool>>,
    conn_use_global_check: CheckButton,
    conn_max_spin: SpinButton,
    conn_apply_btn: Button,
    conn_feedback_label: Label,
    conn_dirty: Rc<Cell<bool>>,
    conn_syncing: Rc<Cell<bool>>,
    adaptive_notice_box: GtkBox,
    adaptive_notice_label: Label,
    conn_list_box: GtkBox,
    conn_empty_label: Label,
    conn_rows: Rc<RefCell<Vec<ProgressConnRow>>>,
    pause_resume_btn: Button,
    action_error_label: Label,
    rpc_in_flight: Rc<Cell<bool>>,
    options_in_flight: Rc<Cell<bool>>,
    current_status: Rc<Cell<PersistedStatus>>,
    current_dest_path: Rc<RefCell<PathBuf>>,
    current_options: Rc<RefCell<DownloadOptions>>,
}

struct NavButtonWidgets {
    button: ToggleButton,
    inner_row: GtkBox,
    label: Label,
    count_label: Label,
}

fn wrap_nav_button_with_pill(inner_row: &GtkBox) -> Overlay {
    let overlay = Overlay::new();
    overlay.set_child(Some(inner_row));
    let indicator = GtkBox::new(Orientation::Vertical, 0);
    indicator.set_size_request(3, 16);
    indicator.set_halign(Align::Start);
    indicator.set_valign(Align::Center);
    indicator.set_can_target(false);
    indicator.add_css_class("lindm-nav-indicator");
    indicator.set_accessible_role(gtk4::AccessibleRole::Presentation);
    overlay.add_overlay(&indicator);
    overlay
}

struct UiController {
    app: Application,
    hold_guard: RefCell<Option<ApplicationHoldGuard>>,
    window: ApplicationWindow,
    endpoint: DaemonEndpoint,
    rt: Arc<tokio::runtime::Runtime>,
    client: RefCell<Option<DaemonClient>>,
    tray_handle: RefCell<Option<ksni::Handle<LindmTray>>>,
    tray_online: Arc<AtomicBool>,
    tray_active_tx: RefCell<Option<watch::Sender<usize>>>,
    refresh_in_flight: Cell<bool>,
    refresh_pending: Cell<bool>,
    model: Rc<RefCell<DownloadTableModel>>,
    settings: RefCell<Settings>,
    selected_ids: RefCell<Vec<String>>,

    // Split shell & left rail
    rail_top: GtkBox,
    rail_box: GtkBox,
    brand_icon: Image,
    brand_wordmark: Label,
    rail_toggle_btn: Button,
    add_btn: Button,
    add_btn_label: Label,
    nav_buttons: [NavButtonWidgets; 5],
    settings_nav_btn: ToggleButton,
    settings_nav_inner: GtkBox,
    settings_nav_label: Label,
    rail_manual_compact: Cell<Option<bool>>,
    rail_is_compact: Cell<bool>,
    active_filter: Rc<Cell<QueueFilter>>,

    // Workspace header & views
    workspace_stack: Stack,
    settings_slot: GtkBox,
    inline_settings: RefCell<Option<InlineSettingsView>>,
    view_title_label: Label,
    view_count_pill: Label,
    header_connecting_box: GtkBox,
    header_throughput_box: GtkBox,
    header_speed_label: Label,
    header_active_label: Label,
    downloads_header_controls: GtkBox,
    selection_actions_box: GtkBox,
    pause_btn: Button,
    pause_btn_label: Label,
    resume_btn: Button,
    resume_btn_label: Label,
    delete_btn: Button,
    delete_btn_label: Label,
    search_btn: ToggleButton,
    sort_dropdown: DropDown,
    sort_dir_btn: Button,
    details_btn: ToggleButton,

    // Search
    search_revealer: Revealer,
    search_entry: SearchEntry,
    search_count_label: Label,
    search_query: Rc<RefCell<String>>,

    // Transfer list (GtkListView + SignalListItemFactory)
    list_store: gio::ListStore,
    custom_filter: CustomFilter,
    filter_model: FilterListModel,
    custom_sorter: CustomSorter,
    selection_model: MultiSelection,
    list_view: ListView,
    table_stack: Stack,
    empty_icon: Image,
    empty_label: Label,
    empty_subtitle_label: Label,
    empty_hints_box: GtkBox,
    empty_action_btn: Button,
    empty_clear_btn: Button,
    bound_rows: Rc<RefCell<HashMap<String, BoundTransferRow>>>,
    context_menu_cb: ContextMenuCallback,
    row_quick_action_cb: RowQuickActionCallback,
    layout_prefs: Rc<RefCell<UiLayoutPrefs>>,
    layout_save_source: Rc<RefCell<Option<glib::SourceId>>>,
    suppress_sort_save: Rc<Cell<bool>>,

    // Segments drawer
    drawer_revealer: Revealer,
    drawer_title: Label,
    drawer_subtitle: Label,
    segment_box: GtkBox,
    segment_rows: RefCell<Vec<SegmentRowWidgets>>,

    // Contextual connection & pairing & update banners
    conn_revealer: Revealer,
    conn_error_label: Label,
    conn_retry_btn: Button,
    pair_revealer: Revealer,
    pair_label: Label,
    pair_code_label: Label,
    pair_approve_btn: Button,
    pair_deny_btn: Button,
    pairing_queue: RefCell<PairingQueue>,
    pairing_in_flight: Cell<bool>,
    pairing_delay_source: RefCell<Option<glib::SourceId>>,
    pairing_expiry_source: RefCell<Option<glib::SourceId>>,

    update_revealer: Revealer,
    update_label: Label,
    update_copy_btn: Button,
    update_release_btn: Button,
    update_dismiss_btn: Button,
    pending_update: RefCell<Option<(String, String)>>,
    startup_update_checked: Cell<bool>,

    // Contextual transient status toast (silent when idle & healthy)
    toast_revealer: Revealer,
    toast_label: Label,
    status_generation: Rc<Cell<u64>>,
    footer_conn: Rc<Cell<FooterConnection>>,
    disconnected_reason: Rc<RefCell<Option<String>>>,

    // Secondary windows & modals
    progress_windows: RefCell<HashMap<String, ProgressWindowState>>,
    add_url_dialog: RefCell<Option<Window>>,
    delete_dialog: RefCell<Option<Window>>,
    properties_dialog: RefCell<Option<Window>>,
}

impl UiController {
    fn new(
        app: &Application,
        endpoint: DaemonEndpoint,
        rt: Arc<tokio::runtime::Runtime>,
    ) -> Rc<Self> {
        let window = ApplicationWindow::builder()
            .application(app)
            .title("LinDM")
            .default_width(MAIN_WINDOW_DEFAULT_WIDTH)
            .default_height(580)
            .width_request(NARROW_RAIL_BREAKPOINT)
            .build();
        attach_dark_class_sync(&window);

        // Split Titlebar: Left Rail Brand Top + Right Workspace Header (WindowHandle + native WindowControls)
        let title_handle = WindowHandle::new();
        title_handle.add_css_class("lindm-titlebar");
        let title_split = GtkBox::new(Orientation::Horizontal, 0);

        let rail_top = GtkBox::new(Orientation::Horizontal, 8);
        rail_top.set_width_request(RAIL_EXPANDED_WIDTH);
        rail_top.set_hexpand(false);
        rail_top.add_css_class("lindm-rail-top");

        let brand_icon = Image::from_icon_name(APP_ICON_NAME);
        brand_icon.set_pixel_size(22);
        brand_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);

        let brand_wordmark = Label::new(Some("LinDM"));
        brand_wordmark.set_halign(Align::Start);
        brand_wordmark.set_hexpand(true);
        brand_wordmark.add_css_class("lindm-brand-wordmark");

        let rail_toggle_btn = Button::from_icon_name("sidebar-show-symbolic");
        rail_toggle_btn.add_css_class("flat");
        rail_toggle_btn.add_css_class("lindm-header-flat-btn");
        rail_toggle_btn.add_css_class("lindm-rail-toggle-btn");
        rail_toggle_btn.set_tooltip_text(Some("Collapse sidebar"));
        rail_toggle_btn.update_property(&[gtk4::accessible::Property::Label("Collapse sidebar")]);

        rail_top.append(&brand_icon);
        rail_top.append(&brand_wordmark);
        rail_top.append(&rail_toggle_btn);
        title_split.append(&rail_top);

        let workspace_header = GtkBox::new(Orientation::Horizontal, 8);
        workspace_header.set_hexpand(true);
        workspace_header.add_css_class("lindm-workspace-header");

        let anim = animations_enabled();
        let rev_dur = if anim { REVEALER_TRANSITION_MS } else { 0 };

        let view_title_label = Label::new(Some("All Downloads"));
        view_title_label.set_halign(Align::Start);
        view_title_label.add_css_class("lindm-view-title");

        let view_count_pill = Label::new(None);
        view_count_pill.set_valign(Align::Center);
        view_count_pill.add_css_class("lindm-count-pill");
        view_count_pill.add_css_class("lindm-numeric");
        view_count_pill.set_visible(false);

        // Contextual connecting indicator (vanishes once connected)
        let header_connecting_box = GtkBox::new(Orientation::Horizontal, 6);
        header_connecting_box.set_valign(Align::Center);
        header_connecting_box.add_css_class("lindm-header-throughput");
        let conn_dot = GtkBox::new(Orientation::Horizontal, 0);
        conn_dot.set_valign(Align::Center);
        conn_dot.add_css_class("lindm-status-dot");
        conn_dot.add_css_class("lindm-dot-connecting");
        conn_dot.set_accessible_role(gtk4::AccessibleRole::Presentation);
        let conn_lbl = Label::new(Some("Connecting..."));
        conn_lbl.add_css_class("dim-label");
        header_connecting_box.append(&conn_dot);
        header_connecting_box.append(&conn_lbl);

        // Contextual active transfer throughput pill (visible ONLY during active transfers)
        let header_throughput_box = GtkBox::new(Orientation::Horizontal, 6);
        header_throughput_box.set_valign(Align::Center);
        header_throughput_box.add_css_class("lindm-header-throughput");
        header_throughput_box.set_visible(false);
        let header_speed_label = Label::new(None);
        header_speed_label.add_css_class("lindm-numeric");
        header_speed_label.add_css_class("lindm-status-downloading");
        header_speed_label.add_css_class("lindm-speed-badge");
        let header_active_label = Label::new(None);
        header_active_label.add_css_class("dim-label");
        header_active_label.add_css_class("lindm-numeric");
        header_throughput_box.append(&header_speed_label);
        header_throughput_box.append(&header_active_label);

        let header_spacer = GtkBox::new(Orientation::Horizontal, 0);
        header_spacer.set_hexpand(true);

        // Contextual selection controls (appear cleanly when 1+ rows are selected)
        let selection_actions_box = GtkBox::new(Orientation::Horizontal, 2);
        selection_actions_box.set_valign(Align::Center);
        selection_actions_box.set_visible(false);

        let (pause_btn, pause_btn_label) =
            make_icon_text_button("media-playback-pause-symbolic", "Pause");
        pause_btn.add_css_class("flat");
        pause_btn.add_css_class("lindm-header-flat-btn");
        pause_btn.set_tooltip_text(Some("Pause selected downloads (Space)"));

        let (resume_btn, resume_btn_label) =
            make_icon_text_button("media-playback-start-symbolic", "Resume");
        resume_btn.add_css_class("flat");
        resume_btn.add_css_class("lindm-header-flat-btn");
        resume_btn.set_tooltip_text(Some("Resume selected downloads (Space)"));

        let (delete_btn, delete_btn_label) = make_icon_text_button("user-trash-symbolic", "Delete");
        delete_btn.add_css_class("flat");
        delete_btn.add_css_class("lindm-header-flat-btn");
        delete_btn.set_tooltip_text(Some("Remove selected downloads (Delete / Shift+Delete)"));

        selection_actions_box.append(&pause_btn);
        selection_actions_box.append(&resume_btn);
        selection_actions_box.append(&delete_btn);

        let saved_layout = load_ui_layout(&endpoint.config_dir);
        let sort_labels: Vec<&str> = SORT_OPTIONS.iter().map(|(_, lbl)| *lbl).collect();
        let sort_dropdown =
            DropDown::new(Some(StringList::new(&sort_labels)), gtk4::Expression::NONE);
        sort_dropdown.add_css_class("lindm-sort-dropdown");
        sort_dropdown.set_selected(sort_index_for_column(saved_layout.sort_column));
        sort_dropdown.set_tooltip_text(Some("Sort downloads"));
        sort_dropdown.update_property(&[gtk4::accessible::Property::Label("Sort by")]);

        let sort_dir_btn = Button::from_icon_name(sort_dir_icon(saved_layout.sort_direction));
        sort_dir_btn.add_css_class("flat");
        sort_dir_btn.add_css_class("lindm-header-flat-btn");
        sort_dir_btn.add_css_class("lindm-icon-btn");
        apply_sort_dir_a11y(&sort_dir_btn, saved_layout.sort_direction);

        let search_btn = ToggleButton::new();
        search_btn.set_icon_name("system-search-symbolic");
        search_btn.add_css_class("flat");
        search_btn.add_css_class("lindm-header-flat-btn");
        search_btn.add_css_class("lindm-icon-btn");
        search_btn.set_tooltip_text(Some("Filter downloads (Ctrl+F)"));
        search_btn.update_property(&[gtk4::accessible::Property::Label("Search")]);

        let details_btn = ToggleButton::new();
        details_btn.set_icon_name("view-list-symbolic");
        details_btn.add_css_class("flat");
        details_btn.add_css_class("lindm-header-flat-btn");
        details_btn.add_css_class("lindm-icon-btn");
        details_btn.set_tooltip_text(Some("Toggle connection segments drawer (Ctrl+I)"));
        details_btn.update_property(&[gtk4::accessible::Property::Label("Segments")]);

        let downloads_header_controls = GtkBox::new(Orientation::Horizontal, 4);
        downloads_header_controls.set_valign(Align::Center);
        downloads_header_controls.append(&selection_actions_box);
        downloads_header_controls.append(&search_btn);
        downloads_header_controls.append(&sort_dropdown);
        downloads_header_controls.append(&sort_dir_btn);
        downloads_header_controls.append(&details_btn);

        let win_controls = WindowControls::new(PackType::End);

        workspace_header.append(&view_title_label);
        workspace_header.append(&view_count_pill);
        workspace_header.append(&header_connecting_box);
        workspace_header.append(&header_throughput_box);
        workspace_header.append(&header_spacer);
        workspace_header.append(&downloads_header_controls);
        workspace_header.append(&win_controls);

        title_split.append(&workspace_header);
        title_handle.set_child(Some(&title_split));
        window.set_titlebar(Some(&title_handle));

        // Main Split Body: Left Navigation Rail + Right Workspace Stack
        let main_split = GtkBox::new(Orientation::Horizontal, 0);
        main_split.set_vexpand(true);
        main_split.set_hexpand(true);

        let rail_box = GtkBox::new(Orientation::Vertical, 4);
        rail_box.set_width_request(RAIL_EXPANDED_WIDTH);
        rail_box.set_hexpand(false);
        rail_box.set_vexpand(true);
        rail_box.add_css_class("lindm-rail");

        let (add_btn, add_btn_label) = make_icon_text_button("list-add-symbolic", "Add URL");
        add_btn.add_css_class("suggested-action");
        add_btn.add_css_class("lindm-primary-btn");
        add_btn.set_margin_bottom(8);
        add_btn.set_tooltip_text(Some("Add download URL (Ctrl+N)"));
        add_btn.update_property(&[gtk4::accessible::Property::Label("Add URL")]);
        rail_box.append(&add_btn);

        let nav_buttons: [NavButtonWidgets; 5] = QueueFilter::ALL.map(|filter| {
            let inner_row = GtkBox::new(Orientation::Horizontal, 8);
            inner_row.set_valign(Align::Center);
            inner_row.add_css_class("lindm-nav-inner");
            let icon = Image::from_icon_name(filter.icon_name());
            icon.set_pixel_size(15);
            icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
            let label = Label::new(Some(filter.label()));
            label.set_halign(Align::Start);
            label.set_hexpand(true);
            label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            let count_label = Label::new(None);
            count_label.add_css_class("lindm-nav-count");
            count_label.add_css_class("lindm-numeric");
            count_label.set_visible(false);
            inner_row.append(&icon);
            inner_row.append(&label);
            inner_row.append(&count_label);

            let overlay = wrap_nav_button_with_pill(&inner_row);
            let button = ToggleButton::new();
            button.set_child(Some(&overlay));
            button.add_css_class("flat");
            button.add_css_class("lindm-nav-btn");
            button.set_tooltip_text(Some(filter.label()));
            button.update_property(&[gtk4::accessible::Property::Label(filter.label())]);
            rail_box.append(&button);
            NavButtonWidgets {
                button,
                inner_row,
                label,
                count_label,
            }
        });
        for i in 1..nav_buttons.len() {
            nav_buttons[i]
                .button
                .set_group(Some(&nav_buttons[0].button));
        }
        nav_buttons[0].button.set_active(true);

        let rail_spacer = GtkBox::new(Orientation::Vertical, 0);
        rail_spacer.set_vexpand(true);
        rail_box.append(&rail_spacer);

        let rail_bottom_sep = Separator::new(Orientation::Horizontal);
        rail_bottom_sep.set_margin_top(6);
        rail_bottom_sep.set_margin_bottom(6);
        rail_box.append(&rail_bottom_sep);

        let settings_nav_inner = GtkBox::new(Orientation::Horizontal, 8);
        settings_nav_inner.set_valign(Align::Center);
        settings_nav_inner.add_css_class("lindm-nav-inner");
        let settings_icon = Image::from_icon_name("emblem-system-symbolic");
        settings_icon.set_pixel_size(15);
        settings_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
        let settings_nav_label = Label::new(Some("Settings"));
        settings_nav_label.set_halign(Align::Start);
        settings_nav_label.set_hexpand(true);
        settings_nav_inner.append(&settings_icon);
        settings_nav_inner.append(&settings_nav_label);

        let settings_overlay = wrap_nav_button_with_pill(&settings_nav_inner);
        let settings_nav_btn = ToggleButton::new();
        settings_nav_btn.set_child(Some(&settings_overlay));
        settings_nav_btn.add_css_class("flat");
        settings_nav_btn.add_css_class("lindm-nav-btn");
        settings_nav_btn.add_css_class("lindm-settings-nav");
        settings_nav_btn.set_tooltip_text(Some("Open Settings (Ctrl+,)"));
        settings_nav_btn.update_property(&[gtk4::accessible::Property::Label("Settings")]);
        rail_box.append(&settings_nav_btn);

        main_split.append(&rail_box);

        // Right Workspace Pane
        let downloads_page = GtkBox::new(Orientation::Vertical, 0);
        downloads_page.set_vexpand(true);
        downloads_page.set_hexpand(true);

        // Contextual Disconnected warning banner (hidden when healthy or connecting)
        let conn_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(rev_dur)
            .reveal_child(false)
            .build();
        let conn_bar = GtkBox::new(Orientation::Horizontal, 10);
        conn_bar.add_css_class("lindm-conn-bar");
        let conn_err_dot = GtkBox::new(Orientation::Horizontal, 0);
        conn_err_dot.set_valign(Align::Center);
        conn_err_dot.add_css_class("lindm-status-dot");
        conn_err_dot.add_css_class("lindm-dot-error");
        conn_err_dot.set_accessible_role(gtk4::AccessibleRole::Presentation);
        let conn_error_label = Label::new(None);
        conn_error_label.set_halign(Align::Start);
        conn_error_label.set_hexpand(true);
        conn_error_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        conn_error_label.add_css_class("lindm-status-error");
        let conn_retry_btn = Button::with_label("Retry");
        conn_retry_btn.set_tooltip_text(Some("Reconnect to LinDM background service"));
        conn_bar.append(&conn_err_dot);
        conn_bar.append(&conn_error_label);
        conn_bar.append(&conn_retry_btn);
        conn_revealer.set_child(Some(&conn_bar));
        downloads_page.append(&conn_revealer);

        let pair_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(rev_dur)
            .reveal_child(false)
            .build();
        let pair_bar = GtkBox::new(Orientation::Horizontal, 10);
        pair_bar.add_css_class("lindm-pair-bar");

        let pair_label = Label::new(None);
        pair_label.set_halign(Align::Start);
        pair_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        let pair_code_label = Label::new(None);
        pair_code_label.add_css_class("lindm-pair-code");
        pair_code_label.set_hexpand(true);
        pair_code_label.set_halign(Align::Start);

        let pair_deny_btn = Button::with_label("Deny");
        let pair_approve_btn = Button::with_label("Approve");
        pair_approve_btn.add_css_class("suggested-action");
        pair_approve_btn.add_css_class("lindm-primary-btn");

        pair_bar.append(&pair_label);
        pair_bar.append(&pair_code_label);
        pair_bar.append(&pair_deny_btn);
        pair_bar.append(&pair_approve_btn);
        pair_revealer.set_child(Some(&pair_bar));
        downloads_page.append(&pair_revealer);

        let update_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(rev_dur)
            .reveal_child(false)
            .build();
        let update_bar = GtkBox::new(Orientation::Horizontal, 8);
        update_bar.add_css_class("lindm-update-bar");

        let update_label = Label::new(None);
        update_label.set_halign(Align::Start);
        update_label.set_hexpand(true);
        update_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        let update_copy_btn = Button::with_label("Copy Update Command");
        update_copy_btn.add_css_class("suggested-action");
        update_copy_btn.add_css_class("lindm-primary-btn");
        let update_release_btn = Button::with_label("Release Notes");
        let update_dismiss_btn = Button::with_label("Dismiss");
        update_dismiss_btn.add_css_class("flat");

        update_bar.append(&update_label);
        update_bar.append(&update_copy_btn);
        update_bar.append(&update_release_btn);
        update_bar.append(&update_dismiss_btn);
        update_revealer.set_child(Some(&update_bar));
        downloads_page.append(&update_revealer);

        let search_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(rev_dur)
            .reveal_child(false)
            .build();
        let search_bar = GtkBox::new(Orientation::Horizontal, 8);
        search_bar.add_css_class("lindm-search-bar");
        let search_entry = SearchEntry::builder()
            .placeholder_text("Filter by filename or URL...")
            .hexpand(true)
            .build();
        let search_count_label = Label::new(None);
        search_count_label.add_css_class("lindm-numeric");
        search_count_label.add_css_class("lindm-count-pill");
        search_count_label.set_visible(false);
        let search_close_btn = Button::with_label("Close");
        search_close_btn.add_css_class("flat");
        search_close_btn.set_tooltip_text(Some("Close search (Esc)"));
        search_bar.append(&search_entry);
        search_bar.append(&search_count_label);
        search_bar.append(&search_close_btn);
        search_revealer.set_child(Some(&search_bar));
        downloads_page.append(&search_revealer);

        let mut initial_model = DownloadTableModel::default();
        initial_model.set_sort(saved_layout.sort_column, saved_layout.sort_direction);
        let model = Rc::new(RefCell::new(initial_model));
        let search_query = Rc::new(RefCell::new(String::new()));
        let active_filter = Rc::new(Cell::new(QueueFilter::All));
        let bound_rows: Rc<RefCell<HashMap<String, BoundTransferRow>>> =
            Rc::new(RefCell::new(HashMap::new()));
        let context_menu_cb: ContextMenuCallback = Rc::new(RefCell::new(None));
        let row_quick_action_cb: RowQuickActionCallback = Rc::new(RefCell::new(None));
        let layout_prefs = Rc::new(RefCell::new(saved_layout));
        let layout_save_source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let suppress_sort_save = Rc::new(Cell::new(false));

        let list_store = gio::ListStore::new::<StringObject>();
        let custom_filter = {
            let model_f = model.clone();
            let query_f = search_query.clone();
            let filter_f = active_filter.clone();
            CustomFilter::new(move |obj| {
                let Some(so) = obj.downcast_ref::<StringObject>() else {
                    return false;
                };
                let query = query_f.borrow();
                let queue = filter_f.get();
                model_f
                    .borrow()
                    .get(&so.string())
                    .is_some_and(|view| queue.matches(view) && matches_search(view, &query))
            })
        };
        let filter_model =
            FilterListModel::new(Some(list_store.clone()), Some(custom_filter.clone()));

        let custom_sorter = {
            let model_s = model.clone();
            let prefs_s = layout_prefs.clone();
            CustomSorter::new(move |a, b| {
                let (Some(sa), Some(sb)) = (
                    a.downcast_ref::<StringObject>(),
                    b.downcast_ref::<StringObject>(),
                ) else {
                    return gtk4::Ordering::Equal;
                };
                let id_a = sa.string();
                let id_b = sb.string();
                let (sort_col, sort_dir) = {
                    let p = prefs_s.borrow();
                    (p.sort_column, p.sort_direction)
                };
                let m = model_s.borrow();
                match (m.get(id_a.as_str()), m.get(id_b.as_str())) {
                    (Some(va), Some(vb)) => compare_download_views(va, vb, sort_col, sort_dir)
                        .then_with(|| va.item.id.cmp(&vb.item.id))
                        .into(),
                    (Some(_), None) => gtk4::Ordering::Smaller,
                    (None, Some(_)) => gtk4::Ordering::Larger,
                    (None, None) => id_a.as_str().cmp(id_b.as_str()).into(),
                }
            })
        };
        let sort_model =
            SortListModel::new(Some(filter_model.clone()), Some(custom_sorter.clone()));
        let selection_model = MultiSelection::new(Some(sort_model));

        let factory = SignalListItemFactory::new();
        let list_view = ListView::new(Some(selection_model.clone()), Some(factory.clone()));
        list_view.set_single_click_activate(false);
        list_view.add_css_class("lindm-transfer-list");

        {
            let lv_w = list_view.downgrade();
            let ctx_cb = context_menu_cb.clone();
            let quick_cb = row_quick_action_cb.clone();
            factory.connect_setup(move |_, obj| {
                let Some(list_item) = obj.downcast_ref::<ListItem>() else {
                    return;
                };
                let row_id = Rc::new(RefCell::new(String::new()));

                let row_box = GtkBox::new(Orientation::Horizontal, 12);
                row_box.set_valign(Align::Center);
                row_box.add_css_class("lindm-transfer-row");

                let icon_box = GtkBox::new(Orientation::Horizontal, 0);
                icon_box.set_size_request(28, 28);
                icon_box.set_hexpand(false);
                icon_box.set_halign(Align::Start);
                icon_box.set_valign(Align::Center);
                icon_box.add_css_class("lindm-file-icon-box");
                icon_box.set_accessible_role(gtk4::AccessibleRole::Presentation);

                let file_icon = Image::from_icon_name("text-x-generic-symbolic");
                file_icon.set_pixel_size(16);
                file_icon.set_hexpand(false);
                file_icon.set_halign(Align::Center);
                file_icon.set_valign(Align::Center);
                file_icon.set_size_request(28, 28);
                file_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
                icon_box.append(&file_icon);

                let center = GtkBox::new(Orientation::Vertical, 4);
                center.set_hexpand(true);
                center.set_valign(Align::Center);

                // Tier 1: Filename (left) + Downloaded/Total size (right, tabular)
                let top_line = GtkBox::new(Orientation::Horizontal, 12);
                let filename_label = Label::new(None);
                filename_label.set_xalign(0.0);
                filename_label.set_hexpand(true);
                filename_label.set_single_line_mode(true);
                filename_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                filename_label.add_css_class("lindm-filename-label");

                let size_label = Label::new(None);
                size_label.set_xalign(1.0);
                size_label.set_single_line_mode(true);
                size_label.add_css_class("lindm-numeric");
                size_label.add_css_class("lindm-row-size");
                size_label.add_css_class("dim-label");

                top_line.append(&filename_label);
                top_line.append(&size_label);

                // Tier 2: Fixed-height slot holding slim 4px progress bar (zero vertical jump)
                let progress_slot = GtkBox::new(Orientation::Vertical, 0);
                progress_slot.set_valign(Align::Center);
                progress_slot.add_css_class("lindm-row-progress-slot");
                let progress_bar = ProgressBar::new();
                progress_bar.add_css_class("lindm-inline-progress");
                progress_bar.set_hexpand(true);
                progress_bar.set_valign(Align::Center);
                progress_bar.set_visible(false);
                progress_bar.set_accessible_role(gtk4::AccessibleRole::Presentation);
                progress_slot.append(&progress_bar);

                // Tier 3: Status + host (left) | Active speed & ETA or date (right, tabular)
                let bottom_line = GtkBox::new(Orientation::Horizontal, 12);
                let meta_label = Label::new(None);
                meta_label.set_xalign(0.0);
                meta_label.set_hexpand(true);
                meta_label.set_single_line_mode(true);
                meta_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                meta_label.add_css_class("lindm-numeric");
                meta_label.add_css_class("lindm-row-meta");
                meta_label.add_css_class("dim-label");

                let metric_label = Label::new(None);
                metric_label.set_xalign(1.0);
                metric_label.set_single_line_mode(true);
                metric_label.add_css_class("lindm-numeric");
                metric_label.add_css_class("lindm-row-metric");
                metric_label.add_css_class("dim-label");

                bottom_line.append(&meta_label);
                bottom_line.append(&metric_label);

                center.append(&top_line);
                center.append(&progress_slot);
                center.append(&bottom_line);

                let actions_box = GtkBox::new(Orientation::Horizontal, 2);
                actions_box.set_valign(Align::Center);

                let primary_action_btn = Button::from_icon_name("media-playback-pause-symbolic");
                primary_action_btn.add_css_class("flat");
                primary_action_btn.add_css_class("lindm-row-action-btn");
                primary_action_btn.update_property(&[gtk4::accessible::Property::Label("Pause")]);

                let more_btn = Button::from_icon_name("view-more-symbolic");
                more_btn.add_css_class("flat");
                more_btn.add_css_class("lindm-row-action-btn");
                more_btn.set_tooltip_text(Some("More actions"));
                more_btn.update_property(&[gtk4::accessible::Property::Label("More actions")]);

                actions_box.append(&primary_action_btn);
                actions_box.append(&more_btn);

                row_box.append(&icon_box);
                row_box.append(&center);
                row_box.append(&actions_box);

                // Quick action button handler
                {
                    let id_ref = row_id.clone();
                    let cb_ref = quick_cb.clone();
                    primary_action_btn.connect_clicked(move |_| {
                        let id = id_ref.borrow().clone();
                        if !id.is_empty() {
                            let handler = cb_ref.borrow().clone();
                            if let Some(cb) = handler {
                                cb(id);
                            }
                        }
                    });
                }

                // More actions button handler (opens row context menu)
                {
                    let item_w = list_item.downgrade();
                    let lv_ref = lv_w.clone();
                    let cb_ref = ctx_cb.clone();
                    more_btn.connect_clicked(move |btn| {
                        let (Some(li), Some(lv)) = (item_w.upgrade(), lv_ref.upgrade()) else {
                            return;
                        };
                        let pos = li.position();
                        if pos == INVALID_LIST_POSITION {
                            return;
                        }
                        let pt = btn
                            .compute_point(
                                &lv,
                                &gtk4::graphene::Point::new(
                                    btn.width() as f32 * 0.5,
                                    btn.height() as f32,
                                ),
                            )
                            .unwrap_or_else(|| gtk4::graphene::Point::new(24.0, 24.0));
                        let handler = cb_ref.borrow().clone();
                        if let Some(cb) = handler {
                            cb(pos, pt.x() as i32, pt.y() as i32);
                        }
                    });
                }

                // Right-click context menu on entire row
                let right_click = GestureClick::new();
                right_click.set_button(3);
                {
                    let item_w = list_item.downgrade();
                    let box_w = row_box.downgrade();
                    let lv_ref = lv_w.clone();
                    let cb_ref = ctx_cb.clone();
                    right_click.connect_pressed(move |_, _, x, y| {
                        let (Some(li), Some(w), Some(lv)) =
                            (item_w.upgrade(), box_w.upgrade(), lv_ref.upgrade())
                        else {
                            return;
                        };
                        let pos = li.position();
                        if pos == INVALID_LIST_POSITION {
                            return;
                        }
                        let pt = w
                            .compute_point(&lv, &gtk4::graphene::Point::new(x as f32, y as f32))
                            .unwrap_or_else(|| gtk4::graphene::Point::new(x as f32, y as f32));
                        let handler = cb_ref.borrow().clone();
                        if let Some(cb) = handler {
                            cb(pos, pt.x() as i32, pt.y() as i32);
                        }
                    });
                }
                row_box.add_controller(right_click);

                let bound = BoundTransferRow {
                    row_id,
                    file_icon,
                    filename_label,
                    size_label,
                    progress_bar,
                    meta_label,
                    metric_label,
                    primary_action_btn,
                };
                // Store bound widget handles on the row widget via QData-free unsafe-free closure map?
                // We look them up via predictable child hierarchy on bind, and keep row_id in bound_rows!
                // Wait: to keep zero unsafe and zero fragile child traversal, store BoundTransferRow in a
                // side Rc<RefCell<HashMap<glib::WeakRef or widget pointer?>>> No: even cleaner,
                // keep widget-to-row lookup using child positions (fixed 3 children created right above).
                let _ = &bound;
                list_item.set_child(Some(&row_box));
                // Keep row_id attached via widget tooltip/data? No! Look: we can store a Rc<RefCell<HashMap>>
                // keyed by a unique widget name (`lindm-row-slot-<N>`) set on row_box!
                let slot_key = NEXT_ROW_SLOT.with(|c| {
                    let v = c.get().wrapping_add(1);
                    c.set(v);
                    format!("lindm-row-{v}")
                });
                row_box.set_widget_name(&slot_key);
                ROW_SLOTS.with(|slots| {
                    slots.borrow_mut().insert(slot_key.clone(), bound);
                });
                row_box.connect_destroy(move |_| {
                    ROW_SLOTS.with(|slots| {
                        slots.borrow_mut().remove(&slot_key);
                    });
                });
            });
        }
        {
            let model_b = model.clone();
            let bound_b = bound_rows.clone();
            factory.connect_bind(move |_, obj| {
                let Some(list_item) = obj.downcast_ref::<ListItem>() else {
                    return;
                };
                let Some(so) = list_item.item().and_downcast::<StringObject>() else {
                    return;
                };
                let Some(row_box) = list_item.child().and_downcast::<GtkBox>() else {
                    return;
                };
                let slot_key = row_box.widget_name();
                let Some(row) = ROW_SLOTS.with(|s| s.borrow().get(slot_key.as_str()).cloned())
                else {
                    return;
                };
                let id = so.string().to_string();
                *row.row_id.borrow_mut() = id.clone();
                if let Some(view) = model_b.borrow().get(&id) {
                    row.apply_view(view);
                } else {
                    reset_status_bar_widget(&row.progress_bar);
                }
                bound_b.borrow_mut().insert(id, row);
            });
        }
        {
            let bound_u = bound_rows.clone();
            factory.connect_unbind(move |_, obj| {
                let Some(list_item) = obj.downcast_ref::<ListItem>() else {
                    return;
                };
                let Some(so) = list_item.item().and_downcast::<StringObject>() else {
                    return;
                };
                let id = so.string();
                if let Some(row_box) = list_item.child().and_downcast::<GtkBox>() {
                    let slot_key = row_box.widget_name();
                    if let Some(row) =
                        ROW_SLOTS.with(|s| s.borrow().get(slot_key.as_str()).cloned())
                    {
                        reset_status_bar_widget(&row.progress_bar);
                        row.row_id.borrow_mut().clear();
                        let mut map = bound_u.borrow_mut();
                        if map
                            .get(id.as_str())
                            .is_some_and(|b| b.filename_label == row.filename_label)
                        {
                            map.remove(id.as_str());
                        }
                    }
                }
            });
        }

        let list_scroller = ScrolledWindow::builder()
            .vexpand(true)
            .hexpand(true)
            .hscrollbar_policy(PolicyType::Never)
            .child(&list_view)
            .build();

        // Quiet, restrained Empty State (no competing orange primary CTA)
        let empty_box = GtkBox::new(Orientation::Vertical, 10);
        empty_box.set_valign(Align::Center);
        empty_box.set_halign(Align::Center);
        empty_box.add_css_class("lindm-empty-box");

        let empty_icon = Image::from_icon_name("folder-download-symbolic");
        empty_icon.set_pixel_size(40);
        empty_icon.set_halign(Align::Center);
        empty_icon.add_css_class("lindm-empty-icon");
        empty_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);

        let empty_label = Label::new(Some("Connecting to LinDM..."));
        empty_label.add_css_class("lindm-empty-title");
        empty_label.set_wrap(true);
        empty_label.set_justify(gtk4::Justification::Center);

        let empty_subtitle_label = Label::new(None);
        empty_subtitle_label.add_css_class("dim-label");
        empty_subtitle_label.set_wrap(true);
        empty_subtitle_label.set_max_width_chars(48);
        empty_subtitle_label.set_justify(gtk4::Justification::Center);
        empty_subtitle_label.set_visible(false);

        // Verified working keyboard shortcut hints (Ctrl+N and Ctrl+V)
        let empty_hints_box = GtkBox::new(Orientation::Horizontal, 8);
        empty_hints_box.set_halign(Align::Center);
        empty_hints_box.set_margin_top(4);
        let kbd_new = Label::new(Some("Ctrl+N"));
        kbd_new.add_css_class("lindm-kbd");
        let kbd_new_desc = Label::new(Some("Add URL"));
        kbd_new_desc.add_css_class("dim-label");
        let kbd_sep = Label::new(Some("·"));
        kbd_sep.add_css_class("dim-label");
        let kbd_paste = Label::new(Some("Ctrl+V"));
        kbd_paste.add_css_class("lindm-kbd");
        let kbd_paste_desc = Label::new(Some("Paste link"));
        kbd_paste_desc.add_css_class("dim-label");
        empty_hints_box.append(&kbd_new);
        empty_hints_box.append(&kbd_new_desc);
        empty_hints_box.append(&kbd_sep);
        empty_hints_box.append(&kbd_paste);
        empty_hints_box.append(&kbd_paste_desc);
        empty_hints_box.set_visible(false);

        let empty_action_btn = Button::with_label("Add download URL...");
        empty_action_btn.add_css_class("flat");
        empty_action_btn.add_css_class("lindm-empty-action-btn");
        empty_action_btn.set_tooltip_text(Some("Add download URL (Ctrl+N)"));
        empty_action_btn.set_halign(Align::Center);
        empty_action_btn.set_margin_top(6);
        empty_action_btn.set_visible(false);

        let empty_clear_btn = Button::with_label("Clear Search");
        empty_clear_btn.set_halign(Align::Center);
        empty_clear_btn.set_margin_top(6);
        empty_clear_btn.set_visible(false);

        empty_box.append(&empty_icon);
        empty_box.append(&empty_label);
        empty_box.append(&empty_subtitle_label);
        empty_box.append(&empty_hints_box);
        empty_box.append(&empty_action_btn);
        empty_box.append(&empty_clear_btn);

        let table_stack = Stack::new();
        table_stack.set_transition_type(StackTransitionType::None);
        table_stack.set_vexpand(true);
        table_stack.set_hexpand(true);
        table_stack.add_named(&list_scroller, Some("list"));
        table_stack.add_named(&empty_box, Some("empty"));
        table_stack.set_visible_child_name("empty");
        downloads_page.append(&table_stack);

        // Segments Drawer
        let drawer_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideUp)
            .transition_duration(rev_dur)
            .reveal_child(false)
            .build();
        let drawer_box = GtkBox::new(Orientation::Vertical, 6);
        drawer_box.add_css_class("lindm-drawer");

        let drawer_head = GtkBox::new(Orientation::Horizontal, 8);
        let drawer_title = Label::new(Some("Connection Segments"));
        drawer_title.set_halign(Align::Start);
        drawer_title.set_hexpand(true);
        drawer_title.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        drawer_title.add_css_class("lindm-kv-key");

        let drawer_close = Button::with_label("Hide");
        drawer_close.add_css_class("flat");
        drawer_head.append(&drawer_title);
        drawer_head.append(&drawer_close);
        drawer_box.append(&drawer_head);

        let drawer_subtitle = Label::new(Some("Select a download to see active connections."));
        drawer_subtitle.set_halign(Align::Start);
        drawer_subtitle.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        drawer_subtitle.add_css_class("dim-label");
        drawer_box.append(&drawer_subtitle);

        let segment_box = GtkBox::new(Orientation::Vertical, 6);
        segment_box.set_margin_top(2);
        segment_box.set_margin_bottom(8);
        segment_box.set_margin_end(8);
        let seg_scroller = ScrolledWindow::builder()
            .propagate_natural_height(true)
            .min_content_height(120)
            .max_content_height(240)
            .hscrollbar_policy(PolicyType::Never)
            .child(&segment_box)
            .build();
        drawer_box.append(&seg_scroller);
        drawer_revealer.set_child(Some(&drawer_box));
        downloads_page.append(&drawer_revealer);

        // Contextual Transient Toast (silent and hidden when idle & healthy)
        let toast_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideUp)
            .transition_duration(rev_dur)
            .reveal_child(false)
            .build();
        let toast_bar = GtkBox::new(Orientation::Horizontal, 8);
        toast_bar.add_css_class("lindm-toast-bar");
        let toast_label = Label::new(None);
        toast_label.set_halign(Align::Start);
        toast_label.set_hexpand(true);
        toast_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        toast_label.add_css_class("dim-label");
        toast_bar.append(&toast_label);
        toast_revealer.set_child(Some(&toast_bar));
        downloads_page.append(&toast_revealer);

        let settings_slot = GtkBox::new(Orientation::Vertical, 0);
        settings_slot.set_vexpand(true);
        settings_slot.set_hexpand(true);

        let workspace_stack = Stack::new();
        workspace_stack.set_transition_type(if anim {
            StackTransitionType::Crossfade
        } else {
            StackTransitionType::None
        });
        workspace_stack.set_transition_duration(if anim { STACK_TRANSITION_MS } else { 0 });
        workspace_stack.set_vexpand(true);
        workspace_stack.set_hexpand(true);
        workspace_stack.add_named(&downloads_page, Some("downloads"));
        workspace_stack.add_named(&settings_slot, Some("settings"));
        workspace_stack.set_visible_child_name("downloads");

        main_split.append(&workspace_stack);
        window.set_child(Some(&main_split));

        let (tray_active_tx, _tray_active_rx) = watch::channel(0usize);

        let controller = Rc::new(Self {
            app: app.clone(),
            hold_guard: RefCell::new(Some(app.hold())),
            window: window.clone(),
            endpoint,
            rt,
            client: RefCell::new(None),
            tray_handle: RefCell::new(None),
            tray_online: Arc::new(AtomicBool::new(false)),
            tray_active_tx: RefCell::new(Some(tray_active_tx)),
            refresh_in_flight: Cell::new(false),
            refresh_pending: Cell::new(false),
            model,
            settings: RefCell::new(Settings::default()),
            selected_ids: RefCell::new(Vec::new()),
            rail_top,
            rail_box,
            brand_icon,
            brand_wordmark,
            rail_toggle_btn,
            add_btn,
            add_btn_label,
            nav_buttons,
            settings_nav_btn,
            settings_nav_inner,
            settings_nav_label,
            rail_manual_compact: Cell::new(None),
            rail_is_compact: Cell::new(false),
            active_filter,
            workspace_stack,
            settings_slot,
            inline_settings: RefCell::new(None),
            view_title_label,
            view_count_pill,
            header_connecting_box,
            header_throughput_box,
            header_speed_label,
            header_active_label,
            downloads_header_controls,
            selection_actions_box,
            pause_btn,
            pause_btn_label,
            resume_btn,
            resume_btn_label,
            delete_btn,
            delete_btn_label,
            search_btn,
            sort_dropdown,
            sort_dir_btn,
            details_btn: details_btn.clone(),
            search_revealer,
            search_entry,
            search_count_label,
            search_query,
            list_store,
            custom_filter,
            filter_model,
            custom_sorter,
            selection_model,
            list_view,
            table_stack,
            empty_icon,
            empty_label,
            empty_subtitle_label,
            empty_hints_box,
            empty_action_btn,
            empty_clear_btn,
            bound_rows,
            context_menu_cb,
            row_quick_action_cb,
            layout_prefs,
            layout_save_source,
            suppress_sort_save,
            drawer_revealer: drawer_revealer.clone(),
            drawer_title,
            drawer_subtitle,
            segment_box,
            segment_rows: RefCell::new(Vec::new()),
            conn_revealer,
            conn_error_label,
            conn_retry_btn,
            pair_revealer,
            pair_label,
            pair_code_label,
            pair_approve_btn,
            pair_deny_btn,
            pairing_queue: RefCell::new(PairingQueue::default()),
            pairing_in_flight: Cell::new(false),
            pairing_delay_source: RefCell::new(None),
            pairing_expiry_source: RefCell::new(None),
            update_revealer,
            update_label,
            update_copy_btn,
            update_release_btn,
            update_dismiss_btn,
            pending_update: RefCell::new(None),
            startup_update_checked: Cell::new(false),
            toast_revealer,
            toast_label,
            status_generation: Rc::new(Cell::new(0)),
            footer_conn: Rc::new(Cell::new(FooterConnection::Connecting)),
            disconnected_reason: Rc::new(RefCell::new(None)),
            progress_windows: RefCell::new(HashMap::new()),
            add_url_dialog: RefCell::new(None),
            delete_dialog: RefCell::new(None),
            properties_dialog: RefCell::new(None),
        });

        controller.wire_signals(&drawer_close, &search_close_btn);
        controller
    }

    fn sync_animations(&self, enabled: bool) {
        let rev_dur = if enabled { REVEALER_TRANSITION_MS } else { 0 };
        self.search_revealer.set_transition_duration(rev_dur);
        self.drawer_revealer.set_transition_duration(rev_dur);
        self.conn_revealer.set_transition_duration(rev_dur);
        self.pair_revealer.set_transition_duration(rev_dur);
        self.update_revealer.set_transition_duration(rev_dur);
        self.toast_revealer.set_transition_duration(rev_dur);
        if enabled {
            self.workspace_stack
                .set_transition_type(StackTransitionType::Crossfade);
            self.workspace_stack
                .set_transition_duration(STACK_TRANSITION_MS);
        } else {
            self.workspace_stack
                .set_transition_type(StackTransitionType::None);
            self.workspace_stack.set_transition_duration(0);
        }
        if let Some(view) = self.inline_settings.borrow().as_ref() {
            view.sync_animations(enabled);
        }
        for state in self.progress_windows.borrow().values() {
            if enabled {
                state
                    .tab_stack
                    .set_transition_type(StackTransitionType::Crossfade);
                state.tab_stack.set_transition_duration(STACK_TRANSITION_MS);
            } else {
                state
                    .tab_stack
                    .set_transition_type(StackTransitionType::None);
                state.tab_stack.set_transition_duration(0);
            }
        }
    }

    fn set_rail_compact(&self, compact: bool) {
        if self.rail_is_compact.replace(compact) == compact {
            return;
        }
        let width = if compact {
            RAIL_COMPACT_WIDTH
        } else {
            RAIL_EXPANDED_WIDTH
        };
        self.rail_top.set_width_request(width);
        self.rail_box.set_width_request(width);
        if compact {
            self.window.add_css_class("lindm-rail-compact");
        } else {
            self.window.remove_css_class("lindm-rail-compact");
        }
        self.brand_icon.set_visible(!compact);
        self.brand_wordmark.set_visible(!compact);
        self.rail_toggle_btn.set_hexpand(compact);
        self.rail_toggle_btn
            .set_halign(if compact { Align::Center } else { Align::End });
        let toggle_label = if compact {
            "Expand sidebar"
        } else {
            "Collapse sidebar"
        };
        self.rail_toggle_btn.set_tooltip_text(Some(toggle_label));
        self.rail_toggle_btn
            .update_property(&[gtk4::accessible::Property::Label(toggle_label)]);
        let nav_row_align = if compact { Align::Center } else { Align::Fill };
        self.add_btn_label.set_visible(!compact);
        self.settings_nav_label.set_visible(!compact);
        self.settings_nav_inner.set_halign(nav_row_align);
        for nav in &self.nav_buttons {
            nav.label.set_visible(!compact);
            nav.inner_row.set_halign(nav_row_align);
            if compact {
                nav.count_label.set_visible(false);
            }
        }
        if !compact {
            self.refresh_queue_counts();
        }
    }

    fn sync_rail_for_window_width(&self, width: i32) {
        if width <= 0 {
            return;
        }
        let auto_compact = width <= NARROW_RAIL_BREAKPOINT;
        let compact = self.rail_manual_compact.get().unwrap_or(auto_compact);
        self.set_rail_compact(compact);
    }

    fn is_settings_open(&self) -> bool {
        self.workspace_stack.visible_child_name().as_deref() == Some("settings")
    }

    fn set_queue_filter(&self, filter: QueueFilter) {
        if self.is_settings_open() {
            self.close_inline_settings();
        }
        if self.active_filter.replace(filter) != filter {
            self.custom_filter.changed(FilterChange::Different);
            self.selection_model.unselect_all();
        }
        self.view_title_label.set_text(filter.label());
        self.update_search_and_empty_state();
        self.sync_selected_ids_from_selection();
    }

    fn refresh_queue_counts(&self) {
        let counts = QueueCounts::from_model(&self.model.borrow());
        let compact = self.rail_is_compact.get();
        for (idx, filter) in QueueFilter::ALL.iter().enumerate() {
            let n = counts.for_filter(*filter);
            let nav = &self.nav_buttons[idx];
            let text = n.to_string();
            if nav.count_label.text().as_str() != text {
                nav.count_label.set_text(&text);
            }
            // Omit zero count badges to keep the sidebar calm when idle.
            nav.count_label.set_visible(!compact && n > 0);
        }
        if !self.is_settings_open() {
            let active_count = counts.for_filter(self.active_filter.get());
            if active_count > 0 {
                self.view_count_pill.set_text(&active_count.to_string());
                self.view_count_pill.set_visible(true);
            } else {
                self.view_count_pill.set_visible(false);
            }
        }
    }

    fn wire_signals(self: &Rc<Self>, drawer_close: &Button, search_close_btn: &Button) {
        {
            let ctrl = self.clone();
            self.window.connect_close_request(move |win| {
                if ctrl.tray_online.load(Ordering::Acquire) {
                    win.set_visible(false);
                    glib::Propagation::Stop
                } else {
                    ctrl.quit_ui();
                    glib::Propagation::Proceed
                }
            });
        }

        // Responsive rail collapse when window width <= 780px
        {
            let ctrl_w = Rc::downgrade(self);
            self.window.connect_realize(move |win| {
                if let Some(surface) = win.surface() {
                    let cw = ctrl_w.clone();
                    surface.connect_width_notify(move |s| {
                        if let Some(ctrl) = cw.upgrade() {
                            ctrl.sync_rail_for_window_width(s.width());
                        }
                    });
                }
            });
        }
        {
            let ctrl = self.clone();
            self.rail_toggle_btn.connect_clicked(move |_| {
                let next = !ctrl.rail_is_compact.get();
                ctrl.rail_manual_compact.set(Some(next));
                ctrl.set_rail_compact(next);
            });
        }

        // Queue filter rail buttons
        for (idx, filter) in QueueFilter::ALL.iter().enumerate() {
            let ctrl = self.clone();
            let filter = *filter;
            self.nav_buttons[idx].button.connect_toggled(move |btn| {
                if btn.is_active() {
                    ctrl.set_queue_filter(filter);
                }
            });
            let ctrl_click = self.clone();
            self.nav_buttons[idx].button.connect_clicked(move |_| {
                if ctrl_click.is_settings_open() {
                    ctrl_click.set_queue_filter(filter);
                }
            });
        }

        // Settings rail button (returning via sidebar filters or Escape)
        {
            let ctrl = self.clone();
            self.settings_nav_btn.connect_toggled(move |btn| {
                if btn.is_active() {
                    if !ctrl.is_settings_open() {
                        ctrl.open_settings_on_tab(SettingsTab::General);
                    }
                } else if ctrl.is_settings_open() {
                    ctrl.close_inline_settings();
                }
            });
        }
        // Contextual Disconnected Retry action
        {
            let ctrl = self.clone();
            self.conn_retry_btn.connect_clicked(move |_| {
                ctrl.retry_daemon_connection();
            });
        }
        // Sync transitions when desktop reduced-motion (gtk-enable-animations) toggles
        if let Some(settings) = gtk4::Settings::default() {
            let ctrl_w = Rc::downgrade(self);
            let id = settings.connect_gtk_enable_animations_notify(move |s| {
                if let Some(ctrl) = ctrl_w.upgrade() {
                    ctrl.sync_animations(s.is_gtk_enable_animations());
                }
            });
            let settings_drop = RefCell::new(Some((settings, id)));
            self.window.connect_destroy(move |_| {
                if let Some((s, hid)) = settings_drop.borrow_mut().take() {
                    s.disconnect(hid);
                }
            });
        }

        // Sort dropdown & direction button
        {
            let ctrl = self.clone();
            self.sort_dropdown.connect_selected_notify(move |dd| {
                if ctrl.suppress_sort_save.get() {
                    return;
                }
                let next_col = sort_column_for_index(dd.selected());
                let next_dir = next_col.default_direction();
                ctrl.apply_sort_selection(next_col, next_dir, true);
            });
        }
        {
            let ctrl = self.clone();
            self.sort_dir_btn.connect_clicked(move |_| {
                let (col, dir) = {
                    let prefs = ctrl.layout_prefs.borrow();
                    (prefs.sort_column, prefs.sort_direction.toggle())
                };
                ctrl.apply_sort_selection(col, dir, true);
            });
        }

        {
            let ctrl = self.clone();
            self.selection_model
                .connect_selection_changed(move |_, _, _| {
                    ctrl.sync_selected_ids_from_selection();
                });
        }
        {
            let ctrl = self.clone();
            self.selection_model
                .connect_items_changed(move |_, _, _, _| {
                    ctrl.sync_selected_ids_from_selection();
                    ctrl.update_search_and_empty_state();
                });
        }

        {
            let ctrl = self.clone();
            self.list_view.connect_activate(move |_, pos| {
                if let Some(so) = ctrl
                    .selection_model
                    .item(pos)
                    .and_downcast::<StringObject>()
                {
                    let id = so.string().to_string();
                    let status = ctrl.model.borrow().get(&id).map(|v| v.item.status);
                    if matches!(
                        status,
                        Some(
                            PersistedStatus::Downloading
                                | PersistedStatus::Paused
                                | PersistedStatus::Queued
                                | PersistedStatus::Failed
                        )
                    ) {
                        ctrl.open_or_focus_progress_window(&id);
                    } else {
                        ctrl.open_properties_dialog(&id);
                    }
                }
            });
        }

        // Per-row primary quick action (Pause / Resume / Open Folder)
        {
            let ctrl_w = Rc::downgrade(self);
            *self.row_quick_action_cb.borrow_mut() = Some(Rc::new(move |id: String| {
                let Some(ctrl) = ctrl_w.upgrade() else {
                    return;
                };
                let item_opt = ctrl.model.borrow().get(&id).map(|v| v.item.clone());
                let Some(item) = item_opt else {
                    return;
                };
                match item.status {
                    PersistedStatus::Downloading | PersistedStatus::Queued => {
                        ctrl.run_single_pause_resume(&id, true);
                    }
                    PersistedStatus::Paused | PersistedStatus::Failed => {
                        ctrl.run_single_pause_resume(&id, false);
                    }
                    PersistedStatus::Completed if !item.file_missing => {
                        open_path_async(&ctrl.rt, parent_folder(&item.dest_path).to_path_buf());
                    }
                    PersistedStatus::Completed => {}
                }
            }));
        }

        {
            let ctrl = self.clone();
            self.search_entry
                .connect_changed(move |_| ctrl.apply_search_filter());
        }
        {
            let ctrl = self.clone();
            self.search_entry
                .connect_stop_search(move |_| ctrl.close_search_bar());
        }
        {
            let ctrl = self.clone();
            search_close_btn.connect_clicked(move |_| ctrl.close_search_bar());
        }
        {
            let ctrl = self.clone();
            self.empty_action_btn
                .connect_clicked(move |_| ctrl.open_add_url_dialog(None));
        }
        {
            let ctrl = self.clone();
            self.empty_clear_btn.connect_clicked(move |_| {
                ctrl.search_entry.set_text("");
                if ctrl.active_filter.get() != QueueFilter::All {
                    ctrl.nav_buttons[0].button.set_active(true);
                }
                ctrl.list_view.grab_focus();
            });
        }

        {
            let ctrl = self.clone();
            self.search_btn.connect_toggled(move |btn| {
                let open = btn.is_active();
                ctrl.search_revealer.set_reveal_child(open);
                if open {
                    ctrl.focus_search_entry();
                } else {
                    ctrl.search_entry.set_text("");
                    ctrl.list_view.grab_focus();
                }
            });
        }

        {
            let ctrl = self.clone();
            self.details_btn.connect_toggled(move |btn| {
                ctrl.drawer_revealer.set_reveal_child(btn.is_active());
                if btn.is_active() {
                    ctrl.refresh_drawer();
                }
            });
        }
        {
            let details_btn = self.details_btn.clone();
            drawer_close.connect_clicked(move |_| {
                details_btn.set_active(false);
            });
        }

        {
            let ctrl = self.clone();
            self.add_btn
                .connect_clicked(move |_| ctrl.open_add_url_dialog(None));
        }
        {
            let ctrl = self.clone();
            self.pause_btn
                .connect_clicked(move |_| ctrl.run_batch_action(true));
        }
        {
            let ctrl = self.clone();
            self.resume_btn
                .connect_clicked(move |_| ctrl.run_batch_action(false));
        }
        {
            let ctrl = self.clone();
            self.delete_btn.connect_clicked(move |_| {
                ctrl.open_delete_confirm_dialog(RemoveMode::RemoveFromList)
            });
        }
        {
            let ctrl = self.clone();
            self.update_copy_btn.connect_clicked(move |btn| {
                if copy_to_clipboard(LINUX_UPDATE_COMMAND) {
                    btn.set_label("Copied");
                    ctrl.set_transient_status("Update command copied to clipboard");
                    let btn_reset = btn.downgrade();
                    glib::timeout_add_local_once(Duration::from_secs(2), move || {
                        if let Some(b) = btn_reset.upgrade() {
                            b.set_label("Copy Update Command");
                        }
                    });
                }
            });
        }
        {
            let ctrl = self.clone();
            self.update_release_btn.connect_clicked(move |_| {
                if let Some((_, url)) = ctrl.pending_update.borrow().as_ref() {
                    let target = url.clone();
                    ctrl.rt.spawn(async move {
                        open_http_url(&target).await;
                    });
                }
            });
        }
        {
            let ctrl = self.clone();
            self.update_dismiss_btn
                .connect_clicked(move |_| ctrl.dismiss_update_banner());
        }
        {
            let ctrl = self.clone();
            self.pair_approve_btn
                .connect_clicked(move |_| ctrl.respond_to_pairing(true));
        }
        {
            let ctrl = self.clone();
            self.pair_deny_btn
                .connect_clicked(move |_| ctrl.respond_to_pairing(false));
        }

        self.wire_context_menu();
        self.wire_shortcuts();
    }

    fn apply_sort_selection(&self, sort_col: SortColumn, sort_dir: SortDirection, persist: bool) {
        let changed = {
            let mut prefs = self.layout_prefs.borrow_mut();
            if prefs.sort_column != sort_col || prefs.sort_direction != sort_dir {
                prefs.sort_column = sort_col;
                prefs.sort_direction = sort_dir;
                true
            } else {
                false
            }
        };
        self.suppress_sort_save.set(true);
        self.sort_dropdown
            .set_selected(sort_index_for_column(sort_col));
        self.suppress_sort_save.set(false);
        self.sort_dir_btn.set_icon_name(sort_dir_icon(sort_dir));
        apply_sort_dir_a11y(&self.sort_dir_btn, sort_dir);
        self.model.borrow_mut().set_sort(sort_col, sort_dir);
        self.custom_sorter.changed(SorterChange::Different);
        if changed && persist {
            schedule_layout_save(
                self.endpoint.config_dir.clone(),
                self.layout_prefs.clone(),
                self.layout_save_source.clone(),
            );
        }
    }

    fn wire_context_menu(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let add_act = |name: &str, f: fn(&Rc<Self>)| {
            let act = gio::SimpleAction::new(name, None);
            let ctrl = self.clone();
            act.connect_activate(move |_, _| f(&ctrl));
            group.add_action(&act);
            act
        };
        let act_pause = add_act("pause", |c| c.run_batch_action(true));
        let act_resume = add_act("resume", |c| c.run_batch_action(false));
        let act_open_file = add_act("open_file", |c| c.open_selected_path(false));
        let act_open_folder = add_act("open_folder", |c| c.open_selected_path(true));
        let act_copy_url = add_act("copy_url", |c| c.copy_selected_url());
        let act_redownload = add_act("redownload", |c| c.redownload_selected());
        let act_show_progress = add_act("show_progress", |c| {
            let id = {
                let ids = c.selected_ids.borrow();
                (ids.len() == 1).then(|| ids[0].clone())
            };
            if let Some(id) = id {
                c.open_or_focus_progress_window(&id);
            }
        });
        let act_properties = add_act("properties", |c| {
            let id = {
                let ids = c.selected_ids.borrow();
                (ids.len() == 1).then(|| ids[0].clone())
            };
            if let Some(id) = id {
                c.open_properties_dialog(&id);
            }
        });
        let act_inspect = add_act("inspect_segments", |c| {
            c.details_btn.set_active(true);
            c.drawer_revealer.set_reveal_child(true);
            c.refresh_drawer();
        });
        let act_remove_list = add_act("remove_list", |c| {
            c.open_delete_confirm_dialog(RemoveMode::RemoveFromList)
        });
        let act_delete_file_only = add_act("delete_file_only", |c| {
            c.open_delete_confirm_dialog(RemoveMode::DeleteFileKeepHistory)
        });
        let act_remove_and_delete = add_act("remove_and_delete", |c| {
            c.open_delete_confirm_dialog(RemoveMode::RemoveAndDeleteFile)
        });
        self.list_view.insert_action_group("row", Some(&group));

        let menu = gio::Menu::new();
        for section in [
            &[
                ("Show Progress Window", "row.show_progress"),
                ("Pause", "row.pause"),
                ("Resume", "row.resume"),
            ][..],
            &[
                ("Open File", "row.open_file"),
                ("Open Folder", "row.open_folder"),
                ("Copy URL", "row.copy_url"),
                ("Redownload", "row.redownload"),
                ("Inspect Segments", "row.inspect_segments"),
                ("Properties", "row.properties"),
            ],
            &[
                ("Remove from list", "row.remove_list"),
                ("Delete file (keep in history)", "row.delete_file_only"),
                ("Remove from list & delete file", "row.remove_and_delete"),
            ],
        ] {
            let sub = gio::Menu::new();
            for &(label, action) in section {
                sub.append(Some(label), Some(action));
            }
            menu.append_section(None, &sub);
        }

        let popover = PopoverMenu::from_model(Some(&menu));
        popover.set_parent(&self.list_view);
        popover.set_has_arrow(false);
        popover.set_halign(Align::Start);
        let pop_destroy = popover.clone();
        self.list_view
            .connect_destroy(move |_| pop_destroy.unparent());

        let ctrl_weak = Rc::downgrade(self);
        *self.context_menu_cb.borrow_mut() = Some(Rc::new(move |pos: u32, x: i32, y: i32| {
            let Some(ctrl) = ctrl_weak.upgrade() else {
                return;
            };
            if !ctrl.selection_model.is_selected(pos) {
                ctrl.selection_model.select_item(pos, true);
            }
            let s = ctrl.selection_summary();
            let single = s.total == 1;
            let single_non_completed = single && s.completed == 0;
            act_show_progress.set_enabled(single_non_completed);
            act_pause.set_enabled(s.pausable > 0);
            act_resume.set_enabled(s.resumable > 0);
            act_open_file.set_enabled(s.single_openable);
            act_open_folder.set_enabled(single);
            act_copy_url.set_enabled(single);
            act_redownload.set_enabled(s.single_redownloadable);
            act_inspect.set_enabled(single);
            act_properties.set_enabled(single);
            act_remove_list.set_enabled(s.total > 0);
            act_delete_file_only.set_enabled(s.completed_present > 0);
            act_remove_and_delete.set_enabled(s.completed_present > 0);
            popover.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
            popover.popup();
        }));
    }

    fn open_context_menu_for_selection(&self) -> bool {
        let bitset = self.selection_model.selection();
        if bitset.is_empty() {
            return false;
        }
        let pos = bitset.minimum();
        let (x, y) = GtkWindowExt::focus(&self.window)
            .filter(|w| is_focus_inside_list_row(w, &self.list_view))
            .and_then(|w| {
                w.compute_point(
                    &self.list_view,
                    &gtk4::graphene::Point::new(24.0, (w.height() as f32) * 0.5),
                )
            })
            .map(|pt| (pt.x().max(0.0) as i32, pt.y().max(0.0) as i32))
            .unwrap_or((24, (self.list_view.height() / 2).max(32)));
        let handler = self.context_menu_cb.borrow().clone();
        if let Some(cb) = handler {
            cb(pos, x, y);
            true
        } else {
            false
        }
    }

    fn wire_shortcuts(self: &Rc<Self>) {
        let sc = ShortcutController::new();
        sc.set_scope(ShortcutScope::Local);
        sc.set_propagation_phase(PropagationPhase::Bubble);

        let add = |trigger: &str, skip_editable: bool, f: fn(&Rc<Self>)| {
            let ctrl = self.clone();
            sc.add_shortcut(Shortcut::new(
                ShortcutTrigger::parse_string(trigger),
                Some(CallbackAction::new(move |_, _| {
                    if skip_editable && is_editable_focused(&ctrl.window) {
                        return glib::Propagation::Proceed;
                    }
                    f(&ctrl);
                    glib::Propagation::Stop
                })),
            ));
        };

        add("<Control>n", false, |c| c.open_add_url_dialog(None));
        add("<Control>v", true, |c| {
            if !c.is_settings_open() {
                c.paste_url_from_clipboard();
            }
        });
        add("<Control>f", false, |c| {
            if c.is_settings_open() {
                c.close_inline_settings();
            }
            c.search_btn.set_active(true);
            c.search_revealer.set_reveal_child(true);
            c.focus_search_entry();
        });
        add("<Control>i", false, |c| {
            if !c.is_settings_open() {
                c.details_btn.set_active(!c.details_btn.is_active());
            }
        });
        add("<Control>a", true, |c| {
            if !c.is_settings_open() {
                c.select_all_visible();
            }
        });
        add("<Control><Shift>a", true, |c| {
            if !c.is_settings_open() {
                c.selection_model.unselect_all();
            }
        });
        add("<Control>o", true, |c| {
            if !c.is_settings_open() && c.selected_ids.borrow().len() == 1 {
                c.open_selected_path(true);
            }
        });
        add("Delete", true, |c| {
            if !c.is_settings_open() && !c.selected_ids.borrow().is_empty() {
                c.open_delete_confirm_dialog(RemoveMode::RemoveFromList);
            }
        });
        add("<Shift>Delete", true, |c| {
            if !c.is_settings_open() && !c.selected_ids.borrow().is_empty() {
                c.open_delete_confirm_dialog(RemoveMode::RemoveAndDeleteFile);
            }
        });
        add("<Control>comma", false, |c| {
            if c.is_settings_open() {
                c.close_inline_settings();
            } else {
                c.open_settings_on_tab(SettingsTab::General);
            }
        });
        add("<Control>q", false, |c| c.quit_ui());

        let c = self.clone();
        sc.add_shortcut(Shortcut::new(
            ShortcutTrigger::parse_string("Escape"),
            Some(CallbackAction::new(move |_, _| {
                if c.is_settings_open() {
                    c.close_inline_settings();
                } else if c.search_revealer.reveals_child() {
                    c.close_search_bar();
                } else if !c.selected_ids.borrow().is_empty() {
                    c.selection_model.unselect_all();
                } else if c.details_btn.is_active() {
                    c.details_btn.set_active(false);
                } else {
                    return glib::Propagation::Proceed;
                }
                glib::Propagation::Stop
            })),
        ));
        self.window.add_controller(sc);

        let key_ctrl = EventControllerKey::new();
        key_ctrl.set_propagation_phase(PropagationPhase::Capture);
        let c = self.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let default_mods = mods & gtk4::accelerator_get_default_mod_mask();
            if key == gdk::Key::Menu && default_mods.is_empty()
                || key == gdk::Key::F10 && default_mods == gdk::ModifierType::SHIFT_MASK
            {
                let focused_in_row = GtkWindowExt::focus(&c.window)
                    .is_some_and(|w| is_focus_inside_list_row(&w, &c.list_view));
                return if focused_in_row && c.open_context_menu_for_selection() {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                };
            }
            if key != gdk::Key::space || !default_mods.is_empty() {
                return glib::Propagation::Proceed;
            }
            let focused_in_row = GtkWindowExt::focus(&c.window).is_some_and(|w| {
                !w.is::<gtk4::Editable>()
                    && !w.is::<Button>()
                    && is_focus_inside_list_row(&w, &c.list_view)
            });
            if !focused_in_row {
                return glib::Propagation::Proceed;
            }
            let s = c.selection_summary();
            if s.pausable > 0 {
                c.run_batch_action(true);
                glib::Propagation::Stop
            } else if s.resumable > 0 {
                c.run_batch_action(false);
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.list_view.add_controller(key_ctrl);
    }

    fn quit_ui(&self) {
        if let Some(src) = self.layout_save_source.borrow_mut().take() {
            src.remove();
            let snapshot = *self.layout_prefs.borrow();
            let _ = save_ui_layout(&self.endpoint.config_dir, &snapshot);
        }
        let _ = self.tray_active_tx.borrow_mut().take();
        if let Some(handle) = self.tray_handle.borrow_mut().take() {
            self.rt.spawn(async move {
                handle.shutdown().await;
            });
        }
        let _ = self.hold_guard.borrow_mut().take();
        self.app.quit();
    }

    fn apply_status_style(lbl: &Label, is_error: bool) {
        if is_error {
            lbl.remove_css_class("dim-label");
            lbl.add_css_class("lindm-status-error");
        } else {
            lbl.remove_css_class("lindm-status-error");
            lbl.add_css_class("dim-label");
        }
    }

    fn sync_connection_chrome(&self) {
        let conn = self.footer_conn.get();
        let in_settings = self.is_settings_open();
        self.header_connecting_box
            .set_visible(!in_settings && conn == FooterConnection::Connecting);
        if conn == FooterConnection::Disconnected {
            let text = match self.disconnected_reason.borrow().as_deref() {
                Some(reason) if !reason.is_empty() => format!("Disconnected: {reason}"),
                _ => "Disconnected from LinDM service".to_string(),
            };
            self.conn_error_label.set_text(&text);
            self.conn_revealer.set_reveal_child(true);
        } else {
            self.conn_revealer.set_reveal_child(false);
        }
    }

    fn set_transient_status(&self, msg: &str) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        Self::apply_status_style(&self.toast_label, false);
        self.toast_label.set_text(msg);
        self.toast_revealer.set_reveal_child(!msg.is_empty());
        let gen_ref = self.status_generation.clone();
        let rev_w = self.toast_revealer.downgrade();
        let lbl_w = self.toast_label.downgrade();
        glib::timeout_add_local_once(STATUS_TRANSIENT_TTL, move || {
            if gen_ref.get() == next_gen {
                if let Some(rev) = rev_w.upgrade() {
                    rev.set_reveal_child(false);
                }
                if let Some(lbl) = lbl_w.upgrade() {
                    lbl.set_text("");
                }
            }
        });
    }

    fn set_sticky_status(&self, msg: &str) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        Self::apply_status_style(&self.toast_label, false);
        self.toast_label.set_text(msg);
        self.toast_revealer.set_reveal_child(!msg.is_empty());
    }

    fn set_error_status(&self, msg: &str) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        Self::apply_status_style(&self.toast_label, true);
        self.toast_label.set_text(msg);
        self.toast_revealer.set_reveal_child(!msg.is_empty());
    }

    fn clear_status(&self) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        self.toast_label.set_text("");
        self.toast_revealer.set_reveal_child(false);
    }

    fn set_connection_disconnected(&self, reason: &str) {
        let sanitized = sanitize_disconnect_message(reason);
        *self.disconnected_reason.borrow_mut() = Some(sanitized);
        self.footer_conn.set(FooterConnection::Disconnected);
        self.conn_retry_btn.set_sensitive(true);
        self.sync_connection_chrome();
        self.update_search_and_empty_state();
    }

    fn set_connection_connected(&self) {
        *self.disconnected_reason.borrow_mut() = None;
        self.footer_conn.set(FooterConnection::Ready);
        self.conn_retry_btn.set_sensitive(true);
        self.sync_connection_chrome();
        self.clear_status();
        self.update_search_and_empty_state();
    }

    fn retry_daemon_connection(self: &Rc<Self>) {
        self.conn_retry_btn.set_sensitive(false);
        self.footer_conn.set(FooterConnection::Connecting);
        self.sync_connection_chrome();
        let endpoint = self.endpoint.clone();
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { DaemonClient::connect_or_spawn(endpoint).await },
            move |res| match res {
                Ok(Ok(client)) => {
                    *ctrl.client.borrow_mut() = Some(client);
                    ctrl.set_connection_connected();
                    ctrl.refresh_downloads_async();
                }
                Ok(Err(err)) => {
                    ctrl.set_connection_disconnected(&err.to_string());
                }
                Err(err) => {
                    ctrl.set_connection_disconnected(&err.to_string());
                }
            },
        );
    }

    fn refresh_footer_speed(&self) {
        let (active, speed_bps) = {
            let model = self.model.borrow();
            (model.active_count(), model.aggregate_speed_bps())
        };
        let show = !self.is_settings_open() && (active > 0 || speed_bps > 0);
        if show {
            if speed_bps > 0 {
                let speed_txt = format!("↓ {}", format_speed(speed_bps));
                if self.header_speed_label.text().as_str() != speed_txt {
                    self.header_speed_label.set_text(&speed_txt);
                }
                self.header_speed_label.set_visible(true);
            } else {
                self.header_speed_label.set_visible(false);
            }
            if active > 0 {
                let active_txt = if speed_bps > 0 {
                    format!("· {active} active")
                } else {
                    format!("{active} active")
                };
                if self.header_active_label.text().as_str() != active_txt {
                    self.header_active_label.set_text(&active_txt);
                }
                self.header_active_label.set_visible(true);
            } else {
                self.header_active_label.set_visible(false);
            }
            self.header_throughput_box.set_visible(true);
        } else {
            self.header_speed_label.set_text("");
            self.header_active_label.set_text("");
            self.header_throughput_box.set_visible(false);
        }
    }

    fn refresh_status_counts(&self) {
        self.refresh_footer_speed();
        self.refresh_queue_counts();
    }

    fn focus_search_entry(&self) {
        let entry_w = self.search_entry.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(entry) = entry_w.upgrade() {
                entry.grab_focus();
                entry.select_region(0, -1);
            }
        });
    }

    fn close_search_bar(&self) {
        self.search_entry.set_text("");
        self.search_btn.set_active(false);
        self.search_revealer.set_reveal_child(false);
        self.list_view.grab_focus();
    }

    fn sync_selected_ids_from_selection(&self) {
        let bitset = self.selection_model.selection();
        let mut ids = Vec::with_capacity(bitset.size() as usize);
        if let Some((iter, first)) = BitsetIter::init_first(&bitset) {
            if let Some(so) = self
                .selection_model
                .item(first)
                .and_downcast::<StringObject>()
            {
                ids.push(so.string().to_string());
            }
            for pos in iter {
                if let Some(so) = self
                    .selection_model
                    .item(pos)
                    .and_downcast::<StringObject>()
                {
                    ids.push(so.string().to_string());
                }
            }
        }
        *self.selected_ids.borrow_mut() = ids;
        self.refresh_toolbar_sensitivity();
        self.refresh_status_counts();
        self.refresh_drawer();
    }

    fn select_id_if_visible(&self, id: &str) {
        let n = self.selection_model.n_items();
        for pos in 0..n {
            if let Some(so) = self
                .selection_model
                .item(pos)
                .and_downcast::<StringObject>()
            {
                if so.string() == id {
                    self.selection_model.select_item(pos, true);
                    return;
                }
            }
        }
    }

    fn re_sort_table(&self) {
        self.custom_sorter.changed(SorterChange::Different);
    }

    fn paste_url_from_clipboard(self: &Rc<Self>) {
        let Some(display) = gdk::Display::default() else {
            return;
        };
        let ctrl = self.clone();
        display
            .clipboard()
            .read_text_async(gio::Cancellable::NONE, move |res| {
                if let Ok(Some(text)) = res {
                    if let Some(url) = clipboard_download_url(&text) {
                        ctrl.open_add_url_dialog(Some(url));
                    }
                }
            });
    }

    fn open_selected_path(&self, open_folder: bool) {
        let ids = self.selected_ids.borrow();
        if ids.len() != 1 {
            return;
        }
        let Some(item) = self.model.borrow().get(&ids[0]).map(|v| v.item.clone()) else {
            return;
        };
        if !open_folder && (item.status != PersistedStatus::Completed || item.file_missing) {
            return;
        }
        let path = if open_folder {
            parent_folder(&item.dest_path).to_path_buf()
        } else {
            item.dest_path
        };
        open_path_async(&self.rt, path);
    }

    fn copy_selected_url(&self) {
        let ids = self.selected_ids.borrow();
        if ids.len() != 1 {
            return;
        }
        let Some(url) = self.model.borrow().get(&ids[0]).map(|v| v.item.url.clone()) else {
            return;
        };
        if copy_to_clipboard(&url) {
            self.set_transient_status("URL copied to clipboard");
        }
    }

    fn redownload_selected(self: &Rc<Self>) {
        let item = {
            let ids = self.selected_ids.borrow();
            if ids.len() != 1 {
                return;
            }
            self.model.borrow().get(&ids[0]).map(|v| v.item.clone())
        };
        let Some(item) = item else {
            return;
        };
        let Some(client) = self.client.borrow().clone() else {
            self.set_error_status("Not connected to LinDM.");
            return;
        };
        let req = redownload_request(&item);
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { client.create_download(&req).await },
            move |res| match res {
                Ok(Ok(created)) => {
                    let id = created.id.clone();
                    let started_active = created.status != PersistedStatus::Completed;
                    let completed = ctrl.model.borrow_mut().upsert_item(created);
                    ctrl.rebuild_or_update_table();
                    if let Some(done_item) = completed {
                        ctrl.on_download_completed(&done_item);
                    } else if started_active && ctrl.settings.borrow().general.show_progress_window
                    {
                        ctrl.open_or_focus_progress_window(&id);
                    }
                    ctrl.set_transient_status("Redownload started");
                }
                Ok(Err(err)) => ctrl.set_error_status(&format!("Redownload failed: {err}")),
                Err(err) => ctrl.set_error_status(&format!("Redownload task failed: {err}")),
            },
        );
    }

    fn apply_search_filter(&self) {
        let query = self.search_entry.text().trim().to_lowercase();
        *self.search_query.borrow_mut() = query;
        self.custom_filter.changed(FilterChange::Different);
        self.update_search_and_empty_state();
        self.sync_selected_ids_from_selection();
    }

    fn update_search_and_empty_state(&self) {
        let total = self.model.borrow().len();
        let visible = self.filter_model.n_items() as usize;
        let has_query = !self.search_query.borrow().is_empty();
        let active_filter = self.active_filter.get();

        if has_query {
            self.search_count_label
                .set_text(&format!("{visible} of {total}"));
            self.search_count_label.set_visible(true);
        } else {
            self.search_count_label.set_text("");
            self.search_count_label.set_visible(false);
        }
        if total == 0 {
            if let Some(reason) = self.disconnected_reason.borrow().as_deref() {
                self.empty_icon
                    .set_icon_name(Some("network-offline-symbolic"));
                self.empty_icon.add_css_class("lindm-empty-icon-error");
                self.empty_label.set_text("Cannot reach LinDM service");
                self.empty_subtitle_label.set_text(reason);
                self.empty_subtitle_label.set_visible(!reason.is_empty());
                self.empty_hints_box.set_visible(false);
                self.empty_action_btn.set_visible(false);
                self.empty_clear_btn.set_visible(false);
            } else if !self.model.borrow().is_initialized() {
                self.empty_icon
                    .set_icon_name(Some("folder-download-symbolic"));
                self.empty_icon.remove_css_class("lindm-empty-icon-error");
                self.empty_label.set_text("Connecting to LinDM...");
                self.empty_subtitle_label
                    .set_text("Loading your download list from the background service.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_hints_box.set_visible(false);
                self.empty_action_btn.set_visible(false);
                self.empty_clear_btn.set_visible(false);
            } else if has_query {
                self.empty_icon.set_icon_name(Some("edit-find-symbolic"));
                self.empty_icon.remove_css_class("lindm-empty-icon-error");
                self.empty_label.set_text("No matching downloads");
                self.empty_subtitle_label
                    .set_text("No downloads match your search query.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_hints_box.set_visible(false);
                self.empty_action_btn.set_visible(false);
                self.empty_clear_btn.set_label("Clear Search");
                self.empty_clear_btn.set_visible(true);
            } else {
                self.empty_icon
                    .set_icon_name(Some("folder-download-symbolic"));
                self.empty_icon.remove_css_class("lindm-empty-icon-error");
                self.empty_label.set_text("No downloads yet");
                self.empty_subtitle_label
                    .set_text("Add a link from the sidebar or paste a URL from your clipboard.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_hints_box.set_visible(true);
                self.empty_action_btn.set_visible(true);
                self.empty_clear_btn.set_visible(false);
            }
            self.table_stack.set_visible_child_name("empty");
        } else if visible == 0 {
            self.empty_icon.set_icon_name(Some(if has_query {
                "edit-find-symbolic"
            } else {
                active_filter.icon_name()
            }));
            self.empty_icon.remove_css_class("lindm-empty-icon-error");
            if has_query {
                self.empty_label.set_text("No matching downloads");
                self.empty_subtitle_label
                    .set_text("No downloads match your search query.");
                self.empty_clear_btn.set_label("Clear Search");
            } else {
                self.empty_label.set_text(&format!(
                    "No {} downloads",
                    active_filter.label().to_ascii_lowercase()
                ));
                self.empty_subtitle_label
                    .set_text("Switch back to All Downloads to view your queue.");
                self.empty_clear_btn.set_label("Show All Downloads");
            }
            self.empty_subtitle_label.set_visible(true);
            self.empty_hints_box.set_visible(false);
            self.empty_action_btn.set_visible(false);
            self.empty_clear_btn.set_visible(true);
            self.table_stack.set_visible_child_name("empty");
        } else {
            self.table_stack.set_visible_child_name("list");
        }
        self.refresh_status_counts();
    }

    fn select_all_visible(&self) {
        self.selection_model.select_all();
    }

    fn selection_summary(&self) -> SelectionSummary {
        let ids = self.selected_ids.borrow();
        let model = self.model.borrow();
        let views: Vec<&DownloadView> = ids.iter().filter_map(|id| model.get(id)).collect();
        SelectionSummary::from_views(&views)
    }

    fn start_backend(self: &Rc<Self>) {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<DaemonEvent>();
        let (tray_tx, mut tray_rx) = mpsc::unbounded_channel::<TrayCommand>();

        let ctrl_init = self.clone();
        let endpoint = self.endpoint.clone();
        let rt_init = self.rt.clone();

        let ctrl_tray_init = self.clone();
        let rt_tray = self.rt.clone();
        glib::MainContext::default().spawn_local(async move {
            let tray_online = Arc::clone(&ctrl_tray_init.tray_online);
            let tray_handle = rt_tray
                .spawn(async move { spawn_tray(tray_tx, tray_online).await })
                .await
                .ok()
                .flatten();
            if let Some(handle) = tray_handle.clone() {
                let rx = ctrl_tray_init
                    .tray_active_tx
                    .borrow()
                    .as_ref()
                    .map(watch::Sender::subscribe);
                if let Some(mut rx) = rx {
                    ctrl_tray_init.rt.spawn(async move {
                        let initial = *rx.borrow_and_update();
                        if initial > 0 {
                            handle
                                .update(move |tray: &mut LindmTray| {
                                    tray.set_active_downloads(initial);
                                })
                                .await;
                        }
                        while rx.changed().await.is_ok() {
                            let active = *rx.borrow_and_update();
                            handle
                                .update(move |tray: &mut LindmTray| {
                                    tray.set_active_downloads(active);
                                })
                                .await;
                        }
                    });
                }
            }
            *ctrl_tray_init.tray_handle.borrow_mut() = tray_handle;
        });

        glib::MainContext::default().spawn_local(async move {
            let connect_endpoint = endpoint.clone();
            let connect_res = rt_init
                .spawn(async move { DaemonClient::connect_or_spawn(connect_endpoint).await })
                .await;

            let initial_client = match connect_res {
                Ok(Ok(client)) => {
                    *ctrl_init.client.borrow_mut() = Some(client.clone());
                    Some(client)
                }
                Ok(Err(err)) => {
                    ctrl_init.set_connection_disconnected(&err.to_string());
                    None
                }
                Err(err) => {
                    ctrl_init.set_connection_disconnected(&err.to_string());
                    None
                }
            };

            ctrl_init.rt.spawn(async move {
                DaemonClient::run_events_loop_from_endpoint(
                    endpoint,
                    initial_client,
                    true,
                    event_tx,
                )
                .await;
            });
        });

        let ctrl_events = self.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Some(ev) = event_rx.recv().await {
                ctrl_events.handle_daemon_event(ev);
            }
        });

        let ctrl_tray = self.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Some(cmd) = tray_rx.recv().await {
                ctrl_tray.handle_tray_command(cmd);
            }
        });
    }

    fn active_modal_window(&self) -> Option<Window> {
        self.delete_dialog
            .borrow()
            .clone()
            .or_else(|| self.properties_dialog.borrow().clone())
            .or_else(|| self.add_url_dialog.borrow().clone())
    }

    fn handle_tray_command(self: &Rc<Self>, cmd: TrayCommand) {
        match cmd {
            TrayCommand::ToggleWindow => {
                let is_minimized = self
                    .window
                    .surface()
                    .and_downcast::<gdk::Toplevel>()
                    .is_some_and(|tl| tl.state().contains(gdk::ToplevelState::MINIMIZED));
                if let Some(modal) = self.active_modal_window() {
                    bring_window_to_front(&self.window);
                    bring_window_to_front(&modal);
                } else if self.window.is_visible() && !is_minimized {
                    self.window.set_visible(false);
                } else {
                    bring_window_to_front(&self.window);
                }
            }
            TrayCommand::ShowAddUrl => {
                bring_window_to_front(&self.window);
                if let Some(modal) = self.active_modal_window() {
                    bring_window_to_front(&modal);
                } else {
                    self.open_add_url_dialog(None);
                    if let Some(modal) = self.active_modal_window() {
                        bring_window_to_front(&modal);
                    }
                }
            }
            TrayCommand::ShowSettings => {
                bring_window_to_front(&self.window);
                if let Some(modal) = self.active_modal_window() {
                    bring_window_to_front(&modal);
                } else {
                    self.open_settings_on_tab(SettingsTab::General);
                }
            }
            TrayCommand::PauseAll => self.run_all_action(true),
            TrayCommand::ResumeAll => self.run_all_action(false),
            TrayCommand::QuitUi => self.quit_ui(),
        }
    }

    fn handle_daemon_event(self: &Rc<Self>, ev: DaemonEvent) {
        match ev {
            DaemonEvent::Connected => {
                self.set_connection_connected();
            }
            DaemonEvent::ClientUpdated(client) => {
                *self.client.borrow_mut() = Some(client);
                self.update_search_and_empty_state();
            }
            DaemonEvent::Disconnected(reason) => {
                *self.client.borrow_mut() = None;
                self.set_connection_disconnected(&reason);
            }
            DaemonEvent::DownloadsLoaded(items) => {
                let (was_initialized, prev_ids): (bool, HashSet<String>) = {
                    let model = self.model.borrow();
                    (
                        model.is_initialized(),
                        model.iter().map(|v| v.item.id.clone()).collect(),
                    )
                };
                let newly_started = detect_newly_started_ids(was_initialized, &prev_ids, &items);
                let newly_completed = self.model.borrow_mut().sync_downloads(items);
                self.rebuild_or_update_table();
                self.sync_all_progress_windows();
                if self.settings.borrow().general.show_progress_window {
                    for id in newly_started {
                        self.open_or_focus_progress_window(&id);
                    }
                }
                for completed in newly_completed {
                    self.on_download_completed(&completed);
                }
            }
            DaemonEvent::Progress(frame) => {
                let (prev_state, needs_refresh, newly_completed, next_state) = {
                    let mut model = self.model.borrow_mut();
                    let prev = model
                        .get(&frame.download_id)
                        .map(|v| (v.item.status, v.verifying));
                    let (needs_refresh, newly_completed) = model.apply_progress(&frame);
                    let next = model
                        .get(&frame.download_id)
                        .map(|v| (v.item.status, v.verifying));
                    (prev, needs_refresh, newly_completed, next)
                };
                if frame.status == "cancelled" {
                    self.close_progress_window(&frame.download_id);
                    self.remove_row_widget(&frame.download_id);
                } else if needs_refresh {
                    self.refresh_downloads_async();
                } else {
                    self.update_single_row(&frame.download_id, prev_state != next_state);
                    self.update_progress_window(&frame.download_id);
                }
                if let Some(completed) = newly_completed {
                    self.on_download_completed(&completed);
                }
                if frame.status == "cancelled" || prev_state != next_state {
                    self.sync_tray_badge();
                }
            }
            DaemonEvent::SettingsLoaded(settings) => {
                let should_check =
                    !self.startup_update_checked.get() && settings.general.check_updates_on_startup;
                *self.settings.borrow_mut() = settings;
                if should_check {
                    self.startup_update_checked.set(true);
                    self.run_startup_update_check();
                }
            }
            DaemonEvent::PairingRequested(req) => {
                self.show_pairing_request(req);
            }
            DaemonEvent::Shutdown => {
                self.quit_ui();
            }
        }
    }

    fn show_pairing_request(self: &Rc<Self>, req: PairingRequest) {
        let now = Instant::now();
        let immediate = self.pairing_queue.borrow_mut().enqueue(req, now);
        if let Some(active_req) = immediate {
            bring_window_to_front(&self.window);
            self.present_pairing_banner(active_req, PAIRING_BANNER_TTL);
        }
    }

    fn cancel_pairing_timers(&self) {
        if let Some(id) = self.pairing_delay_source.borrow_mut().take() {
            id.remove();
        }
        if let Some(id) = self.pairing_expiry_source.borrow_mut().take() {
            id.remove();
        }
    }

    fn present_pairing_banner(self: &Rc<Self>, req: PairingRequest, ttl: Duration) {
        self.cancel_pairing_timers();
        self.pair_label.set_text(&format_pairing_banner_label(&req));
        self.pair_code_label.set_text(&req.code);
        self.pair_approve_btn.set_sensitive(false);
        self.pair_deny_btn.set_sensitive(true);
        self.pair_revealer.set_reveal_child(true);
        self.set_sticky_status(&if req.origin.is_empty() {
            format!(
                "Connection requested by {} (code {})",
                req.client_name, req.code
            )
        } else {
            format!(
                "Connection requested by {} ({}, code {})",
                req.client_name, req.origin, req.code
            )
        });

        let ctrl_delay = self.clone();
        let expected_id = req.request_id.clone();
        let delay_id = glib::timeout_add_local_once(PAIRING_APPROVE_DELAY, move || {
            *ctrl_delay.pairing_delay_source.borrow_mut() = None;
            if !ctrl_delay.pairing_in_flight.get()
                && ctrl_delay.pairing_queue.borrow().active_id() == Some(expected_id.as_str())
            {
                ctrl_delay.pair_approve_btn.set_sensitive(true);
            }
        });
        *self.pairing_delay_source.borrow_mut() = Some(delay_id);

        let ctrl_exp = self.clone();
        let exp_req_id = req.request_id;
        let expiry_id = glib::timeout_add_local_once(ttl, move || {
            *ctrl_exp.pairing_expiry_source.borrow_mut() = None;
            if ctrl_exp.pairing_in_flight.get() {
                return;
            }
            let next = ctrl_exp.pairing_queue.borrow_mut().expire_active_and_next(
                &exp_req_id,
                Instant::now(),
                PAIRING_BANNER_TTL,
            );
            if let Some(next_opt) = next {
                ctrl_exp.cancel_pairing_timers();
                if let Some((next_req, remaining)) = next_opt {
                    ctrl_exp.present_pairing_banner(next_req, remaining);
                } else {
                    ctrl_exp.pair_revealer.set_reveal_child(false);
                    ctrl_exp.set_transient_status("Connection request expired");
                }
            }
        });
        *self.pairing_expiry_source.borrow_mut() = Some(expiry_id);
    }

    fn advance_pairing_queue(self: &Rc<Self>) {
        self.cancel_pairing_timers();
        let next = self
            .pairing_queue
            .borrow_mut()
            .finish_active_and_next(Instant::now(), PAIRING_BANNER_TTL);
        if let Some((next_req, remaining)) = next {
            self.present_pairing_banner(next_req, remaining);
        } else {
            self.pair_revealer.set_reveal_child(false);
        }
    }

    fn respond_to_pairing(self: &Rc<Self>, approve: bool) {
        if self.pairing_in_flight.get() {
            return;
        }
        let Some(request_id) = self
            .pairing_queue
            .borrow()
            .active_id()
            .map(ToOwned::to_owned)
        else {
            self.pair_revealer.set_reveal_child(false);
            return;
        };
        let Some(client) = self.client.borrow().clone() else {
            self.advance_pairing_queue();
            return;
        };

        self.pairing_in_flight.set(true);
        self.cancel_pairing_timers();
        self.pair_approve_btn.set_sensitive(false);
        self.pair_deny_btn.set_sensitive(false);

        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move {
                if approve {
                    client.approve_pairing(&request_id).await
                } else {
                    client.deny_pairing(&request_id).await
                }
            },
            move |res| {
                ctrl.pairing_in_flight.set(false);
                match res {
                    Ok(Ok(())) => {
                        ctrl.set_transient_status(if approve {
                            "Browser extension connected"
                        } else {
                            "Connection request denied"
                        });
                    }
                    Ok(Err(err)) => {
                        ctrl.set_error_status(&format!("Connection update failed: {err}"));
                    }
                    Err(err) => {
                        ctrl.set_error_status(&format!("Connection update failed: {err}"));
                    }
                }
                ctrl.advance_pairing_queue();
            },
        );
    }

    fn refresh_downloads_async(self: &Rc<Self>) {
        if self.refresh_in_flight.get() {
            self.refresh_pending.set(true);
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        self.refresh_in_flight.set(true);
        self.refresh_pending.set(false);
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { client.list_downloads().await },
            move |res| {
                ctrl.refresh_in_flight.set(false);
                match res {
                    Ok(Ok(items)) => {
                        ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(items));
                    }
                    Ok(Err(err)) => {
                        ctrl.set_error_status(&format!("Failed to refresh downloads: {err}"));
                    }
                    Err(err) => {
                        ctrl.set_error_status(&format!("Refresh task failed: {err}"));
                    }
                }
                if ctrl.refresh_pending.replace(false) {
                    ctrl.refresh_downloads_async();
                }
            },
        );
    }

    fn rebuild_or_update_table(&self) {
        let model_ids: HashSet<String> = self
            .model
            .borrow()
            .iter()
            .map(|v| v.item.id.clone())
            .collect();

        let n_items = self.list_store.n_items();
        let mut existing_ids = HashSet::with_capacity(n_items as usize);
        let mut remove_runs: Vec<(u32, u32)> = Vec::new();
        for pos in 0..n_items {
            if let Some(so) = self.list_store.item(pos).and_downcast::<StringObject>() {
                let id = so.string();
                if !model_ids.contains(id.as_str()) {
                    if let Some((_, len)) = remove_runs
                        .last_mut()
                        .filter(|(start, len)| *start + *len == pos)
                    {
                        *len += 1;
                    } else {
                        remove_runs.push((pos, 1));
                    }
                } else {
                    existing_ids.insert(id.to_string());
                }
            }
        }
        let mut structure_changed = !remove_runs.is_empty();
        let to_append: Vec<StringObject> = self
            .model
            .borrow()
            .iter()
            .filter(|v| !existing_ids.contains(&v.item.id))
            .map(|v| StringObject::new(&v.item.id))
            .collect();
        if remove_runs.len() > 16 {
            let mut replacement = Vec::with_capacity(existing_ids.len() + to_append.len());
            for pos in 0..n_items {
                if let Some(so) = self.list_store.item(pos).and_downcast::<StringObject>() {
                    if model_ids.contains(so.string().as_str()) {
                        replacement.push(so);
                    }
                }
            }
            replacement.extend(to_append);
            self.list_store.splice(0, n_items, &replacement);
        } else {
            for (start, len) in remove_runs.into_iter().rev() {
                self.list_store.splice(start, len, &[] as &[StringObject]);
            }
            if !to_append.is_empty() {
                structure_changed = true;
                self.list_store.extend_from_slice(&to_append);
            }
        }

        {
            let model = self.model.borrow();
            let bound = self.bound_rows.borrow();
            for (id, row) in bound.iter() {
                if let Some(view) = model.get(id) {
                    row.apply_view(view);
                }
            }
        }

        if structure_changed
            || !self.search_query.borrow().is_empty()
            || self.active_filter.get() != QueueFilter::All
        {
            self.custom_filter.changed(FilterChange::Different);
        }
        self.re_sort_table();
        self.update_search_and_empty_state();
        self.sync_selected_ids_from_selection();
        self.sync_tray_badge();
    }

    fn update_single_row(&self, id: &str, status_changed: bool) {
        {
            let model = self.model.borrow();
            let Some(view) = model.get(id) else {
                return;
            };
            if let Some(row) = self.bound_rows.borrow().get(id) {
                if status_changed {
                    row.apply_view(view);
                } else {
                    row.apply_progress_view(view);
                }
            }
        }

        if status_changed {
            if self.active_filter.get() != QueueFilter::All {
                self.custom_filter.changed(FilterChange::Different);
            }
            self.re_sort_table();
            self.refresh_toolbar_sensitivity();
            self.refresh_status_counts();
        } else {
            self.refresh_footer_speed();
        }
        if self.selected_ids.borrow().iter().any(|s| s == id) {
            self.refresh_drawer();
        }
    }

    fn remove_row_widget(&self, id: &str) {
        for pos in 0..self.list_store.n_items() {
            if let Some(so) = self.list_store.item(pos).and_downcast::<StringObject>() {
                if so.string() == id {
                    self.list_store.remove(pos);
                    break;
                }
            }
        }
        self.bound_rows.borrow_mut().remove(id);
        self.update_search_and_empty_state();
        self.sync_selected_ids_from_selection();
        self.sync_tray_badge();
    }

    fn refresh_toolbar_sensitivity(&self) {
        let s = self.selection_summary();
        let has_sel = s.total > 0;
        self.selection_actions_box.set_visible(has_sel);
        let pause_txt = count_label("Pause", s.pausable, s.total);
        let resume_txt = count_label("Resume", s.resumable, s.total);
        let delete_txt = count_label("Delete", s.total, s.total);
        self.pause_btn_label.set_text(&pause_txt);
        self.resume_btn_label.set_text(&resume_txt);
        self.delete_btn_label.set_text(&delete_txt);
        self.pause_btn
            .update_property(&[gtk4::accessible::Property::Label(&pause_txt)]);
        self.resume_btn
            .update_property(&[gtk4::accessible::Property::Label(&resume_txt)]);
        self.delete_btn
            .update_property(&[gtk4::accessible::Property::Label(&delete_txt)]);
        self.pause_btn.set_sensitive(s.pausable > 0);
        self.pause_btn.set_visible(s.pausable > 0);
        self.resume_btn.set_sensitive(s.resumable > 0);
        self.resume_btn.set_visible(s.resumable > 0);
        self.delete_btn.set_sensitive(has_sel);
    }

    fn refresh_drawer(&self) {
        if !self.drawer_revealer.reveals_child() {
            return;
        }

        let ids = self.selected_ids.borrow();
        if ids.len() > 1 {
            self.drawer_title.set_text("Connection Segments");
            self.drawer_subtitle.set_text(&format!(
                "{} downloads selected. Select a single download to inspect segments.",
                ids.len()
            ));
            self.clear_segment_rows();
            return;
        }
        let selected_id = ids.first().cloned();
        drop(ids);

        let model = self.model.borrow();
        let Some(view) = selected_id.as_deref().and_then(|id| model.get(id)) else {
            drop(model);
            self.drawer_title.set_text("Connection Segments");
            self.drawer_subtitle
                .set_text("Select a download to see active connections.");
            self.clear_segment_rows();
            return;
        };

        let seg_count = view.item.segments.len();
        self.drawer_title.set_text(&format!(
            "{} ({} segment{})",
            view.item.filename,
            seg_count,
            if seg_count == 1 { "" } else { "s" }
        ));
        let subtitle = match (view.item.status, view.item.last_error.as_deref()) {
            (PersistedStatus::Failed, Some(err)) => format!("Error: {err}"),
            _ => format!("{}  ->  {}", view.item.url, view.item.dest_path.display()),
        };
        self.drawer_subtitle.set_text(&subtitle);

        let mut rows = self.segment_rows.borrow_mut();
        while rows.len() > seg_count {
            if let Some(extra) = rows.pop() {
                self.segment_box.remove(&extra.container);
            }
        }
        while rows.len() < seg_count {
            let seg_row = create_segment_row();
            self.segment_box.append(&seg_row.container);
            rows.push(seg_row);
        }

        for (widget, seg) in rows.iter().zip(view.item.segments.iter()) {
            apply_segment_to_row(widget, seg);
        }
    }

    fn clear_segment_rows(&self) {
        let mut rows = self.segment_rows.borrow_mut();
        for seg_row in rows.drain(..) {
            self.segment_box.remove(&seg_row.container);
        }
    }

    fn sync_tray_badge(&self) {
        let active = self.model.borrow().active_count();
        if let Some(tx) = self.tray_active_tx.borrow().as_ref() {
            tx.send_if_modified(|current| {
                if *current == active {
                    false
                } else {
                    *current = active;
                    true
                }
            });
        }
    }

    fn open_add_url_dialog(self: &Rc<Self>, initial_url: Option<String>) {
        if let Some(existing) = self.add_url_dialog.borrow().as_ref() {
            existing.present();
            return;
        }
        let dialog = Window::builder()
            .title("Add Download URL")
            .transient_for(&self.window)
            .modal(true)
            .default_width(500)
            .resizable(false)
            .build();
        attach_dark_class_sync(&dialog);

        let root = GtkBox::new(Orientation::Vertical, 12);
        set_margins(&root, 18);

        let header_box = GtkBox::new(Orientation::Vertical, 2);
        let title_lbl = Label::new(Some("Add Download URL"));
        title_lbl.set_halign(Align::Start);
        title_lbl.add_css_class("lindm-prop-title");
        let subtitle_lbl = Label::new(Some("Start a direct HTTP or HTTPS download."));
        subtitle_lbl.set_halign(Align::Start);
        subtitle_lbl.add_css_class("dim-label");
        subtitle_lbl.add_css_class("lindm-pref-desc");
        header_box.append(&title_lbl);
        header_box.append(&subtitle_lbl);
        root.append(&header_box);

        let url_section = GtkBox::new(Orientation::Vertical, 6);
        let url_lbl = Label::new(Some("URL"));
        url_lbl.set_halign(Align::Start);
        url_lbl.add_css_class("lindm-kv-key");
        let url_entry = Entry::builder()
            .placeholder_text("https://example.com/file.iso")
            .hexpand(true)
            .build();
        if let Some(url) = initial_url {
            url_entry.set_text(&url);
        }
        url_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            url_lbl.upcast_ref()
        ])]);
        url_section.append(&url_lbl);
        url_section.append(&url_entry);
        root.append(&url_section);

        let options_section = GtkBox::new(Orientation::Vertical, 6);
        let options_heading = Label::new(Some("Optional details"));
        options_heading.set_halign(Align::Start);
        options_heading.add_css_class("lindm-section-heading");
        options_section.append(&options_heading);

        let options_card = GtkBox::new(Orientation::Vertical, 0);
        options_card.add_css_class("lindm-dialog-callout");
        let grid = Grid::new();
        grid.set_row_spacing(10);
        grid.set_column_spacing(12);

        let filename_entry = Entry::builder()
            .placeholder_text("Optional filename override")
            .hexpand(true)
            .build();
        let referer_entry = Entry::builder()
            .placeholder_text("Optional HTTP Referer")
            .hexpand(true)
            .build();
        let checksum_entry = Entry::builder()
            .placeholder_text("Optional sha256:... or sha512:...")
            .hexpand(true)
            .build();

        let file_lbl = Label::new(Some("Save as"));
        file_lbl.set_halign(Align::Start);
        file_lbl.add_css_class("dim-label");
        filename_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            file_lbl.upcast_ref()
        ])]);
        let ref_lbl = Label::new(Some("Referer"));
        ref_lbl.set_halign(Align::Start);
        ref_lbl.add_css_class("dim-label");
        referer_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            ref_lbl.upcast_ref()
        ])]);
        let checksum_lbl = Label::new(Some("Checksum"));
        checksum_lbl.set_halign(Align::Start);
        checksum_lbl.add_css_class("dim-label");
        checksum_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            checksum_lbl.upcast_ref()
        ])]);

        grid.attach(&file_lbl, 0, 0, 1, 1);
        grid.attach(&filename_entry, 1, 0, 1, 1);
        grid.attach(&ref_lbl, 0, 1, 1, 1);
        grid.attach(&referer_entry, 1, 1, 1, 1);
        grid.attach(&checksum_lbl, 0, 2, 1, 1);
        grid.attach(&checksum_entry, 1, 2, 1, 1);
        options_card.append(&grid);
        options_section.append(&options_card);
        root.append(&options_section);

        let err_label = Label::new(None);
        err_label.set_halign(Align::Start);
        err_label.set_wrap(true);
        err_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        err_label.set_max_width_chars(52);
        err_label.add_css_class("lindm-status-error");
        err_label.set_visible(false);
        root.append(&err_label);

        root.append(&Separator::new(Orientation::Horizontal));

        let buttons = GtkBox::new(Orientation::Horizontal, 8);
        buttons.set_halign(Align::End);
        let cancel_btn = Button::with_label("Cancel");
        let start_btn = Button::with_label("Download");
        start_btn.add_css_class("suggested-action");
        start_btn.add_css_class("lindm-primary-btn");
        buttons.append(&cancel_btn);
        buttons.append(&start_btn);
        root.append(&buttons);

        dialog.set_child(Some(&root));

        let dlg_cancel = dialog.downgrade();
        cancel_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_cancel.upgrade() {
                d.close();
            }
        });

        let ctrl = self.clone();
        let dlg_submit = dialog.downgrade();
        let url_submit = url_entry.downgrade();
        let filename_submit = filename_entry.downgrade();
        let referer_submit = referer_entry.downgrade();
        let checksum_submit = checksum_entry.downgrade();
        let err_submit = err_label.downgrade();
        let start_submit = start_btn.downgrade();
        let submit_action = Rc::new(move || {
            let (Some(url_w), Some(file_w), Some(ref_w), Some(chk_w), Some(err_w), Some(btn_w)) = (
                url_submit.upgrade(),
                filename_submit.upgrade(),
                referer_submit.upgrade(),
                checksum_submit.upgrade(),
                err_submit.upgrade(),
                start_submit.upgrade(),
            ) else {
                return;
            };
            if !btn_w.is_sensitive() {
                return;
            }
            let raw_url = url_w.text().trim().to_string();
            if let Err(err) = validate_download_url(&raw_url) {
                err_w.remove_css_class("dim-label");
                err_w.add_css_class("lindm-status-error");
                err_w.set_text(&err.to_string());
                err_w.set_visible(true);
                return;
            }
            let Some(client) = ctrl.client.borrow().clone() else {
                err_w.remove_css_class("dim-label");
                err_w.add_css_class("lindm-status-error");
                err_w.set_text("Not connected to LinDM yet.");
                err_w.set_visible(true);
                return;
            };

            let filename = non_empty_trimmed(&file_w.text());
            let referer = non_empty_trimmed(&ref_w.text());
            let checksum = non_empty_trimmed(&chk_w.text());
            let req = CreateDownloadRequest {
                url: raw_url,
                filename,
                referer,
                checksum,
                ..Default::default()
            };

            btn_w.set_sensitive(false);
            err_w.remove_css_class("lindm-status-error");
            err_w.add_css_class("dim-label");
            err_w.set_text("Starting download...");
            err_w.set_visible(true);

            let ctrl_done = ctrl.clone();
            let dlg_done = dlg_submit.clone();
            let err_done = err_submit.clone();
            let btn_done = start_submit.clone();

            spawn_rt_local(
                &ctrl.rt,
                async move { client.create_download(&req).await },
                move |res| match res {
                    Ok(Ok(item)) => {
                        let id = item.id.clone();
                        let started_active = item.status != PersistedStatus::Completed;
                        let completed = ctrl_done.model.borrow_mut().upsert_item(item);
                        ctrl_done.rebuild_or_update_table();
                        ctrl_done.select_id_if_visible(&id);
                        if let Some(done_item) = completed {
                            ctrl_done.on_download_completed(&done_item);
                        } else if started_active
                            && ctrl_done.settings.borrow().general.show_progress_window
                        {
                            ctrl_done.open_or_focus_progress_window(&id);
                        }
                        ctrl_done.set_transient_status("Download started");
                        if let Some(d) = dlg_done.upgrade() {
                            d.close();
                        }
                    }
                    Ok(Err(err)) => {
                        if let Some(lbl) = err_done.upgrade() {
                            lbl.remove_css_class("dim-label");
                            lbl.add_css_class("lindm-status-error");
                            lbl.set_text(&err.to_string());
                            lbl.set_visible(true);
                        }
                        if let Some(btn) = btn_done.upgrade() {
                            btn.set_sensitive(true);
                        }
                    }
                    Err(err) => {
                        if let Some(lbl) = err_done.upgrade() {
                            lbl.remove_css_class("dim-label");
                            lbl.add_css_class("lindm-status-error");
                            lbl.set_text(&format!("Request failed: {err}"));
                            lbl.set_visible(true);
                        }
                        if let Some(btn) = btn_done.upgrade() {
                            btn.set_sensitive(true);
                        }
                    }
                },
            );
        });

        for entry in [&url_entry, &filename_entry, &referer_entry, &checksum_entry] {
            let submit_enter = submit_action.clone();
            entry.connect_activate(move |_| submit_enter());
        }
        let submit_btn = submit_action;
        start_btn.connect_clicked(move |_| submit_btn());
        let ctrl_close = self.clone();
        dialog.connect_close_request(move |_| {
            *ctrl_close.add_url_dialog.borrow_mut() = None;
            glib::Propagation::Proceed
        });
        *self.add_url_dialog.borrow_mut() = Some(dialog.clone());
        attach_escape_close(&dialog);
        dialog.present();
        url_entry.grab_focus();
    }

    fn open_delete_confirm_dialog(self: &Rc<Self>, initial_mode: RemoveMode) {
        if let Some(existing) = self.delete_dialog.borrow().as_ref() {
            existing.present();
            return;
        }
        let (ids, completed_ids, single_item, summary) = {
            let selected = self.selected_ids.borrow();
            let model = self.model.borrow();
            let views: Vec<&DownloadView> =
                selected.iter().filter_map(|id| model.get(id)).collect();
            if views.is_empty() {
                return;
            }
            let summary = SelectionSummary::from_views(&views);
            let completed_ids = snapshot_completed_ids(&views);
            let single_item = (views.len() == 1).then(|| {
                let v = views[0];
                let status_sub = format_remove_single_subtitle(v);
                (v.item.filename.clone(), status_sub)
            });
            (
                views.iter().map(|v| v.item.id.clone()).collect::<Vec<_>>(),
                completed_ids,
                single_item,
                summary,
            )
        };

        let can_delete_disk = summary.completed_present > 0;
        let has_incomplete = summary.pausable > 0 || summary.resumable > 0;
        let effective_mode = if can_delete_disk {
            initial_mode
        } else {
            RemoveMode::RemoveFromList
        };

        let total = summary.total;
        let completed_present = summary.completed_present;
        let completed_total = summary.completed;
        let title_for_mode = move |mode: RemoveMode| -> String {
            match (mode, total == 1) {
                (RemoveMode::RemoveFromList, true) => "Remove Download".to_string(),
                (RemoveMode::RemoveFromList, false) => format!("Remove {total} Downloads"),
                (RemoveMode::DeleteFileKeepHistory, true) => "Delete File".to_string(),
                (RemoveMode::DeleteFileKeepHistory, false) => {
                    if completed_present == 1 {
                        "Delete File".to_string()
                    } else {
                        format!("Delete {completed_present} Files")
                    }
                }
                (RemoveMode::RemoveAndDeleteFile, true) => "Remove and Delete File".to_string(),
                (RemoveMode::RemoveAndDeleteFile, false) => {
                    format!("Remove and Delete {total} Downloads")
                }
            }
        };

        let initial_title = title_for_mode(effective_mode);
        let dialog = Window::builder()
            .title(&initial_title)
            .transient_for(&self.window)
            .modal(true)
            .default_width(440)
            .resizable(false)
            .build();
        attach_dark_class_sync(&dialog);

        let root = GtkBox::new(Orientation::Vertical, 14);
        set_margins(&root, 20);

        let heading = Label::builder()
            .label(&initial_title)
            .halign(Align::Start)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .max_width_chars(44)
            .build();
        heading.add_css_class("lindm-prop-title");
        root.append(&heading);

        // Target identity callout box
        let callout = GtkBox::new(Orientation::Horizontal, 10);
        callout.add_css_class("lindm-dialog-callout");
        callout.set_valign(Align::Center);
        if let Some((name, status_sub)) = single_item {
            let icon_box = GtkBox::new(Orientation::Horizontal, 0);
            icon_box.add_css_class("lindm-file-icon-box");
            icon_box.set_size_request(28, 28);
            icon_box.set_valign(Align::Center);
            let icon = Image::from_icon_name(icon_name_for_filename(&name));
            icon.set_pixel_size(16);
            icon.set_halign(Align::Center);
            icon.set_valign(Align::Center);
            icon.set_size_request(28, 28);
            icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
            icon_box.append(&icon);
            callout.append(&icon_box);

            let text_col = GtkBox::new(Orientation::Vertical, 2);
            text_col.set_hexpand(true);
            let display = middle_truncate_chars(&name, 52);
            let name_lbl = Label::builder()
                .label(&display)
                .halign(Align::Start)
                .ellipsize(gtk4::pango::EllipsizeMode::Middle)
                .max_width_chars(42)
                .build();
            name_lbl.add_css_class("lindm-filename-label");
            if display != name {
                name_lbl.set_tooltip_text(Some(&name));
            }
            let sub_lbl = Label::builder()
                .label(&status_sub)
                .halign(Align::Start)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .build();
            sub_lbl.add_css_class("dim-label");
            sub_lbl.add_css_class("lindm-row-meta");
            sub_lbl.add_css_class("lindm-numeric");
            text_col.append(&name_lbl);
            text_col.append(&sub_lbl);
            callout.append(&text_col);
        } else {
            let text_col = GtkBox::new(Orientation::Vertical, 2);
            text_col.set_hexpand(true);
            let count_lbl = Label::builder()
                .label(format!("{total} selected downloads"))
                .halign(Align::Start)
                .build();
            count_lbl.add_css_class("lindm-filename-label");
            let parts: Vec<String> = [
                (summary.pausable, "active/queued"),
                (summary.resumable, "paused/failed"),
                (summary.completed, "completed"),
            ]
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, label)| format!("{n} {label}"))
            .collect();
            let detail_lbl = Label::builder()
                .label(parts.join(" · "))
                .halign(Align::Start)
                .build();
            detail_lbl.add_css_class("dim-label");
            detail_lbl.add_css_class("lindm-row-meta");
            detail_lbl.add_css_class("lindm-numeric");
            text_col.append(&count_lbl);
            text_col.append(&detail_lbl);
            callout.append(&text_col);
        }
        root.append(&callout);

        let selected_mode = Rc::new(Cell::new(effective_mode));
        let rb_remove_list = CheckButton::with_label(RemoveMode::RemoveFromList.option_label());
        let rb_delete_file_only =
            CheckButton::with_label(RemoveMode::DeleteFileKeepHistory.option_label());
        let rb_remove_and_delete =
            CheckButton::with_label(RemoveMode::RemoveAndDeleteFile.option_label());
        rb_delete_file_only.set_group(Some(&rb_remove_list));
        rb_remove_and_delete.set_group(Some(&rb_remove_list));
        match effective_mode {
            RemoveMode::RemoveFromList => rb_remove_list.set_active(true),
            RemoveMode::DeleteFileKeepHistory => rb_delete_file_only.set_active(true),
            RemoveMode::RemoveAndDeleteFile => rb_remove_and_delete.set_active(true),
        }
        if can_delete_disk {
            let group = GtkBox::new(Orientation::Vertical, 0);
            group.add_css_class("lindm-pref-group");
            group.set_overflow(gtk4::Overflow::Hidden);
            for (idx, rb) in [&rb_remove_list, &rb_delete_file_only, &rb_remove_and_delete]
                .into_iter()
                .enumerate()
            {
                if idx > 0 {
                    let sep = Separator::new(Orientation::Horizontal);
                    sep.add_css_class("lindm-pref-sep");
                    group.append(&sep);
                }
                let row = GtkBox::new(Orientation::Horizontal, 0);
                row.add_css_class("lindm-radio-row");
                rb.set_hexpand(true);
                row.append(rb);
                group.append(&row);
            }
            root.append(&group);
        }

        let consequence_for_mode = move |mode: RemoveMode| -> (String, bool) {
            remove_consequence_copy(
                mode,
                total,
                completed_total,
                completed_present,
                has_incomplete,
            )
        };
        let apply_confirm_style = move |btn: &Button, mode: RemoveMode| {
            let is_destructive = mode != RemoveMode::RemoveFromList || has_incomplete;
            if is_destructive {
                btn.remove_css_class("suggested-action");
                btn.remove_css_class("lindm-primary-btn");
                btn.add_css_class("destructive-action");
            } else {
                btn.remove_css_class("destructive-action");
                btn.add_css_class("suggested-action");
                btn.add_css_class("lindm-primary-btn");
            }
        };

        let (initial_copy, initial_danger) = consequence_for_mode(effective_mode);
        let notice_box = GtkBox::new(Orientation::Horizontal, 8);
        notice_box.add_css_class("lindm-dialog-notice");
        if initial_danger {
            notice_box.add_css_class("lindm-dialog-notice-danger");
        }
        let warn_lbl = Label::builder()
            .label(&initial_copy)
            .halign(Align::Start)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .max_width_chars(46)
            .build();
        warn_lbl.set_hexpand(true);
        notice_box.append(&warn_lbl);
        root.append(&notice_box);

        let buttons = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .halign(Align::End)
            .build();
        buttons.set_margin_top(4);
        let cancel_btn = Button::with_label("Cancel");
        let confirm_btn = Button::with_label(effective_mode.confirm_label());
        apply_confirm_style(&confirm_btn, effective_mode);
        buttons.append(&cancel_btn);
        buttons.append(&confirm_btn);
        root.append(&buttons);
        dialog.set_child(Some(&root));

        let wire_mode = |rb: &CheckButton, mode: RemoveMode| {
            let mode_cell = selected_mode.clone();
            let warn = warn_lbl.downgrade();
            let notice = notice_box.downgrade();
            let confirm = confirm_btn.downgrade();
            let heading_w = heading.downgrade();
            let dlg_title = dialog.downgrade();
            rb.connect_toggled(move |btn| {
                if btn.is_active() {
                    mode_cell.set(mode);
                    let (txt, danger) = consequence_for_mode(mode);
                    if let Some(w) = warn.upgrade() {
                        w.set_text(&txt);
                    }
                    if let Some(n) = notice.upgrade() {
                        if danger {
                            n.add_css_class("lindm-dialog-notice-danger");
                        } else {
                            n.remove_css_class("lindm-dialog-notice-danger");
                        }
                    }
                    if let Some(c) = confirm.upgrade() {
                        c.set_label(mode.confirm_label());
                        apply_confirm_style(&c, mode);
                    }
                    let next_title = title_for_mode(mode);
                    if let Some(h) = heading_w.upgrade() {
                        h.set_text(&next_title);
                    }
                    if let Some(d) = dlg_title.upgrade() {
                        d.set_title(Some(&next_title));
                    }
                }
            });
        };
        wire_mode(&rb_remove_list, RemoveMode::RemoveFromList);
        wire_mode(&rb_delete_file_only, RemoveMode::DeleteFileKeepHistory);
        wire_mode(&rb_remove_and_delete, RemoveMode::RemoveAndDeleteFile);

        let dlg_cancel = dialog.downgrade();
        cancel_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_cancel.upgrade() {
                d.close();
            }
        });
        let (ctrl, dlg_confirm, mode_confirm) =
            (self.clone(), dialog.downgrade(), selected_mode.clone());
        confirm_btn.connect_clicked(move |_| {
            let mode = mode_confirm.get();
            if let Some(d) = dlg_confirm.upgrade() {
                d.close();
            }
            match mode {
                RemoveMode::RemoveFromList => {
                    let targets: Vec<(String, bool)> =
                        ids.iter().map(|id| (id.clone(), false)).collect();
                    ctrl.execute_delete_selected(targets);
                }
                RemoveMode::DeleteFileKeepHistory => {
                    let file_ids: Vec<String> = ids
                        .iter()
                        .filter(|id| completed_ids.contains(*id))
                        .cloned()
                        .collect();
                    ctrl.execute_delete_files_only(file_ids);
                }
                RemoveMode::RemoveAndDeleteFile => {
                    let targets: Vec<(String, bool)> = ids
                        .iter()
                        .map(|id| (id.clone(), should_delete_file_for(id, true, &completed_ids)))
                        .collect();
                    ctrl.execute_delete_selected(targets);
                }
            }
        });

        let ctrl_close = self.clone();
        dialog.connect_close_request(move |_| {
            *ctrl_close.delete_dialog.borrow_mut() = None;
            glib::Propagation::Proceed
        });
        *self.delete_dialog.borrow_mut() = Some(dialog.clone());
        attach_escape_close(&dialog);
        dialog.present();
        cancel_btn.grab_focus();
    }

    fn spawn_batch<I, T, F, Fut, C>(self: &Rc<Self>, items: Vec<I>, mut op: F, on_done: C)
    where
        I: Send + 'static,
        T: Send + 'static,
        F: FnMut(DaemonClient, I) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = T> + Send + 'static,
        C: FnOnce(&Rc<Self>, Result<Vec<T>, tokio::task::JoinError>) + 'static,
    {
        if items.is_empty() {
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move {
                futures_util::stream::iter(items)
                    .map(|item| op(client.clone(), item))
                    .buffer_unordered(4)
                    .collect::<Vec<_>>()
                    .await
            },
            move |res| on_done(&ctrl, res),
        );
    }

    fn apply_item_batch_outcomes(
        &self,
        res: Result<Vec<anyhow::Result<DownloadItem>>, tokio::task::JoinError>,
        verb: &str,
        suffix: &str,
        task_label: &str,
    ) {
        match res {
            Ok(outcomes) => {
                let mut updated = Vec::with_capacity(outcomes.len());
                let mut failed = 0;
                for outcome in outcomes {
                    match outcome {
                        Ok(item) => updated.push(item),
                        Err(_) => failed += 1,
                    }
                }
                let ok = updated.len();
                if !updated.is_empty() {
                    self.model.borrow_mut().upsert_items(updated);
                }
                self.rebuild_or_update_table();
                self.sync_all_progress_windows();
                let msg = format_batch_status(verb, ok, failed, suffix);
                if failed > 0 {
                    self.set_error_status(&msg);
                } else {
                    self.set_transient_status(&msg);
                }
            }
            Err(err) => self.set_error_status(&format!("{task_label} task failed: {err}")),
        }
    }

    fn run_batch_action(self: &Rc<Self>, pause: bool) {
        let ids: Vec<String> = {
            let model = self.model.borrow();
            self.selected_ids
                .borrow()
                .iter()
                .filter(|id| {
                    model.get(id).is_some_and(|v| {
                        if pause {
                            is_pausable_status(v.item.status)
                        } else {
                            is_resumable_status(v.item.status)
                        }
                    })
                })
                .cloned()
                .collect()
        };
        let verb = if pause { "Paused" } else { "Resumed" };
        self.spawn_batch(
            ids,
            move |c, id| async move {
                if pause {
                    c.pause_download(&id).await
                } else {
                    c.resume_download(&id).await
                }
            },
            move |ctrl, res| ctrl.apply_item_batch_outcomes(res, verb, "", verb),
        );
    }

    fn run_all_action(self: &Rc<Self>, pause: bool) {
        let pred = if pause {
            is_pausable_status
        } else {
            is_resumable_status
        };
        let ids = filter_view_ids(self.model.borrow().iter(), pred);
        let verb = if pause { "Paused" } else { "Resumed" };
        self.spawn_batch(
            ids,
            move |c, id| async move {
                if pause {
                    c.pause_download(&id).await
                } else {
                    c.resume_download(&id).await
                }
            },
            move |ctrl, res| ctrl.apply_item_batch_outcomes(res, verb, "", verb),
        );
    }

    fn execute_delete_selected(self: &Rc<Self>, targets: Vec<(String, bool)>) {
        self.spawn_batch(
            targets,
            |c, (id, delete_file)| async move {
                (
                    id.clone(),
                    c.cancel_download_with_options(&id, delete_file).await,
                )
            },
            |ctrl, res| match res {
                Ok(outcomes) => {
                    let mut removed_ids = HashSet::with_capacity(outcomes.len());
                    let (mut failed, mut deleted_files) = (0, 0);
                    for (id, outcome) in outcomes {
                        match outcome {
                            Ok(resp) => {
                                ctrl.close_progress_window(&id);
                                removed_ids.insert(id);
                                deleted_files += usize::from(resp.deleted_from_disk);
                            }
                            Err(_) => failed += 1,
                        }
                    }
                    let ok = removed_ids.len();
                    if ok > 0 {
                        ctrl.model.borrow_mut().remove_many(&removed_ids);
                        ctrl.rebuild_or_update_table();
                    }
                    let suffix = if deleted_files > 0 {
                        format!(
                            " ({deleted_files} file{} deleted from disk)",
                            if deleted_files == 1 { "" } else { "s" }
                        )
                    } else {
                        String::new()
                    };
                    let msg = format_batch_status("Removed", ok, failed, &suffix);
                    if failed > 0 {
                        ctrl.set_error_status(&msg);
                    } else {
                        ctrl.set_transient_status(&msg);
                    }
                }
                Err(err) => ctrl.set_error_status(&format!("Delete task failed: {err}")),
            },
        );
    }

    fn execute_delete_files_only(self: &Rc<Self>, ids: Vec<String>) {
        self.spawn_batch(
            ids,
            |c, id| async move { c.delete_download_file(&id).await },
            |ctrl, res| {
                ctrl.apply_item_batch_outcomes(
                    res,
                    "Deleted file for",
                    " (kept in history)",
                    "Delete file",
                );
            },
        );
    }

    fn show_update_banner(&self, latest: String, release_url: String) {
        self.update_label
            .set_text(&format!("LinDM v{latest} is available."));
        *self.pending_update.borrow_mut() = Some((latest, release_url));
        self.update_revealer.set_reveal_child(true);
    }

    fn open_settings_on_tab(self: &Rc<Self>, tab: SettingsTab) {
        if let Some(existing) = self.inline_settings.borrow().as_ref() {
            existing.set_tab(tab);
            self.workspace_stack.set_visible_child_name("settings");
            self.rail_box.add_css_class("lindm-settings-open");
            self.view_title_label.set_text("Settings");
            self.view_count_pill.set_visible(false);
            self.header_connecting_box.set_visible(false);
            self.header_throughput_box.set_visible(false);
            self.downloads_header_controls.set_visible(false);
            if !self.settings_nav_btn.is_active() {
                self.settings_nav_btn.set_active(true);
            }
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            self.settings_nav_btn.set_active(false);
            self.set_error_status("Wait until LinDM is connected before opening Settings.");
            return;
        };
        let current = self.settings.borrow().clone();
        let ctrl_saved = self.clone();
        let ctrl_close = self.clone();
        let ctrl_update = self.clone();
        let view = build_inline_settings_view(
            self.window.upcast_ref::<Window>(),
            client,
            self.rt.clone(),
            current,
            tab,
            move |saved| {
                *ctrl_saved.settings.borrow_mut() = saved;
                ctrl_saved.set_transient_status("Settings saved");
            },
            move || {
                ctrl_close.close_inline_settings();
            },
            move |latest, release_url| {
                ctrl_update.show_update_banner(latest, release_url);
            },
        );
        while let Some(child) = self.settings_slot.first_child() {
            self.settings_slot.remove(&child);
        }
        self.settings_slot.append(&view.root);
        *self.inline_settings.borrow_mut() = Some(view);

        self.workspace_stack.set_visible_child_name("settings");
        self.rail_box.add_css_class("lindm-settings-open");
        self.view_title_label.set_text("Settings");
        self.view_count_pill.set_visible(false);
        self.header_connecting_box.set_visible(false);
        self.header_throughput_box.set_visible(false);
        self.downloads_header_controls.set_visible(false);
        if !self.settings_nav_btn.is_active() {
            self.settings_nav_btn.set_active(true);
        }
    }

    fn close_inline_settings(&self) {
        if let Some(view) = self.inline_settings.borrow_mut().take() {
            view.revert_preview_theme();
        }
        while let Some(child) = self.settings_slot.first_child() {
            self.settings_slot.remove(&child);
        }
        self.workspace_stack.set_visible_child_name("downloads");
        self.rail_box.remove_css_class("lindm-settings-open");
        self.view_title_label
            .set_text(self.active_filter.get().label());
        self.downloads_header_controls.set_visible(true);
        if self.settings_nav_btn.is_active() {
            self.settings_nav_btn.set_active(false);
        }
        self.sync_connection_chrome();
        self.refresh_status_counts();
    }

    fn run_startup_update_check(self: &Rc<Self>) {
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { client.check_updates(false).await },
            move |res| {
                if let Ok(Ok(info)) = res {
                    if info.update_available {
                        if let Some(latest) = info.latest_version {
                            let dismissed = ctrl
                                .settings
                                .borrow()
                                .general
                                .dismissed_update_version
                                .clone();
                            if dismissed.as_deref() != Some(latest.as_str()) {
                                ctrl.show_update_banner(latest, info.release_url);
                            }
                        }
                    }
                }
            },
        );
    }

    fn dismiss_update_banner(self: &Rc<Self>) {
        self.update_revealer.set_reveal_child(false);
        let Some((version, _)) = self.pending_update.borrow_mut().take() else {
            return;
        };
        self.settings.borrow_mut().general.dismissed_update_version = Some(version.clone());
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move {
                let mut updated = client.get_settings().await?;
                updated.general.dismissed_update_version = Some(version);
                client.update_settings(&updated).await
            },
            move |res| {
                if let Ok(Ok(saved)) = res {
                    *ctrl.settings.borrow_mut() = saved;
                }
            },
        );
    }

    fn disable_completion_dialog(self: &Rc<Self>) {
        if !apply_never_show_completion_dialog(&mut self.settings.borrow_mut(), true) {
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { persist_disable_completion_dialog(&client).await },
            move |res| match res {
                Ok(Ok(saved)) => {
                    *ctrl.settings.borrow_mut() = saved;
                }
                Ok(Err(err)) => {
                    ctrl.set_error_status(&format!(
                        "Failed to save completion dialog preference: {err}"
                    ));
                }
                Err(err) => {
                    ctrl.set_error_status(&format!("Settings task failed: {err}"));
                }
            },
        );
    }

    fn on_download_completed(self: &Rc<Self>, item: &DownloadItem) {
        let app_active = self.window.is_active()
            || self
                .app
                .active_window()
                .is_some_and(|w| w.is_visible() && w.is_active());
        self.close_progress_window(&item.id);
        if item.options.open_folder_on_complete {
            open_path_async(&self.rt, parent_folder(&item.dest_path).to_path_buf());
        }
        let show_dialog = self.settings.borrow().general.show_completion_dialog;
        if should_send_completion_notification(show_dialog, app_active) {
            let filename = item.filename.clone();
            let dest_path = item.dest_path.clone();
            self.rt.spawn(async move {
                send_completion_notification(&filename, &dest_path).await;
            });
        }
        self.set_transient_status(&format!("Completed: {}", item.filename));

        if show_dialog {
            let ctrl = self.clone();
            let _ = show_completion_dialog(
                &self.app,
                self.window.upcast_ref::<Window>(),
                item,
                self.rt.clone(),
                move || ctrl.disable_completion_dialog(),
            );
        }
    }

    fn open_or_focus_progress_window(self: &Rc<Self>, id: &str) {
        if let Some(existing) = self.progress_windows.borrow().get(id).cloned() {
            let settings_snapshot = self.settings.borrow().clone();
            if let Some(view) = self.model.borrow().get(id) {
                apply_view_to_progress_window(&existing, view, &settings_snapshot);
            }
            bring_window_to_front(&existing.window);
            return;
        }
        let Some(view) = self.model.borrow().get(id).cloned() else {
            return;
        };
        let settings_snapshot = self.settings.borrow().clone();

        // Independent compact top-level taskbar utility window: no transient_for, non-resizable.
        let win = Window::builder()
            .application(&self.app)
            .title(format_progress_window_title(&view))
            .icon_name(APP_ICON_NAME)
            .decorated(true)
            .modal(false)
            .hide_on_close(false)
            .default_width(PROGRESS_WINDOW_DEFAULT_WIDTH)
            .default_height(PROGRESS_WINDOW_DEFAULT_HEIGHT)
            .resizable(false)
            .build();
        attach_dark_class_sync(&win);
        let window_group = isolate_window_in_group(&win);

        let root = GtkBox::new(Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);
        // Pin client dimensions so tab switches keep a steady compact utility footprint.
        root.set_size_request(
            PROGRESS_WINDOW_DEFAULT_WIDTH,
            PROGRESS_WINDOW_DEFAULT_HEIGHT,
        );

        // Top Segmented Tab Strip: Download | Options | Connections
        let tab_header = GtkBox::new(Orientation::Horizontal, 0);
        tab_header.add_css_class("lindm-progress-header");
        tab_header.set_hexpand(true);

        let tab_bar = GtkBox::new(Orientation::Horizontal, 2);
        tab_bar.add_css_class("lindm-segmented");
        tab_bar.set_halign(Align::Start);

        let tab_specs = [
            ("download", "Download"),
            ("options", "Options"),
            ("connections", "Connections"),
        ];
        let tab_buttons: [ToggleButton; 3] = tab_specs.map(|(_, label)| {
            let btn = ToggleButton::with_label(label);
            btn.add_css_class("flat");
            btn.add_css_class("lindm-seg-btn");
            tab_bar.append(&btn);
            btn
        });
        for i in 1..tab_buttons.len() {
            tab_buttons[i].set_group(Some(&tab_buttons[0]));
        }
        tab_buttons[0].set_active(true);
        tab_header.append(&tab_bar);
        root.append(&tab_header);

        let tab_stack = Stack::new();
        tab_stack.set_hexpand(true);
        tab_stack.set_vexpand(true);
        tab_stack.set_vhomogeneous(true);
        if animations_enabled() {
            tab_stack.set_transition_type(StackTransitionType::Crossfade);
            tab_stack.set_transition_duration(STACK_TRANSITION_MS);
        } else {
            tab_stack.set_transition_type(StackTransitionType::None);
            tab_stack.set_transition_duration(0);
        }

        // ==================== TAB 1: DOWNLOAD (SINGLE SEAMLESS SURFACE, NO SCROLL) ====================
        let dl_body = GtkBox::new(Orientation::Vertical, 0);
        dl_body.set_hexpand(true);
        dl_body.set_vexpand(true);
        dl_body.set_halign(Align::Fill);
        dl_body.set_valign(Align::Start);
        dl_body.set_margin_top(14);
        dl_body.set_margin_bottom(12);
        dl_body.set_margin_start(18);
        dl_body.set_margin_end(18);

        // 1. Identity & URL block (compact, borderless)
        let title_row = GtkBox::new(Orientation::Horizontal, 10);
        title_row.set_valign(Align::Center);
        title_row.set_hexpand(true);
        let filename_label = Label::new(Some(&view.item.filename));
        filename_label.set_halign(Align::Start);
        filename_label.set_hexpand(true);
        filename_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        filename_label.set_tooltip_text(Some(&view.item.filename));
        filename_label.add_css_class("lindm-progress-title");
        let status_badge = Label::new(None);
        status_badge.set_halign(Align::End);
        status_badge.set_valign(Align::Center);
        status_badge.add_css_class("lindm-status-pill");
        title_row.append(&filename_label);
        title_row.append(&status_badge);
        dl_body.append(&title_row);

        let error_detail_label = Label::new(None);
        error_detail_label.set_halign(Align::Start);
        error_detail_label.set_margin_top(4);
        error_detail_label.set_wrap(true);
        error_detail_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        error_detail_label.add_css_class("lindm-status-error");
        error_detail_label.add_css_class("lindm-row-meta");
        error_detail_label.set_visible(false);
        dl_body.append(&error_detail_label);

        let url_row = GtkBox::new(Orientation::Horizontal, 6);
        url_row.set_hexpand(true);
        url_row.set_valign(Align::Center);
        url_row.set_margin_top(2);
        let url_label = Label::new(Some(&view.item.url));
        url_label.set_halign(Align::Start);
        url_label.set_hexpand(true);
        url_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        url_label.set_tooltip_text(Some(&view.item.url));
        url_label.add_css_class("dim-label");
        url_label.add_css_class("lindm-row-meta");
        let copy_url_btn = Button::from_icon_name("edit-copy-symbolic");
        copy_url_btn.add_css_class("flat");
        copy_url_btn.add_css_class("lindm-row-action-btn");
        copy_url_btn.set_tooltip_text(Some("Copy download URL"));
        copy_url_btn.update_property(&[gtk4::accessible::Property::Label("Copy URL")]);
        url_row.append(&url_label);
        url_row.append(&copy_url_btn);
        dl_body.append(&url_row);

        let identity_sep = Separator::new(Orientation::Horizontal);
        identity_sep.add_css_class("lindm-progress-divider");
        identity_sep.set_margin_top(10);
        identity_sep.set_margin_bottom(12);
        dl_body.append(&identity_sep);

        // 2. Compact progress summary and four-column metrics
        let progress_header = GtkBox::new(Orientation::Horizontal, 8);
        progress_header.set_hexpand(true);
        let downloaded_label = Label::new(None);
        downloaded_label.set_halign(Align::Start);
        downloaded_label.set_hexpand(true);
        downloaded_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        downloaded_label.add_css_class("lindm-numeric");
        downloaded_label.add_css_class("lindm-metric-primary");
        let percent_label = Label::new(None);
        percent_label.set_halign(Align::End);
        percent_label.add_css_class("lindm-numeric");
        percent_label.add_css_class("lindm-metric-pct");
        progress_header.append(&downloaded_label);
        progress_header.append(&percent_label);
        dl_body.append(&progress_header);

        let metrics_strip = GtkBox::new(Orientation::Horizontal, 12);
        metrics_strip.set_homogeneous(true);
        metrics_strip.set_hexpand(true);
        metrics_strip.set_margin_top(10);

        let make_metric_col = |title: &str| -> (GtkBox, Label) {
            let col = GtkBox::new(Orientation::Vertical, 2);
            let title_lbl = Label::new(Some(title));
            title_lbl.set_halign(Align::Start);
            title_lbl.add_css_class("dim-label");
            title_lbl.add_css_class("lindm-metric-label");
            let val_lbl = Label::new(None);
            val_lbl.set_halign(Align::Start);
            val_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            val_lbl.add_css_class("lindm-numeric");
            val_lbl.add_css_class("lindm-metric-value");
            col.append(&title_lbl);
            col.append(&val_lbl);
            (col, val_lbl)
        };
        let (speed_col, speed_label) = make_metric_col("Speed");
        let (eta_col, eta_label) = make_metric_col("Remaining");
        let (resumable_col, resumable_label) = make_metric_col("Resumable");
        let (conn_col, connections_label) = make_metric_col("Connections");

        metrics_strip.append(&speed_col);
        metrics_strip.append(&eta_col);
        metrics_strip.append(&resumable_col);
        metrics_strip.append(&conn_col);
        dl_body.append(&metrics_strip);

        // 3. Overall Progress bar directly on the unified canvas
        let progress_bar = ProgressBar::new();
        progress_bar.add_css_class("lindm-progress-main");
        progress_bar.set_hexpand(true);
        progress_bar.set_margin_top(12);
        dl_body.append(&progress_bar);

        // 4. Unified Segments visualization directly beneath the overall progress bar
        let seg_header = GtkBox::new(Orientation::Horizontal, 8);
        seg_header.set_hexpand(true);
        seg_header.set_margin_top(14);
        let segments_title_label = Label::new(Some("Segments: 1"));
        segments_title_label.set_halign(Align::Start);
        segments_title_label.set_hexpand(true);
        segments_title_label.add_css_class("lindm-metric-label");
        segments_title_label.add_css_class("lindm-numeric");
        let segments_summary_label = Label::new(None);
        segments_summary_label.set_halign(Align::End);
        segments_summary_label.add_css_class("dim-label");
        segments_summary_label.add_css_class("lindm-metric-label");
        segments_summary_label.add_css_class("lindm-numeric");
        seg_header.append(&segments_title_label);
        seg_header.append(&segments_summary_label);
        dl_body.append(&seg_header);

        let segments_data: Rc<RefCell<ProgressSegmentsRenderData>> =
            Rc::new(RefCell::new(ProgressSegmentsRenderData {
                segments: view.item.segments.clone(),
                total_bytes: view.item.total_bytes,
                status: view.item.status,
                verifying: view.verifying,
            }));
        let segment_strip = DrawingArea::new();
        segment_strip.set_content_height(9);
        segment_strip.set_hexpand(true);
        segment_strip.set_margin_top(6);
        segment_strip
            .update_property(&[gtk4::accessible::Property::Label("Download segments bar")]);
        let strip_data = segments_data.clone();
        segment_strip.set_draw_func(move |area, cr, width, height| {
            let data = strip_data.borrow();
            let w = f64::from(width.max(1));
            let h = f64::from(height.max(1));
            let r = (h * 0.5).min(5.0);
            let fg = area.color();
            let fg_r = f64::from(fg.red());
            let fg_g = f64::from(fg.green());
            let fg_b = f64::from(fg.blue());
            let is_dark = (0.2126 * fg_r + 0.7152 * fg_g + 0.0722 * fg_b) > 0.5;

            let rounded_rect_path =
                |cr: &gtk4::cairo::Context, x: f64, y: f64, rw: f64, rh: f64, rad: f64| {
                    let rad = rad.min(rw * 0.5).min(rh * 0.5).max(0.0);
                    cr.new_sub_path();
                    cr.arc(
                        x + rw - rad,
                        y + rad,
                        rad,
                        -std::f64::consts::FRAC_PI_2,
                        0.0,
                    );
                    cr.arc(
                        x + rw - rad,
                        y + rh - rad,
                        rad,
                        0.0,
                        std::f64::consts::FRAC_PI_2,
                    );
                    cr.arc(
                        x + rad,
                        y + rh - rad,
                        rad,
                        std::f64::consts::FRAC_PI_2,
                        std::f64::consts::PI,
                    );
                    cr.arc(
                        x + rad,
                        y + rad,
                        rad,
                        std::f64::consts::PI,
                        3.0 * std::f64::consts::FRAC_PI_2,
                    );
                    cr.close_path();
                };

            let _ = cr.save();
            rounded_rect_path(cr, 0.0, 0.0, w, h, r);
            cr.clip();

            // Track background matching LinDM obsidian / clean paper tokens.
            if is_dark {
                cr.set_source_rgb(0.133, 0.161, 0.220);
            } else {
                cr.set_source_rgb(0.863, 0.886, 0.925);
            }
            cr.rectangle(0.0, 0.0, w, h);
            let _ = cr.fill();

            let slices = segment_bar_slices(&data.segments, data.total_bytes);
            if slices.is_empty() {
                if is_pausable_status(data.status) || data.verifying {
                    // Honest indeterminate single-stream indicator (never fabricates splits).
                    if is_dark {
                        cr.set_source_rgba(0.376, 0.647, 0.980, 0.55);
                    } else {
                        cr.set_source_rgba(0.145, 0.388, 0.922, 0.55);
                    }
                    let band_w = (w * 0.28).max(24.0).min(w);
                    let band_x = (w - band_w) * 0.5;
                    cr.rectangle(band_x, 0.0, band_w, h);
                    let _ = cr.fill();
                }
            } else {
                for (i, slice) in slices.iter().enumerate() {
                    let x0 = slice.start_frac * w;
                    let fill_w = slice.fill_frac * w;
                    if slice.completed {
                        if is_dark {
                            cr.set_source_rgb(0.290, 0.871, 0.502);
                        } else {
                            cr.set_source_rgb(0.075, 0.459, 0.220);
                        }
                    } else if data.status == PersistedStatus::Paused {
                        if is_dark {
                            cr.set_source_rgb(0.565, 0.620, 0.698);
                        } else {
                            cr.set_source_rgb(0.353, 0.404, 0.478);
                        }
                    } else if is_dark {
                        // Cool steel-blue distinct from Signal Tangerine overall bar (5.3:1 on #222938).
                        cr.set_source_rgb(0.376, 0.647, 0.980);
                    } else {
                        // Crisp cobalt distinct from deepened tangerine overall bar (4.0:1 on #DCE2EC).
                        cr.set_source_rgb(0.145, 0.388, 0.922);
                    }
                    if fill_w > 0.0 {
                        cr.rectangle(x0, 0.0, fill_w, h);
                        let _ = cr.fill();
                    }
                    if i > 0 {
                        if is_dark {
                            cr.set_source_rgba(0.059, 0.075, 0.102, 0.85);
                        } else {
                            cr.set_source_rgba(1.0, 1.0, 1.0, 0.85);
                        }
                        cr.set_line_width(1.2);
                        cr.move_to(x0, 0.0);
                        cr.line_to(x0, h);
                        let _ = cr.stroke();
                    }
                }
            }

            let _ = cr.restore();

            rounded_rect_path(
                cr,
                0.5,
                0.5,
                (w - 1.0).max(0.0),
                (h - 1.0).max(0.0),
                (r - 0.5).max(0.0),
            );
            cr.set_source_rgba(fg_r, fg_g, fg_b, 0.18);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        });
        dl_body.append(&segment_strip);

        let action_error_label = Label::new(None);
        action_error_label.set_halign(Align::Start);
        action_error_label.set_margin_top(8);
        action_error_label.set_wrap(true);
        action_error_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        action_error_label.add_css_class("lindm-status-error");
        action_error_label.set_visible(false);
        dl_body.append(&action_error_label);

        tab_stack.add_named(&dl_body, Some("download"));

        // ==================== TAB 2: OPTIONS (SINGLE-SURFACE WITH HAIRLINES) ====================
        let opt_outer = GtkBox::new(Orientation::Vertical, 0);
        opt_outer.set_hexpand(true);
        opt_outer.set_halign(Align::Fill);
        opt_outer.set_valign(Align::Start);
        opt_outer.set_margin_top(6);
        opt_outer.set_margin_bottom(8);
        opt_outer.set_margin_start(18);
        opt_outer.set_margin_end(18);

        // Speed Limit Row
        let speed_row = GtkBox::new(Orientation::Horizontal, 12);
        speed_row.add_css_class("lindm-progress-opt-row");
        speed_row.set_hexpand(true);
        let speed_text_col = GtkBox::new(Orientation::Vertical, 2);
        speed_text_col.set_hexpand(true);
        let speed_row_title = Label::new(Some("Speed limit for this download"));
        speed_row_title.set_halign(Align::Start);
        speed_row_title.add_css_class("lindm-pref-title");
        let opt_speed_hint = Label::new(None);
        opt_speed_hint.set_halign(Align::Start);
        opt_speed_hint.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        opt_speed_hint.add_css_class("dim-label");
        opt_speed_hint.add_css_class("lindm-pref-desc");
        speed_text_col.append(&speed_row_title);
        speed_text_col.append(&opt_speed_hint);

        let speed_ctrl_box = GtkBox::new(Orientation::Horizontal, 8);
        speed_ctrl_box.set_valign(Align::Center);
        let opt_speed_enable = Switch::new();
        opt_speed_enable.add_css_class("lindm-switch");
        opt_speed_enable.set_valign(Align::Center);
        opt_speed_enable.update_property(&[gtk4::accessible::Property::Label(
            "Enable speed limit for this download",
        )]);
        let opt_speed_spin = SpinButton::with_range(0.0, 1_000_000.0, 64.0);
        opt_speed_spin.set_digits(0);
        opt_speed_spin.set_width_chars(7);
        opt_speed_spin.update_property(&[gtk4::accessible::Property::Label(
            "Download speed limit in KB/s",
        )]);
        let speed_unit = Label::new(Some("KB/s"));
        speed_unit.add_css_class("dim-label");
        speed_unit.add_css_class("lindm-row-meta");
        speed_ctrl_box.append(&opt_speed_enable);
        speed_ctrl_box.append(&opt_speed_spin);
        speed_ctrl_box.append(&speed_unit);

        speed_row.append(&speed_text_col);
        speed_row.append(&speed_ctrl_box);
        opt_outer.append(&speed_row);

        let opt_sep_1 = Separator::new(Orientation::Horizontal);
        opt_sep_1.add_css_class("lindm-progress-divider");
        opt_outer.append(&opt_sep_1);

        // Proxy / SOCKS Override Section
        let proxy_section = GtkBox::new(Orientation::Vertical, 5);
        proxy_section.add_css_class("lindm-progress-opt-row");
        proxy_section.set_hexpand(true);

        let proxy_mode_row = GtkBox::new(Orientation::Horizontal, 12);
        proxy_mode_row.set_hexpand(true);
        let proxy_mode_col = GtkBox::new(Orientation::Vertical, 2);
        proxy_mode_col.set_hexpand(true);
        let proxy_mode_title = Label::new(Some("Proxy override"));
        proxy_mode_title.set_halign(Align::Start);
        proxy_mode_title.add_css_class("lindm-pref-title");
        let opt_proxy_note = Label::new(Some("Applies on connect or next resume."));
        opt_proxy_note.set_halign(Align::Start);
        opt_proxy_note.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        opt_proxy_note.add_css_class("dim-label");
        opt_proxy_note.add_css_class("lindm-pref-desc");
        proxy_mode_col.append(&proxy_mode_title);
        proxy_mode_col.append(&opt_proxy_note);

        let opt_proxy_dropdown = DropDown::new(
            Some(StringList::new(&[
                "Inherit global",
                "Direct (no proxy)",
                "HTTP proxy",
                "SOCKS5 proxy",
            ])),
            gtk4::Expression::NONE,
        );
        opt_proxy_dropdown.set_valign(Align::Center);
        opt_proxy_dropdown.update_property(&[gtk4::accessible::Property::Label("Proxy mode")]);
        proxy_mode_row.append(&proxy_mode_col);
        proxy_mode_row.append(&opt_proxy_dropdown);
        proxy_section.append(&proxy_mode_row);

        let proxy_addr_row = GtkBox::new(Orientation::Horizontal, 8);
        proxy_addr_row.set_hexpand(true);
        let host_lbl = Label::new(Some("Host"));
        host_lbl.add_css_class("dim-label");
        host_lbl.add_css_class("lindm-row-meta");
        let opt_proxy_host = Entry::new();
        opt_proxy_host.set_hexpand(true);
        opt_proxy_host.set_placeholder_text(Some("127.0.0.1 or proxy.local"));
        opt_proxy_host.update_property(&[gtk4::accessible::Property::Label("Proxy host")]);
        let port_lbl = Label::new(Some("Port"));
        port_lbl.add_css_class("dim-label");
        port_lbl.add_css_class("lindm-row-meta");
        let opt_proxy_port = SpinButton::with_range(1.0, 65535.0, 1.0);
        opt_proxy_port.set_digits(0);
        opt_proxy_port.set_value(8080.0);
        opt_proxy_port.set_width_chars(6);
        opt_proxy_port.update_property(&[gtk4::accessible::Property::Label("Proxy port")]);
        proxy_addr_row.append(&host_lbl);
        proxy_addr_row.append(&opt_proxy_host);
        proxy_addr_row.append(&port_lbl);
        proxy_addr_row.append(&opt_proxy_port);
        proxy_section.append(&proxy_addr_row);
        opt_outer.append(&proxy_section);

        let opt_sep_2 = Separator::new(Orientation::Horizontal);
        opt_sep_2.add_css_class("lindm-progress-divider");
        opt_outer.append(&opt_sep_2);

        // Save Location & Completion Behavior Section
        let dest_section = GtkBox::new(Orientation::Vertical, 4);
        dest_section.add_css_class("lindm-progress-opt-row");
        dest_section.set_hexpand(true);

        let dest_row = GtkBox::new(Orientation::Horizontal, 12);
        dest_row.set_hexpand(true);
        let dest_col = GtkBox::new(Orientation::Vertical, 2);
        dest_col.set_hexpand(true);
        let dest_title = Label::new(Some("Save location"));
        dest_title.set_halign(Align::Start);
        dest_title.add_css_class("lindm-pref-title");
        let opt_dest_label = Label::new(Some(&view.item.dest_path.to_string_lossy()));
        opt_dest_label.set_halign(Align::Start);
        opt_dest_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        opt_dest_label.set_tooltip_text(Some(&view.item.dest_path.to_string_lossy()));
        opt_dest_label.add_css_class("dim-label");
        opt_dest_label.add_css_class("lindm-pref-desc");
        dest_col.append(&dest_title);
        dest_col.append(&opt_dest_label);
        let open_folder_btn = Button::with_label("Open Folder");
        open_folder_btn.set_valign(Align::Center);
        dest_row.append(&dest_col);
        dest_row.append(&open_folder_btn);
        dest_section.append(&dest_row);

        let opt_open_folder_check =
            CheckButton::with_label("Open destination folder when download completes");
        opt_open_folder_check.set_halign(Align::Start);
        dest_section.append(&opt_open_folder_check);
        opt_outer.append(&dest_section);

        let opt_save_row = GtkBox::new(Orientation::Horizontal, 10);
        opt_save_row.set_hexpand(true);
        opt_save_row.set_margin_top(4);
        let opt_feedback_slot = GtkBox::new(Orientation::Horizontal, 0);
        opt_feedback_slot.set_hexpand(true);
        let opt_feedback_label = Label::new(None);
        opt_feedback_label.set_halign(Align::Start);
        opt_feedback_label.set_hexpand(true);
        opt_feedback_label.set_wrap(true);
        opt_feedback_label.add_css_class("lindm-row-meta");
        opt_feedback_label.set_visible(false);
        opt_feedback_slot.append(&opt_feedback_label);
        let opt_apply_btn = Button::with_label("Apply Options");
        opt_apply_btn.add_css_class("suggested-action");
        opt_apply_btn.add_css_class("lindm-primary-btn");
        opt_save_row.append(&opt_feedback_slot);
        opt_save_row.append(&opt_apply_btn);
        opt_outer.append(&opt_save_row);

        let opt_scroller = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .child(&opt_outer)
            .build();
        tab_stack.add_named(&opt_scroller, Some("options"));

        // ==================== TAB 3: CONNECTIONS (FLAT HEADER + INTERNAL SCROLL) ====================
        let conn_page = GtkBox::new(Orientation::Vertical, 8);
        conn_page.set_hexpand(true);
        conn_page.set_vexpand(true);
        conn_page.set_valign(Align::Fill);
        conn_page.set_margin_top(10);
        conn_page.set_margin_bottom(8);
        conn_page.set_margin_start(18);
        conn_page.set_margin_end(18);

        let conn_ctrl_row = GtkBox::new(Orientation::Horizontal, 10);
        conn_ctrl_row.set_hexpand(true);
        let conn_ctrl_text = GtkBox::new(Orientation::Vertical, 2);
        conn_ctrl_text.set_hexpand(true);
        let conn_ctrl_title = Label::new(Some("Max connections"));
        conn_ctrl_title.set_halign(Align::Start);
        conn_ctrl_title.add_css_class("lindm-pref-title");
        let conn_use_global_check = CheckButton::with_label(&format!(
            "Use global default ({})",
            settings_snapshot.general.max_connections
        ));
        conn_use_global_check.set_halign(Align::Start);
        conn_ctrl_text.append(&conn_ctrl_title);
        conn_ctrl_text.append(&conn_use_global_check);

        let conn_max_spin =
            SpinButton::with_range(f64::from(MIN_CONNECTIONS), f64::from(MAX_CONNECTIONS), 1.0);
        conn_max_spin.set_digits(0);
        conn_max_spin.set_valign(Align::Center);
        conn_max_spin.set_width_chars(4);
        conn_max_spin.update_property(&[gtk4::accessible::Property::Label(
            "Max connections for this download",
        )]);
        let conn_apply_btn = Button::with_label("Apply");
        conn_apply_btn.set_valign(Align::Center);
        conn_apply_btn.add_css_class("suggested-action");
        conn_apply_btn.add_css_class("lindm-primary-btn");
        conn_ctrl_row.append(&conn_ctrl_text);
        conn_ctrl_row.append(&conn_max_spin);
        conn_ctrl_row.append(&conn_apply_btn);
        conn_page.append(&conn_ctrl_row);

        let conn_feedback_label = Label::new(None);
        conn_feedback_label.set_halign(Align::Start);
        conn_feedback_label.set_wrap(true);
        conn_feedback_label.add_css_class("lindm-row-meta");
        conn_feedback_label.set_visible(false);
        conn_page.append(&conn_feedback_label);

        let adaptive_notice_box = GtkBox::new(Orientation::Horizontal, 8);
        adaptive_notice_box.add_css_class("lindm-adaptive-notice");
        adaptive_notice_box.set_visible(false);
        let adaptive_notice_label = Label::new(None);
        adaptive_notice_label.set_halign(Align::Start);
        adaptive_notice_label.set_wrap(true);
        adaptive_notice_label.set_hexpand(true);
        adaptive_notice_box.append(&adaptive_notice_label);
        conn_page.append(&adaptive_notice_box);

        let conn_table = GtkBox::new(Orientation::Vertical, 0);
        conn_table.add_css_class("lindm-conn-table");
        conn_table.set_hexpand(true);
        conn_table.set_vexpand(true);

        let conn_header = GtkBox::new(Orientation::Horizontal, 8);
        conn_header.add_css_class("lindm-conn-header");
        conn_header.set_hexpand(true);
        let mk_hdr = |text: &str, width: i32, hexpand: bool, align: Align| {
            let l = Label::new(Some(text));
            l.set_halign(align);
            l.set_hexpand(hexpand);
            if width > 0 {
                l.set_width_request(width);
            }
            l
        };
        conn_header.append(&mk_hdr("Conn", 52, false, Align::Start));
        conn_header.append(&mk_hdr("Byte Range", 128, false, Align::Start));
        conn_header.append(&mk_hdr("Progress", 56, true, Align::Start));
        conn_header.append(&mk_hdr("Downloaded", 126, false, Align::End));
        conn_header.append(&mk_hdr("Speed", 68, false, Align::End));
        conn_header.append(&mk_hdr("Status", 48, false, Align::End));
        conn_table.append(&conn_header);

        let conn_list_box = GtkBox::new(Orientation::Vertical, 0);
        conn_list_box.set_hexpand(true);

        let conn_empty_label = Label::new(Some("Single-stream transfer (no parallel segments)."));
        conn_empty_label.set_halign(Align::Start);
        conn_empty_label.set_margin_top(12);
        conn_empty_label.set_margin_bottom(12);
        conn_empty_label.set_margin_start(8);
        conn_empty_label.set_margin_end(8);
        conn_empty_label.add_css_class("dim-label");
        conn_empty_label.add_css_class("lindm-row-meta");
        conn_list_box.append(&conn_empty_label);

        let conn_scroller = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .child(&conn_list_box)
            .build();
        conn_table.append(&conn_scroller);
        conn_page.append(&conn_table);

        tab_stack.add_named(&conn_page, Some("connections"));
        root.append(&tab_stack);

        // ==================== PINNED FOOTER (FULL WIDTH) ====================
        let footer_outer = GtkBox::new(Orientation::Vertical, 0);
        footer_outer.add_css_class("lindm-progress-footer");
        footer_outer.set_hexpand(true);

        let actions = GtkBox::new(Orientation::Horizontal, 8);
        actions.set_hexpand(true);
        let cancel_btn = Button::with_label("Cancel Download");
        cancel_btn.add_css_class("lindm-danger-subtle");
        cancel_btn.set_tooltip_text(Some("Abort download and remove partial data"));
        let action_spacer = GtkBox::new(Orientation::Horizontal, 0);
        action_spacer.set_hexpand(true);
        let close_btn = Button::with_label("Close");
        close_btn.set_tooltip_text(Some("Close this window without stopping the download"));
        let pause_resume_btn = Button::with_label("Pause");
        pause_resume_btn.add_css_class("suggested-action");
        pause_resume_btn.add_css_class("lindm-primary-btn");
        actions.append(&cancel_btn);
        actions.append(&action_spacer);
        actions.append(&close_btn);
        actions.append(&pause_resume_btn);
        footer_outer.append(&actions);

        let confirm_box = GtkBox::new(Orientation::Vertical, 8);
        confirm_box.set_visible(false);
        let confirm_warn = Label::new(Some("Cancel download and delete partial data?"));
        confirm_warn.set_halign(Align::Start);
        confirm_warn.set_wrap(true);
        confirm_warn.add_css_class("lindm-status-error");
        let confirm_actions = GtkBox::new(Orientation::Horizontal, 8);
        confirm_actions.set_halign(Align::End);
        let keep_btn = Button::with_label("Keep Downloading");
        let confirm_cancel_btn = Button::with_label("Confirm Cancel");
        confirm_cancel_btn.add_css_class("destructive-action");
        confirm_actions.append(&keep_btn);
        confirm_actions.append(&confirm_cancel_btn);
        confirm_box.append(&confirm_warn);
        confirm_box.append(&confirm_actions);
        footer_outer.append(&confirm_box);

        root.append(&footer_outer);
        win.set_child(Some(&root));

        let current_status = Rc::new(Cell::new(view.item.status));
        let rpc_in_flight = Rc::new(Cell::new(false));
        let options_in_flight = Rc::new(Cell::new(false));
        let options_dirty = Rc::new(Cell::new(false));
        let options_syncing = Rc::new(Cell::new(false));
        let conn_dirty = Rc::new(Cell::new(false));
        let conn_syncing = Rc::new(Cell::new(false));
        let current_dest_path = Rc::new(RefCell::new(view.item.dest_path.clone()));
        let current_options = Rc::new(RefCell::new(view.item.options.clone()));
        let conn_rows: Rc<RefCell<Vec<ProgressConnRow>>> = Rc::new(RefCell::new(Vec::new()));

        let state = ProgressWindowState {
            window: win.clone(),
            _window_group: window_group,
            tab_stack: tab_stack.clone(),
            #[cfg(test)]
            tab_buttons: tab_buttons.clone(),
            filename_label,
            status_badge,
            error_detail_label,
            url_label: url_label.clone(),
            downloaded_label,
            percent_label,
            speed_label,
            eta_label,
            resumable_label,
            connections_label,
            progress_bar,
            segments_title_label,
            segments_summary_label,
            segment_strip,
            segments_data,
            opt_speed_enable: opt_speed_enable.clone(),
            opt_speed_spin: opt_speed_spin.clone(),
            opt_speed_hint,
            opt_proxy_dropdown: opt_proxy_dropdown.clone(),
            opt_proxy_host: opt_proxy_host.clone(),
            opt_proxy_port: opt_proxy_port.clone(),
            opt_proxy_note,
            opt_dest_label,
            opt_open_folder_check: opt_open_folder_check.clone(),
            opt_apply_btn: opt_apply_btn.clone(),
            opt_feedback_label: opt_feedback_label.clone(),
            options_dirty: options_dirty.clone(),
            options_syncing: options_syncing.clone(),
            conn_use_global_check: conn_use_global_check.clone(),
            conn_max_spin: conn_max_spin.clone(),
            conn_apply_btn: conn_apply_btn.clone(),
            conn_feedback_label: conn_feedback_label.clone(),
            conn_dirty: conn_dirty.clone(),
            conn_syncing: conn_syncing.clone(),
            adaptive_notice_box,
            adaptive_notice_label,
            conn_list_box,
            conn_empty_label,
            conn_rows,
            pause_resume_btn: pause_resume_btn.clone(),
            action_error_label: action_error_label.clone(),
            rpc_in_flight: rpc_in_flight.clone(),
            options_in_flight: options_in_flight.clone(),
            current_status: current_status.clone(),
            current_dest_path: current_dest_path.clone(),
            current_options: current_options.clone(),
        };
        apply_view_to_progress_window(&state, &view, &settings_snapshot);

        // Tab switcher wiring
        for (idx, (page_name, _)) in tab_specs.iter().enumerate() {
            let stack_w = tab_stack.downgrade();
            let name = (*page_name).to_string();
            tab_buttons[idx].connect_toggled(move |btn| {
                if btn.is_active() {
                    if let Some(s) = stack_w.upgrade() {
                        s.set_visible_child_name(&name);
                    }
                }
            });
        }

        // Options tab interactive sensitivity & dirty tracking
        {
            let spin_w = opt_speed_spin.downgrade();
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_speed_enable.connect_state_set(move |_, active| {
                if let Some(sp) = spin_w.upgrade() {
                    sp.set_sensitive(active);
                    if active && sp.value() <= 0.0 {
                        sp.set_value(512.0);
                    }
                }
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
                glib::Propagation::Proceed
            });
        }
        {
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_speed_spin.connect_value_changed(move |_| {
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let host_w = opt_proxy_host.downgrade();
            let port_w = opt_proxy_port.downgrade();
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_proxy_dropdown.connect_selected_notify(move |dd| {
                let needs_addr = matches!(dd.selected(), 2 | 3);
                if let Some(h) = host_w.upgrade() {
                    h.set_sensitive(needs_addr);
                }
                if let Some(p) = port_w.upgrade() {
                    p.set_sensitive(needs_addr);
                }
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_proxy_host.connect_changed(move |_| {
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_proxy_port.connect_value_changed(move |_| {
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let dirty = options_dirty.clone();
            let syncing = options_syncing.clone();
            let fb_w = opt_feedback_label.downgrade();
            opt_open_folder_check.connect_toggled(move |_| {
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let rt = self.rt.clone();
            let dest_ref = current_dest_path.clone();
            open_folder_btn.connect_clicked(move |_| {
                let path = parent_folder(&dest_ref.borrow()).to_path_buf();
                open_path_async(&rt, path);
            });
        }
        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            let speed_sw = opt_speed_enable.downgrade();
            let speed_sp = opt_speed_spin.downgrade();
            let proxy_dd = opt_proxy_dropdown.downgrade();
            let proxy_h = opt_proxy_host.downgrade();
            let proxy_p = opt_proxy_port.downgrade();
            let open_chk = opt_open_folder_check.downgrade();
            let fb_w = opt_feedback_label.downgrade();
            let cur_opts = current_options.clone();
            let status_cell = current_status.clone();
            opt_apply_btn.connect_clicked(move |_| {
                let (Some(sw), Some(sp), Some(dd), Some(h), Some(p), Some(chk)) = (
                    speed_sw.upgrade(),
                    speed_sp.upgrade(),
                    proxy_dd.upgrade(),
                    proxy_h.upgrade(),
                    proxy_p.upgrade(),
                    open_chk.upgrade(),
                ) else {
                    return;
                };
                let bandwidth_limit_kbps = if sw.is_active() {
                    let val = sp.value().round().max(0.0) as u64;
                    (val > 0).then_some(val)
                } else {
                    None
                };
                let proxy = match dd.selected() {
                    1 => Some(ProxySettings {
                        mode: ProxyMode::None,
                        host: String::new(),
                        port: 0,
                        auth: None,
                    }),
                    2 => Some(ProxySettings {
                        mode: ProxyMode::Http,
                        host: h.text().trim().to_string(),
                        port: p.value().round().clamp(1.0, 65535.0) as u16,
                        auth: None,
                    }),
                    3 => Some(ProxySettings {
                        mode: ProxyMode::Socks5,
                        host: h.text().trim().to_string(),
                        port: p.value().round().clamp(1.0, 65535.0) as u16,
                        auth: None,
                    }),
                    _ => None,
                };
                let existing = cur_opts.borrow().clone();
                let next_opts = DownloadOptions {
                    bandwidth_limit_kbps,
                    max_connections: existing.max_connections,
                    proxy,
                    open_folder_on_complete: chk.is_active(),
                }
                .normalized();
                if let Err(err) = next_opts.validate() {
                    if let Some(fb) = fb_w.upgrade() {
                        fb.remove_css_class("lindm-status-complete");
                        fb.add_css_class("lindm-status-error");
                        fb.set_text(&err.to_string());
                        fb.set_visible(true);
                    }
                    return;
                }
                let proxy_changed_while_active = next_opts.proxy != existing.proxy
                    && status_cell.get() == PersistedStatus::Downloading;
                let success_msg = if proxy_changed_while_active {
                    "Saved. Proxy change applies on next resume."
                } else {
                    "Options saved."
                };
                ctrl.run_update_download_options(&dl_id, next_opts, false, success_msg);
            });
        }

        // Connections tab controls
        {
            let spin_w = conn_max_spin.downgrade();
            let dirty = conn_dirty.clone();
            let syncing = conn_syncing.clone();
            let fb_w = conn_feedback_label.downgrade();
            conn_use_global_check.connect_toggled(move |chk| {
                if let Some(sp) = spin_w.upgrade() {
                    sp.set_sensitive(!chk.is_active());
                }
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let dirty = conn_dirty.clone();
            let syncing = conn_syncing.clone();
            let fb_w = conn_feedback_label.downgrade();
            conn_max_spin.connect_value_changed(move |_| {
                if !syncing.get() {
                    dirty.set(true);
                    if let Some(fb) = fb_w.upgrade() {
                        fb.set_visible(false);
                    }
                }
            });
        }
        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            let use_glob_w = conn_use_global_check.downgrade();
            let spin_w = conn_max_spin.downgrade();
            let cur_opts = current_options.clone();
            let status_cell = current_status.clone();
            conn_apply_btn.connect_clicked(move |_| {
                let (Some(chk), Some(sp)) = (use_glob_w.upgrade(), spin_w.upgrade()) else {
                    return;
                };
                let max_connections = if chk.is_active() {
                    None
                } else {
                    Some(
                        sp.value()
                            .round()
                            .clamp(f64::from(MIN_CONNECTIONS), f64::from(MAX_CONNECTIONS))
                            as u8,
                    )
                };
                let mut next_opts = cur_opts.borrow().clone();
                next_opts.max_connections = max_connections;
                let success_msg = if status_cell.get() == PersistedStatus::Downloading {
                    "Connection limit updated live."
                } else {
                    "Connection limit saved."
                };
                ctrl.run_update_download_options(&dl_id, next_opts, true, success_msg);
            });
        }

        // Copy URL button
        {
            let url_lbl = url_label.downgrade();
            let ctrl = self.clone();
            copy_url_btn.connect_clicked(move |btn| {
                if let Some(lbl) = url_lbl.upgrade() {
                    if copy_to_clipboard(&lbl.text()) {
                        ctrl.set_transient_status("URL copied to clipboard");
                        btn.set_icon_name("object-select-symbolic");
                        btn.set_tooltip_text(Some("URL copied"));
                        btn.update_property(&[gtk4::accessible::Property::Label("Copied")]);
                        let btn_reset = btn.downgrade();
                        glib::timeout_add_local_once(Duration::from_secs(2), move || {
                            if let Some(b) = btn_reset.upgrade() {
                                b.set_icon_name("edit-copy-symbolic");
                                b.set_tooltip_text(Some("Copy download URL"));
                                b.update_property(&[gtk4::accessible::Property::Label("Copy URL")]);
                            }
                        });
                    }
                }
            });
        }

        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            let status_cell = current_status.clone();
            let in_flight = rpc_in_flight.clone();
            let err_lbl = action_error_label.downgrade();
            pause_resume_btn.connect_clicked(move |btn| {
                if in_flight.get() {
                    return;
                }
                in_flight.set(true);
                btn.set_sensitive(false);
                if let Some(lbl) = err_lbl.upgrade() {
                    lbl.set_text("");
                    lbl.set_visible(false);
                }
                let pause = is_pausable_status(status_cell.get());
                ctrl.run_single_pause_resume(&dl_id, pause);
            });
        }

        {
            let win_close = win.downgrade();
            close_btn.connect_clicked(move |_| {
                if let Some(w) = win_close.upgrade() {
                    w.close();
                }
            });
        }

        {
            let actions_w = actions.downgrade();
            let confirm_w = confirm_box.downgrade();
            let keep_w = keep_btn.downgrade();
            cancel_btn.connect_clicked(move |_| {
                if let Some(a) = actions_w.upgrade() {
                    a.set_visible(false);
                }
                if let Some(c) = confirm_w.upgrade() {
                    c.set_visible(true);
                }
                if let Some(k) = keep_w.upgrade() {
                    k.grab_focus();
                }
            });
        }

        {
            let actions_w = actions.downgrade();
            let confirm_w = confirm_box.downgrade();
            let pause_w = pause_resume_btn.downgrade();
            keep_btn.connect_clicked(move |_| {
                if let Some(c) = confirm_w.upgrade() {
                    c.set_visible(false);
                }
                if let Some(a) = actions_w.upgrade() {
                    a.set_visible(true);
                }
                if let Some(p) = pause_w.upgrade() {
                    p.grab_focus();
                }
            });
        }

        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            let win_cancel = win.downgrade();
            confirm_cancel_btn.connect_clicked(move |_| {
                if let Some(w) = win_cancel.upgrade() {
                    w.close();
                }
                ctrl.execute_delete_selected(vec![(dl_id.clone(), false)]);
            });
        }

        {
            let ctrl = self.clone();
            let dl_id = id.to_string();
            win.connect_close_request(move |_| {
                ctrl.progress_windows.borrow_mut().remove(&dl_id);
                glib::Propagation::Proceed
            });
        }

        {
            let sc = ShortcutController::new();
            sc.set_scope(ShortcutScope::Local);
            let dlg = win.downgrade();
            let confirm_w = confirm_box.downgrade();
            let actions_w = actions.downgrade();
            sc.add_shortcut(Shortcut::new(
                ShortcutTrigger::parse_string("Escape"),
                Some(CallbackAction::new(move |_, _| {
                    if let Some(c) = confirm_w.upgrade() {
                        if c.is_visible() {
                            c.set_visible(false);
                            if let Some(a) = actions_w.upgrade() {
                                a.set_visible(true);
                            }
                            return glib::Propagation::Stop;
                        }
                    }
                    if let Some(d) = dlg.upgrade() {
                        d.close();
                    }
                    glib::Propagation::Stop
                })),
            ));
            win.add_controller(sc);
        }
        self.progress_windows
            .borrow_mut()
            .insert(id.to_string(), state);
        bring_window_to_front(&win);
    }

    fn update_progress_window(&self, id: &str) {
        let state = self.progress_windows.borrow().get(id).cloned();
        let Some(state) = state else {
            return;
        };
        let settings_snapshot = self.settings.borrow().clone();
        if let Some(view) = self.model.borrow().get(id) {
            apply_view_to_progress_window(&state, view, &settings_snapshot);
        }
    }

    fn sync_all_progress_windows(&self) {
        let open_ids: Vec<String> = self.progress_windows.borrow().keys().cloned().collect();
        let settings_snapshot = self.settings.borrow().clone();
        for id in open_ids {
            let view_opt = self.model.borrow().get(&id).cloned();
            match view_opt {
                Some(view) if view.item.status != PersistedStatus::Completed => {
                    if let Some(state) = self.progress_windows.borrow().get(&id).cloned() {
                        apply_view_to_progress_window(&state, &view, &settings_snapshot);
                    }
                }
                _ => {
                    self.close_progress_window(&id);
                }
            }
        }
    }

    fn run_update_download_options(
        self: &Rc<Self>,
        id: &str,
        options: DownloadOptions,
        from_connections_tab: bool,
        success_msg: &'static str,
    ) {
        let show_feedback = move |state: &ProgressWindowState, msg: &str, is_err: bool| {
            let lbl = if from_connections_tab {
                &state.conn_feedback_label
            } else {
                &state.opt_feedback_label
            };
            lbl.remove_css_class("lindm-status-error");
            lbl.remove_css_class("lindm-status-complete");
            lbl.add_css_class(if is_err {
                "lindm-status-error"
            } else {
                "lindm-status-complete"
            });
            lbl.set_text(msg);
            lbl.set_visible(true);
        };

        let Some(client) = self.client.borrow().clone() else {
            if let Some(state) = self.progress_windows.borrow().get(id).cloned() {
                show_feedback(&state, "Not connected to LinDM.", true);
            }
            return;
        };
        if let Some(state) = self.progress_windows.borrow().get(id).cloned() {
            if state.options_in_flight.get() {
                return;
            }
            state.options_in_flight.set(true);
            state.opt_apply_btn.set_sensitive(false);
            state.conn_apply_btn.set_sensitive(false);
        }
        let dl_id = id.to_string();
        let id_done = id.to_string();
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { client.update_download_options(&dl_id, &options).await },
            move |res| {
                let state_opt = ctrl.progress_windows.borrow().get(&id_done).cloned();
                if let Some(ref state) = state_opt {
                    state.options_in_flight.set(false);
                    state.opt_apply_btn.set_sensitive(true);
                    state.conn_apply_btn.set_sensitive(true);
                }
                match res {
                    Ok(Ok(item)) => {
                        let updated_id = item.id.clone();
                        let completed = ctrl.model.borrow_mut().upsert_item(item);
                        if let Some(ref state) = state_opt {
                            if from_connections_tab {
                                state.conn_dirty.set(false);
                            } else {
                                state.options_dirty.set(false);
                            }
                            show_feedback(state, success_msg, false);
                        }
                        ctrl.rebuild_or_update_table();
                        ctrl.update_progress_window(&updated_id);
                        if let Some(done) = completed {
                            ctrl.on_download_completed(&done);
                        }
                    }
                    Ok(Err(err)) => {
                        if let Some(ref state) = state_opt {
                            show_feedback(state, &format!("Save failed: {err}"), true);
                        }
                    }
                    Err(err) => {
                        if let Some(ref state) = state_opt {
                            show_feedback(state, &format!("Save task failed: {err}"), true);
                        }
                    }
                }
            },
        );
    }

    fn close_progress_window(&self, id: &str) {
        let removed = self.progress_windows.borrow_mut().remove(id);
        if let Some(state) = removed {
            if state.window.is_realized() {
                state.window.close();
            } else {
                state.window.destroy();
            }
        }
    }

    fn run_single_pause_resume(self: &Rc<Self>, id: &str, pause: bool) {
        let Some(client) = self.client.borrow().clone() else {
            if let Some(state) = self.progress_windows.borrow().get(id).cloned() {
                state.rpc_in_flight.set(false);
                state.action_error_label.set_text("Not connected to LinDM.");
                state.action_error_label.set_visible(true);
                state
                    .pause_resume_btn
                    .set_sensitive(state.current_status.get() != PersistedStatus::Completed);
            }
            self.set_error_status("Not connected to LinDM.");
            return;
        };
        let dl_id = id.to_string();
        let id_done = id.to_string();
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move {
                if pause {
                    client.pause_download(&dl_id).await
                } else {
                    client.resume_download(&dl_id).await
                }
            },
            move |res| {
                if let Some(state) = ctrl.progress_windows.borrow().get(&id_done).cloned() {
                    state.rpc_in_flight.set(false);
                }
                match res {
                    Ok(Ok(item)) => {
                        let updated_id = item.id.clone();
                        if let Some(state) =
                            ctrl.progress_windows.borrow().get(&updated_id).cloned()
                        {
                            state.action_error_label.set_text("");
                            state.action_error_label.set_visible(false);
                        }
                        let completed = ctrl.model.borrow_mut().upsert_item(item);
                        ctrl.rebuild_or_update_table();
                        ctrl.update_progress_window(&updated_id);
                        if let Some(done) = completed {
                            ctrl.on_download_completed(&done);
                        }
                    }
                    Ok(Err(err)) => {
                        let verb = if pause { "Pause" } else { "Resume" };
                        let msg = format!("{verb} failed: {err}");
                        if let Some(state) = ctrl.progress_windows.borrow().get(&id_done).cloned() {
                            state.action_error_label.set_text(&msg);
                            state.action_error_label.set_visible(true);
                            state.pause_resume_btn.set_sensitive(
                                state.current_status.get() != PersistedStatus::Completed,
                            );
                        }
                        ctrl.set_error_status(&msg);
                    }
                    Err(err) => {
                        let verb = if pause { "Pause" } else { "Resume" };
                        let msg = format!("{verb} task failed: {err}");
                        if let Some(state) = ctrl.progress_windows.borrow().get(&id_done).cloned() {
                            state.action_error_label.set_text(&msg);
                            state.action_error_label.set_visible(true);
                            state.pause_resume_btn.set_sensitive(
                                state.current_status.get() != PersistedStatus::Completed,
                            );
                        }
                        ctrl.set_error_status(&msg);
                    }
                }
            },
        );
    }

    fn open_properties_dialog(self: &Rc<Self>, id: &str) {
        if let Some(existing) = self.properties_dialog.borrow().as_ref() {
            existing.present();
            return;
        }
        let Some(view) = self.model.borrow().get(id).cloned() else {
            return;
        };
        let item = view.item;

        let dialog = Window::builder()
            .title("Download Properties")
            .transient_for(&self.window)
            .modal(true)
            .default_width(540)
            .default_height(420)
            .resizable(true)
            .build();
        attach_dark_class_sync(&dialog);

        let root = GtkBox::new(Orientation::Vertical, 12);
        set_margins(&root, 18);

        let header_lbl = Label::new(Some(&item.filename));
        header_lbl.set_halign(Align::Start);
        header_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        header_lbl.set_tooltip_text(Some(&item.filename));
        header_lbl.add_css_class("lindm-prop-title");
        root.append(&header_lbl);
        root.append(&Separator::new(Orientation::Horizontal));

        let grid = Grid::new();
        grid.set_row_spacing(8);
        grid.set_column_spacing(12);

        let size_text = format_properties_file_size(&item);
        let size_lbl = Label::new(Some(&size_text));
        size_lbl.set_halign(Align::Start);
        size_lbl.set_selectable(true);
        size_lbl.add_css_class("lindm-mono");

        let status_box = GtkBox::new(Orientation::Vertical, 2);
        let status_lbl = Label::new(Some(format_properties_status(&item)));
        if item.status == PersistedStatus::Completed && item.file_missing {
            status_lbl.add_css_class("lindm-status-warning");
        }
        status_lbl.set_halign(Align::Start);
        status_box.append(&status_lbl);
        if item.status == PersistedStatus::Failed {
            if let Some(err) = &item.last_error {
                let err_lbl = Label::new(Some(err));
                err_lbl.set_halign(Align::Start);
                err_lbl.set_wrap(true);
                err_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
                err_lbl.set_max_width_chars(52);
                err_lbl.add_css_class("lindm-status-error");
                status_box.append(&err_lbl);
            }
        }

        let saved_row = GtkBox::new(Orientation::Horizontal, 6);
        saved_row.set_hexpand(true);
        let saved_entry = Entry::new();
        saved_entry.set_text(&item.dest_path.to_string_lossy());
        saved_entry.set_editable(false);
        saved_entry.set_hexpand(true);
        let open_folder_btn = Button::with_label("Open Folder");
        saved_row.append(&saved_entry);
        saved_row.append(&open_folder_btn);
        if item.status == PersistedStatus::Completed {
            let open_file_btn = Button::with_label("Open File");
            open_file_btn.set_sensitive(!item.file_missing);
            let file_path = item.dest_path.clone();
            let rt_file = self.rt.clone();
            open_file_btn.connect_clicked(move |_| open_path_async(&rt_file, file_path.clone()));
            saved_row.append(&open_file_btn);
        }
        {
            let folder_path = parent_folder(&item.dest_path).to_path_buf();
            let rt_folder = self.rt.clone();
            open_folder_btn
                .connect_clicked(move |_| open_path_async(&rt_folder, folder_path.clone()));
        }

        let mut row_idx = 0;
        attach_kv_row(&grid, row_idx, "File Size:", &size_lbl);
        row_idx += 1;
        attach_kv_row(&grid, row_idx, "Status:", &status_box);
        row_idx += 1;
        attach_kv_row(&grid, row_idx, "Saved To:", &saved_row);
        row_idx += 1;

        if let Some(temp_path) = &item.temp_path {
            let temp_entry = Entry::new();
            temp_entry.set_text(&temp_path.to_string_lossy());
            temp_entry.set_editable(false);
            temp_entry.set_hexpand(true);
            attach_kv_row(&grid, row_idx, "Temp Path:", &temp_entry);
            row_idx += 1;
        }

        let url_editable = matches!(
            item.status,
            PersistedStatus::Paused | PersistedStatus::Failed
        );
        let url_row = GtkBox::new(Orientation::Horizontal, 6);
        url_row.set_hexpand(true);
        let url_entry = Entry::new();
        url_entry.set_text(&item.url);
        url_entry.set_editable(url_editable);
        url_entry.set_hexpand(true);
        url_row.append(&url_entry);
        let copy_btn = Button::with_label("Copy");
        let copy_gen = Rc::new(Cell::new(0u64));
        let url_entry_copy = url_entry.downgrade();
        let ctrl_copy = self.clone();
        copy_btn.connect_clicked(move |btn| {
            let Some(entry) = url_entry_copy.upgrade() else {
                return;
            };
            let current_url = entry.text();
            if copy_to_clipboard(&current_url) {
                ctrl_copy.set_transient_status("URL copied to clipboard");
                let gen = copy_gen.get().wrapping_add(1);
                copy_gen.set(gen);
                btn.set_label("Copied");
                let btn_reset = btn.downgrade();
                let gen_check = copy_gen.clone();
                glib::timeout_add_local_once(Duration::from_secs(2), move || {
                    if gen_check.get() == gen {
                        if let Some(b) = btn_reset.upgrade() {
                            b.set_label("Copy");
                        }
                    }
                });
            }
        });
        url_row.append(&copy_btn);
        attach_kv_row(&grid, row_idx, "URL:", &url_row);
        row_idx += 1;

        let url_err_lbl = Label::new(None);
        url_err_lbl.set_halign(Align::Start);
        url_err_lbl.set_wrap(true);
        url_err_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        url_err_lbl.set_max_width_chars(52);
        url_err_lbl.add_css_class("lindm-status-error");
        url_err_lbl.set_visible(false);
        if url_editable {
            grid.attach(&url_err_lbl, 1, row_idx, 1, 1);
            row_idx += 1;
        }

        let referer_val = item
            .referer
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let referer_row = GtkBox::new(Orientation::Horizontal, 6);
        referer_row.set_hexpand(true);
        let referer_entry = Entry::new();
        referer_entry.set_text(referer_val.unwrap_or("-"));
        referer_entry.set_editable(false);
        referer_entry.set_hexpand(true);
        referer_row.append(&referer_entry);
        if let Some(ref_url) = referer_val {
            if validate_download_url(ref_url).is_ok() {
                let show_page_btn = Button::with_label("Show Page");
                let ref_owned = ref_url.to_string();
                let rt_ref = self.rt.clone();
                show_page_btn.connect_clicked(move |_| {
                    let target = ref_owned.clone();
                    rt_ref.spawn(async move {
                        open_http_url(&target).await;
                    });
                });
                referer_row.append(&show_page_btn);
            }
        }
        attach_kv_row(&grid, row_idx, "Page URL:", &referer_row);
        row_idx += 1;

        let added_lbl = Label::new(Some(&format_timestamp_local(item.created_at)));
        added_lbl.set_halign(Align::Start);
        added_lbl.add_css_class("lindm-mono");
        attach_kv_row(&grid, row_idx, "Added On:", &added_lbl);
        row_idx += 1;

        let updated_lbl = Label::new(Some(&format_timestamp_local(item.updated_at)));
        updated_lbl.set_halign(Align::Start);
        updated_lbl.add_css_class("lindm-mono");
        attach_kv_row(&grid, row_idx, "Last Try / Updated:", &updated_lbl);

        let prop_scroller = ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(PolicyType::Never)
            .child(&grid)
            .build();
        root.append(&prop_scroller);
        root.append(&Separator::new(Orientation::Horizontal));

        let footer = GtkBox::new(Orientation::Horizontal, 8);
        footer.set_halign(Align::End);

        let close_btn = Button::with_label(if url_editable { "Cancel" } else { "Close" });
        let dlg_close = dialog.downgrade();
        close_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_close.upgrade() {
                d.close();
            }
        });
        footer.append(&close_btn);

        let save_btn = Button::with_label("Save");
        save_btn.add_css_class("suggested-action");
        save_btn.add_css_class("lindm-primary-btn");
        if url_editable {
            save_btn.set_sensitive(false);
            footer.append(&save_btn);

            let orig_url = item.url.clone();
            let err_lbl_chg = url_err_lbl.downgrade();
            let save_btn_chg = save_btn.downgrade();
            url_entry.connect_changed(move |entry| {
                let (Some(err_lbl), Some(btn)) = (err_lbl_chg.upgrade(), save_btn_chg.upgrade())
                else {
                    return;
                };
                let text = entry.text().trim().to_string();
                if text == orig_url {
                    err_lbl.set_visible(false);
                    btn.set_sensitive(false);
                } else if let Err(err) = validate_download_url(&text) {
                    err_lbl.set_text(&err.to_string());
                    err_lbl.set_visible(true);
                    btn.set_sensitive(false);
                } else {
                    err_lbl.set_visible(false);
                    btn.set_sensitive(true);
                }
            });

            let save_btn_activate = save_btn.downgrade();
            url_entry.connect_activate(move |_| {
                if let Some(btn) = save_btn_activate.upgrade() {
                    if btn.is_sensitive() {
                        btn.emit_clicked();
                    }
                }
            });

            let ctrl_save = self.clone();
            let dl_id = item.id.clone();
            let entry_save = url_entry.downgrade();
            let err_save = url_err_lbl.downgrade();
            let dlg_save = dialog.downgrade();
            let save_btn_click = save_btn.downgrade();
            save_btn.connect_clicked(move |_| {
                let (Some(entry_w), Some(err_w), Some(btn_w)) = (
                    entry_save.upgrade(),
                    err_save.upgrade(),
                    save_btn_click.upgrade(),
                ) else {
                    return;
                };
                let new_url = entry_w.text().trim().to_string();
                if let Err(err) = validate_download_url(&new_url) {
                    err_w.set_text(&err.to_string());
                    err_w.set_visible(true);
                    return;
                }
                let Some(client) = ctrl_save.client.borrow().clone() else {
                    err_w.set_text("Not connected to LinDM.");
                    err_w.set_visible(true);
                    return;
                };
                btn_w.set_sensitive(false);
                let ctrl_done = ctrl_save.clone();
                let dl_id_req = dl_id.clone();
                let err_done = err_save.clone();
                let dlg_done = dlg_save.clone();
                let btn_done = save_btn_click.clone();
                spawn_rt_local(
                    &ctrl_save.rt,
                    async move { client.update_download_url(&dl_id_req, &new_url).await },
                    move |res| match res {
                        Ok(Ok(updated)) => {
                            let updated_id = updated.id.clone();
                            ctrl_done.model.borrow_mut().upsert_item(updated);
                            ctrl_done.rebuild_or_update_table();
                            ctrl_done.update_progress_window(&updated_id);
                            ctrl_done.set_transient_status("Download URL updated");
                            if let Some(d) = dlg_done.upgrade() {
                                d.close();
                            }
                        }
                        Ok(Err(err)) => {
                            if let Some(lbl) = err_done.upgrade() {
                                lbl.set_text(&err.to_string());
                                lbl.set_visible(true);
                            }
                            if let Some(btn) = btn_done.upgrade() {
                                btn.set_sensitive(true);
                            }
                        }
                        Err(err) => {
                            if let Some(lbl) = err_done.upgrade() {
                                lbl.set_text(&format!("Update task failed: {err}"));
                                lbl.set_visible(true);
                            }
                            if let Some(btn) = btn_done.upgrade() {
                                btn.set_sensitive(true);
                            }
                        }
                    },
                );
            });
        }

        root.append(&footer);

        let ctrl_close = self.clone();
        dialog.connect_close_request(move |_| {
            *ctrl_close.properties_dialog.borrow_mut() = None;
            glib::Propagation::Proceed
        });
        *self.properties_dialog.borrow_mut() = Some(dialog.clone());
        dialog.set_child(Some(&root));
        attach_escape_close(&dialog);
        dialog.present();
        if url_editable {
            url_entry.grab_focus();
        } else {
            close_btn.grab_focus();
        }
    }
}

thread_local! {
    static NEXT_ROW_SLOT: Cell<u64> = const { Cell::new(0) };
    static ROW_SLOTS: RefCell<HashMap<String, BoundTransferRow>> = RefCell::new(HashMap::new());
}

fn sort_dir_icon(dir: SortDirection) -> &'static str {
    match dir {
        SortDirection::Asc => "view-sort-ascending-symbolic",
        SortDirection::Desc => "view-sort-descending-symbolic",
    }
}

fn apply_sort_dir_a11y(btn: &Button, dir: SortDirection) {
    let tip = match dir {
        SortDirection::Asc => "Sort direction: Ascending (click to reverse)",
        SortDirection::Desc => "Sort direction: Descending (click to reverse)",
    };
    let label = match dir {
        SortDirection::Asc => "Sort Ascending",
        SortDirection::Desc => "Sort Descending",
    };
    btn.set_tooltip_text(Some(tip));
    btn.update_property(&[gtk4::accessible::Property::Label(label)]);
}

fn attach_kv_row(grid: &Grid, row: i32, key: &str, widget: &impl IsA<gtk4::Widget>) {
    let key_lbl = Label::new(Some(key));
    key_lbl.set_halign(Align::End);
    key_lbl.set_valign(Align::Start);
    key_lbl.add_css_class("lindm-kv-key");
    key_lbl.add_css_class("dim-label");
    let widget_ref: &gtk4::Widget = widget.as_ref();
    widget_ref.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
        key_lbl.upcast_ref()
    ])]);
    if let Some(child) = widget_ref.first_child() {
        if child.is::<Entry>() || child.is::<Label>() {
            child.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
                key_lbl.upcast_ref()
            ])]);
        }
    }
    grid.attach(&key_lbl, 0, row, 1, 1);
    grid.attach(widget, 1, row, 1, 1);
}

fn progress_window_determinate_fraction(view: &DownloadView) -> Option<f64> {
    if view.verifying {
        return None;
    }
    if view.item.total_bytes.is_none_or(|t| t == 0) {
        return None;
    }
    view.progress_fraction()
}

fn format_remove_single_subtitle(view: &DownloadView) -> String {
    let status = if view.verifying {
        "Verifying"
    } else {
        match view.item.status {
            PersistedStatus::Downloading => "Downloading",
            PersistedStatus::Queued => "Queued",
            PersistedStatus::Paused => "Paused",
            PersistedStatus::Completed => "Completed",
            PersistedStatus::Failed => "Failed",
        }
    };
    let size = format_row_size_slot(view);
    if size.is_empty() {
        status.to_string()
    } else {
        format!("{status} · {size}")
    }
}

fn remove_consequence_copy(
    mode: RemoveMode,
    total: usize,
    completed_total: usize,
    completed_present: usize,
    has_incomplete: bool,
) -> (String, bool) {
    match mode {
        RemoveMode::RemoveFromList => {
            if !has_incomplete {
                let text = if total == 1 {
                    "Removes the entry from your download list. The downloaded file on disk will be kept."
                } else {
                    "Removes these entries from your download list. Downloaded files on disk will be kept."
                };
                (text.to_string(), false)
            } else if completed_total == 0 {
                let text = if total == 1 {
                    "Stops any active transfer, deletes partial (.part) data, and removes the entry from your download list."
                } else {
                    "Stops any active transfers, deletes partial (.part) data, and removes these entries from your download list."
                };
                (text.to_string(), true)
            } else {
                (
                    "Active or paused transfers will be stopped and partial (.part) data deleted. Completed files on disk will be kept."
                        .to_string(),
                    true,
                )
            }
        }
        RemoveMode::DeleteFileKeepHistory => {
            let text = if has_incomplete {
                "Permanent: deletes completed file(s) from disk while keeping history marked File missing. Active or paused downloads in this selection are not affected."
            } else if completed_present == 1 {
                "Permanent: deletes the completed file from disk. The history entry stays in the list marked File missing."
            } else {
                "Permanent: deletes the completed files from disk. History entries stay in the list marked File missing."
            };
            (text.to_string(), true)
        }
        RemoveMode::RemoveAndDeleteFile => {
            let text = if has_incomplete {
                "Permanent: removes selected entries from your list and deletes completed file(s) from disk. Active or paused downloads will also be stopped and partial (.part) data deleted."
            } else if total == 1 {
                "Permanent: removes the entry from your list and deletes the completed file from disk."
            } else {
                "Permanent: removes these entries from your list and deletes the completed files from disk."
            };
            (text.to_string(), true)
        }
    }
}

fn create_progress_conn_row() -> ProgressConnRow {
    let container = GtkBox::new(Orientation::Horizontal, 8);
    container.add_css_class("lindm-conn-row");
    container.set_hexpand(true);
    container.set_valign(Align::Center);

    let id_label = Label::new(None);
    id_label.set_halign(Align::Start);
    id_label.set_width_request(52);
    id_label.add_css_class("lindm-numeric");
    id_label.add_css_class("lindm-row-meta");

    let range_label = Label::new(None);
    range_label.set_halign(Align::Start);
    range_label.set_width_request(128);
    range_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    range_label.add_css_class("dim-label");
    range_label.add_css_class("lindm-numeric");
    range_label.add_css_class("lindm-row-meta");

    let progress_bar = ProgressBar::new();
    progress_bar.add_css_class("lindm-conn-progress");
    progress_bar.set_hexpand(true);
    progress_bar.set_valign(Align::Center);
    progress_bar.set_width_request(56);

    let downloaded_label = Label::new(None);
    downloaded_label.set_halign(Align::End);
    downloaded_label.set_width_request(126);
    downloaded_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    downloaded_label.add_css_class("lindm-numeric");
    downloaded_label.add_css_class("lindm-row-meta");

    let speed_label = Label::new(None);
    speed_label.set_halign(Align::End);
    speed_label.set_width_request(68);
    speed_label.add_css_class("lindm-numeric");
    speed_label.add_css_class("lindm-row-meta");

    let status_label = Label::new(None);
    status_label.set_halign(Align::End);
    status_label.set_width_request(48);
    status_label.add_css_class("lindm-row-meta");

    container.append(&id_label);
    container.append(&range_label);
    container.append(&progress_bar);
    container.append(&downloaded_label);
    container.append(&speed_label);
    container.append(&status_label);

    ProgressConnRow {
        container,
        id_label,
        range_label,
        progress_bar,
        downloaded_label,
        speed_label,
        status_label,
    }
}

fn apply_view_to_progress_window(
    state: &ProgressWindowState,
    view: &DownloadView,
    settings: &Settings,
) {
    let title = format_progress_window_title(view);
    if state.window.title().as_deref() != Some(title.as_str()) {
        state.window.set_title(Some(&title));
    }
    if state.filename_label.text().as_str() != view.item.filename {
        state.filename_label.set_text(&view.item.filename);
    }
    if state.filename_label.tooltip_text().as_deref() != Some(view.item.filename.as_str()) {
        state
            .filename_label
            .set_tooltip_text(Some(&view.item.filename));
    }
    if state.url_label.text().as_str() != view.item.url {
        state.url_label.set_text(&view.item.url);
    }
    if state.url_label.tooltip_text().as_deref() != Some(view.item.url.as_str()) {
        state.url_label.set_tooltip_text(Some(&view.item.url));
    }

    let (badge_text, badge_class) = if view.verifying {
        ("Verifying", "lindm-pill-downloading")
    } else {
        match view.item.status {
            PersistedStatus::Downloading => ("Downloading", "lindm-pill-downloading"),
            PersistedStatus::Queued => ("Queued", "lindm-pill-neutral"),
            PersistedStatus::Paused => ("Paused", "lindm-pill-neutral"),
            PersistedStatus::Completed => ("Completed", "lindm-pill-complete"),
            PersistedStatus::Failed => ("Failed", "lindm-pill-error"),
        }
    };
    state.status_badge.set_text(badge_text);
    for cls in [
        "lindm-pill-downloading",
        "lindm-pill-neutral",
        "lindm-pill-complete",
        "lindm-pill-error",
    ] {
        state.status_badge.remove_css_class(cls);
    }
    state.status_badge.add_css_class(badge_class);

    if view.item.status == PersistedStatus::Failed {
        if let Some(err) = view.item.last_error.as_deref().filter(|s| !s.is_empty()) {
            state.error_detail_label.set_text(err);
            state.error_detail_label.set_visible(true);
        } else {
            state.error_detail_label.set_visible(false);
        }
    } else {
        state.error_detail_label.set_visible(false);
    }

    let det_frac = progress_window_determinate_fraction(view);
    let transferred = match view.item.total_bytes.filter(|&t| t > 0) {
        Some(total) => format!(
            "{} of {}",
            format_bytes_precise(view.item.downloaded_bytes),
            format_bytes_precise(total)
        ),
        None => format_bytes_precise(view.item.downloaded_bytes),
    };
    state.downloaded_label.set_text(&transferred);

    if let Some(frac) = det_frac {
        state
            .percent_label
            .set_text(&format!("{:.1}%", (frac * 100.0).clamp(0.0, 100.0)));
        state.percent_label.set_visible(true);
        state.progress_bar.set_fraction(frac);
    } else if is_pausable_status(view.item.status) || view.verifying {
        state.percent_label.set_text("");
        state.percent_label.set_visible(false);
        state.progress_bar.pulse();
    } else {
        state.percent_label.set_text("");
        state.percent_label.set_visible(false);
        state.progress_bar.set_fraction(0.0);
    }
    state.progress_bar.remove_css_class("lindm-inline-paused");
    state.progress_bar.remove_css_class("lindm-inline-complete");
    if view.item.status == PersistedStatus::Paused {
        state.progress_bar.add_css_class("lindm-inline-paused");
    } else if view.item.status == PersistedStatus::Completed {
        state.progress_bar.add_css_class("lindm-inline-complete");
    }

    let speed_text = if view.item.status == PersistedStatus::Downloading && view.speed_bps > 0 {
        state.speed_label.add_css_class("lindm-status-downloading");
        format_speed_precise(view.speed_bps)
    } else {
        state
            .speed_label
            .remove_css_class("lindm-status-downloading");
        "-".to_string()
    };
    state.speed_label.set_text(&speed_text);

    let eta_text = if view.item.status == PersistedStatus::Downloading {
        format_eta_verbose(view.eta_seconds)
    } else {
        "-".to_string()
    };
    state.eta_label.set_text(&eta_text);

    state
        .resumable_label
        .set_text(if view.item.resumable { "Yes" } else { "No" });
    state
        .connections_label
        .set_text(&format!("{} active", view.active_connections()));

    // Unified single-line segments bar header & render payload
    let slices = segment_bar_slices(&view.item.segments, view.item.total_bytes);
    if slices.is_empty() {
        if view.item.total_bytes.filter(|&t| t > 0).is_none() {
            state
                .segments_title_label
                .set_text("Segments: Single-stream");
            state
                .segments_summary_label
                .set_text("Unknown total size (indeterminate)");
        } else {
            state.segments_title_label.set_text("Segments: 1");
            state
                .segments_summary_label
                .set_text(if view.item.resumable {
                    "Single-stream · Resumable"
                } else {
                    "Single-stream"
                });
        }
    } else {
        state
            .segments_title_label
            .set_text(&format!("Segments: {}", slices.len()));
        let active_cnt = view.active_connections();
        let done_cnt = slices.iter().filter(|s| s.completed).count();
        let summary = if view.item.status == PersistedStatus::Downloading {
            format!("{active_cnt} active · {done_cnt}/{} done", slices.len())
        } else if view.item.resumable {
            format!("{done_cnt}/{} done · Resumable", slices.len())
        } else {
            format!("{done_cnt}/{} done", slices.len())
        };
        state.segments_summary_label.set_text(&summary);
    }
    *state.segments_data.borrow_mut() = ProgressSegmentsRenderData {
        segments: view.item.segments.clone(),
        total_bytes: view.item.total_bytes,
        status: view.item.status,
        verifying: view.verifying,
    };
    state.segment_strip.queue_draw();

    // Update destination path & Options tab (skip overwriting inputs while user is editing)
    *state.current_dest_path.borrow_mut() = view.item.dest_path.clone();
    *state.current_options.borrow_mut() = view.item.options.clone();
    let dest_str = view.item.dest_path.to_string_lossy();
    if state.opt_dest_label.text().as_str() != dest_str.as_ref() {
        state.opt_dest_label.set_text(&dest_str);
        state.opt_dest_label.set_tooltip_text(Some(&dest_str));
    }
    let global_speed_desc = if settings.general.bandwidth_limit_kbps > 0 {
        format!(
            "0 or off inherits global limit ({} KB/s). Applies live.",
            settings.general.bandwidth_limit_kbps
        )
    } else {
        "0 or off inherits global limit (Unlimited). Applies live.".to_string()
    };
    state.opt_speed_hint.set_text(&global_speed_desc);
    state
        .opt_proxy_note
        .set_text(if view.item.status == PersistedStatus::Downloading {
            "Applies on next reconnect or resume."
        } else {
            "Applies when starting or resuming this download."
        });

    if !state.options_dirty.get() {
        state.options_syncing.set(true);
        let limit = view.item.options.bandwidth_limit_kbps;
        state.opt_speed_enable.set_active(limit.is_some());
        state.opt_speed_spin.set_sensitive(limit.is_some());
        state.opt_speed_spin.set_value(limit.unwrap_or(0) as f64);

        let (dd_idx, host, port, needs_addr) = match &view.item.options.proxy {
            None => (0u32, "", 8080u16, false),
            Some(p) => match p.mode {
                ProxyMode::None => (1, "", 8080, false),
                ProxyMode::Http => (2, p.host.as_str(), p.port.max(1), true),
                ProxyMode::Socks5 => (3, p.host.as_str(), p.port.max(1), true),
            },
        };
        state.opt_proxy_dropdown.set_selected(dd_idx);
        if state.opt_proxy_host.text().as_str() != host {
            state.opt_proxy_host.set_text(host);
        }
        state.opt_proxy_port.set_value(f64::from(port));
        state.opt_proxy_host.set_sensitive(needs_addr);
        state.opt_proxy_port.set_sensitive(needs_addr);
        state
            .opt_open_folder_check
            .set_active(view.item.options.open_folder_on_complete);
        state.options_syncing.set(false);
    }

    // Connections tab controls & live per-connection rows
    state.conn_use_global_check.set_label(Some(&format!(
        "Use global default ({})",
        settings.general.max_connections
    )));
    if !state.conn_dirty.get() {
        state.conn_syncing.set(true);
        let override_conns = view.item.options.max_connections;
        state
            .conn_use_global_check
            .set_active(override_conns.is_none());
        state.conn_max_spin.set_sensitive(override_conns.is_some());
        state.conn_max_spin.set_value(f64::from(
            override_conns.unwrap_or(settings.general.max_connections),
        ));
        state.conn_syncing.set(false);
    }

    if let Some(cap) = view.item.adaptive_concurrency_cap {
        state.adaptive_notice_label.set_text(&format!(
            "Adaptive limit active: mirror rate-limited concurrency to {cap} connections."
        ));
        state.adaptive_notice_box.set_visible(true);
    } else {
        state.adaptive_notice_box.set_visible(false);
    }

    let mut sorted_segs = view.item.segments.clone();
    sorted_segs.sort_by_key(|s| (s.start_byte, s.segment_id));
    let mut rows = state.conn_rows.borrow_mut();
    if sorted_segs.is_empty() {
        state.conn_empty_label.set_visible(true);
        for row in rows.iter() {
            row.container.set_visible(false);
        }
    } else {
        state.conn_empty_label.set_visible(false);
        while rows.len() < sorted_segs.len() {
            let row = create_progress_conn_row();
            state.conn_list_box.append(&row.container);
            rows.push(row);
        }
        for (idx, seg) in sorted_segs.iter().enumerate() {
            let row = &rows[idx];
            row.container.set_visible(true);
            row.id_label
                .set_text(&format!("Conn #{}", seg.segment_id + 1));
            let span = seg.end_byte.saturating_sub(seg.start_byte);
            let done = seg.written_byte.saturating_sub(seg.start_byte);
            if span > 0 {
                row.range_label.set_text(&format!(
                    "{} - {}",
                    format_bytes(seg.start_byte),
                    format_bytes(seg.end_byte)
                ));
                row.downloaded_label.set_text(&format!(
                    "{} / {}",
                    format_bytes(done),
                    format_bytes(span)
                ));
                row.progress_bar.set_fraction(segment_fraction(seg));
            } else {
                row.range_label.set_text("Stream");
                row.downloaded_label.set_text(&format_bytes(done));
                row.progress_bar
                    .set_fraction(if seg.completed { 1.0 } else { 0.0 });
            }
            if seg.completed {
                row.progress_bar.add_css_class("lindm-conn-done");
            } else {
                row.progress_bar.remove_css_class("lindm-conn-done");
            }
            let seg_speed = view
                .segment_speeds
                .get(&seg.segment_id)
                .copied()
                .unwrap_or(0);
            if view.item.status == PersistedStatus::Downloading && !seg.completed && seg_speed > 0 {
                row.speed_label.set_text(&format_speed(seg_speed));
            } else {
                row.speed_label.set_text("-");
            }
            let seg_status = if seg.completed {
                "Done"
            } else {
                match view.item.status {
                    PersistedStatus::Downloading => {
                        if done > 0 || seg_speed > 0 {
                            "Active"
                        } else {
                            "Waiting"
                        }
                    }
                    PersistedStatus::Queued => "Queued",
                    PersistedStatus::Paused => "Paused",
                    PersistedStatus::Failed => "Failed",
                    PersistedStatus::Completed => "Done",
                }
            };
            row.status_label.set_text(seg_status);
        }
        for row in rows.iter().skip(sorted_segs.len()) {
            row.container.set_visible(false);
        }
    }

    state.current_status.set(view.item.status);
    let in_flight = state.rpc_in_flight.get();
    match view.item.status {
        PersistedStatus::Downloading | PersistedStatus::Queued => {
            state.pause_resume_btn.set_label("Pause");
            state.pause_resume_btn.set_sensitive(!in_flight);
        }
        PersistedStatus::Paused | PersistedStatus::Failed => {
            state.pause_resume_btn.set_label("Resume");
            state.pause_resume_btn.set_sensitive(!in_flight);
        }
        PersistedStatus::Completed => {
            state.pause_resume_btn.set_label("Completed");
            state.pause_resume_btn.set_sensitive(false);
        }
    }
}

fn schedule_layout_save(
    config_dir: PathBuf,
    prefs: Rc<RefCell<UiLayoutPrefs>>,
    source_slot: Rc<RefCell<Option<glib::SourceId>>>,
) {
    if let Some(prev) = source_slot.borrow_mut().take() {
        prev.remove();
    }
    let slot_done = source_slot.clone();
    let id = glib::timeout_add_local_once(LAYOUT_SAVE_DEBOUNCE, move || {
        *slot_done.borrow_mut() = None;
        let snapshot = *prefs.borrow();
        let _ = save_ui_layout(&config_dir, &snapshot);
    });
    *source_slot.borrow_mut() = Some(id);
}

fn middle_truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars < 5 {
        return text.to_string();
    }
    let head = (max_chars - 1) / 2;
    let tail = max_chars - 1 - head;
    let prefix: String = text.chars().take(head).collect();
    let suffix: String = text.chars().skip(count - tail).collect();
    format!("{prefix}…{suffix}")
}

fn make_icon_text_button(icon_name: &str, text: &str) -> (Button, Label) {
    let content = GtkBox::new(Orientation::Horizontal, 6);
    content.set_valign(Align::Center);
    content.set_halign(Align::Center);
    let icon = Image::from_icon_name(icon_name);
    icon.set_pixel_size(14);
    icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
    let label = Label::new(Some(text));
    content.append(&icon);
    content.append(&label);
    let btn = Button::new();
    btn.set_child(Some(&content));
    (btn, label)
}

fn icon_name_for_filename(filename: &str) -> &'static str {
    let Some((_, ext)) = filename.rsplit_once('.') else {
        return "text-x-generic-symbolic";
    };
    if ext.eq_ignore_ascii_case("iso")
        || ext.eq_ignore_ascii_case("img")
        || ext.eq_ignore_ascii_case("dmg")
    {
        "media-optical-symbolic"
    } else if ext.eq_ignore_ascii_case("zip")
        || ext.eq_ignore_ascii_case("tar")
        || ext.eq_ignore_ascii_case("gz")
        || ext.eq_ignore_ascii_case("xz")
        || ext.eq_ignore_ascii_case("bz2")
        || ext.eq_ignore_ascii_case("zst")
        || ext.eq_ignore_ascii_case("7z")
        || ext.eq_ignore_ascii_case("rar")
        || ext.eq_ignore_ascii_case("deb")
        || ext.eq_ignore_ascii_case("rpm")
    {
        "package-x-generic-symbolic"
    } else if ext.eq_ignore_ascii_case("mp4")
        || ext.eq_ignore_ascii_case("mkv")
        || ext.eq_ignore_ascii_case("webm")
        || ext.eq_ignore_ascii_case("mov")
        || ext.eq_ignore_ascii_case("avi")
    {
        "video-x-generic-symbolic"
    } else if ext.eq_ignore_ascii_case("mp3")
        || ext.eq_ignore_ascii_case("flac")
        || ext.eq_ignore_ascii_case("wav")
        || ext.eq_ignore_ascii_case("ogg")
        || ext.eq_ignore_ascii_case("m4a")
    {
        "audio-x-generic-symbolic"
    } else if ext.eq_ignore_ascii_case("png")
        || ext.eq_ignore_ascii_case("jpg")
        || ext.eq_ignore_ascii_case("jpeg")
        || ext.eq_ignore_ascii_case("webp")
        || ext.eq_ignore_ascii_case("svg")
        || ext.eq_ignore_ascii_case("gif")
    {
        "image-x-generic-symbolic"
    } else if ext.eq_ignore_ascii_case("pdf")
        || ext.eq_ignore_ascii_case("doc")
        || ext.eq_ignore_ascii_case("docx")
        || ext.eq_ignore_ascii_case("odt")
        || ext.eq_ignore_ascii_case("epub")
    {
        "x-office-document-symbolic"
    } else if ext.eq_ignore_ascii_case("exe")
        || ext.eq_ignore_ascii_case("msi")
        || ext.eq_ignore_ascii_case("appimage")
        || ext.eq_ignore_ascii_case("bin")
        || ext.eq_ignore_ascii_case("sh")
    {
        "application-x-executable-symbolic"
    } else {
        "text-x-generic-symbolic"
    }
}

fn reset_status_bar_widget(bar: &ProgressBar) {
    bar.set_visible(false);
    bar.set_fraction(0.0);
    bar.remove_css_class("lindm-inline-paused");
}

fn create_segment_row() -> SegmentRowWidgets {
    let container = GtkBox::new(Orientation::Horizontal, 8);
    container.set_valign(Align::Center);

    let id_label = Label::new(None);
    id_label.set_halign(Align::Start);
    id_label.set_width_chars(8);
    id_label.add_css_class("lindm-numeric");

    let range_label = Label::new(None);
    range_label.set_halign(Align::Start);
    range_label.set_width_chars(22);
    range_label.add_css_class("dim-label");
    range_label.add_css_class("lindm-numeric");

    let progress_bar = ProgressBar::new();
    progress_bar.set_hexpand(true);
    progress_bar.set_valign(Align::Center);
    progress_bar.add_css_class("lindm-seg-progress");
    progress_bar.add_css_class("lindm-inline-progress");

    let detail_label = Label::new(None);
    detail_label.set_halign(Align::End);
    detail_label.set_width_chars(16);
    detail_label.add_css_class("lindm-numeric");

    container.append(&id_label);
    container.append(&range_label);
    container.append(&progress_bar);
    container.append(&detail_label);

    SegmentRowWidgets {
        container,
        id_label,
        range_label,
        progress_bar,
        detail_label,
    }
}

fn apply_segment_to_row(w: &SegmentRowWidgets, seg: &SegmentSnapshot) {
    w.id_label
        .set_text(&format!("Conn #{}", seg.segment_id + 1));

    let range_text = if seg.end_byte > seg.start_byte {
        format!(
            "{} - {}",
            format_bytes(seg.start_byte),
            format_bytes(seg.end_byte)
        )
    } else {
        format!("{} - stream", format_bytes(seg.start_byte))
    };
    w.range_label.set_text(&range_text);

    let frac = segment_fraction(seg);
    w.progress_bar.set_fraction(frac);

    let done = seg.written_byte.saturating_sub(seg.start_byte);
    let detail = if seg.completed {
        format!("{} · Done", format_bytes(done))
    } else if seg.end_byte > seg.start_byte {
        format!("{:.0}% ({})", frac * 100.0, format_bytes(done))
    } else {
        format!("{} · Active", format_bytes(done))
    };
    w.detail_label.set_text(&detail);
}

fn show_completion_dialog<F>(
    app: &Application,
    parent: &Window,
    item: &DownloadItem,
    rt: Arc<tokio::runtime::Runtime>,
    on_never_show: F,
) -> Window
where
    F: Fn() + 'static,
{
    let mut builder = Window::builder()
        .application(app)
        .title("Download Complete")
        .modal(false)
        .default_width(420)
        .resizable(false);
    if parent.is_visible() {
        builder = builder.transient_for(parent);
    }
    let dialog = builder.build();
    attach_dark_class_sync(&dialog);
    let window_group = isolate_window_in_group(&dialog);

    let root = GtkBox::new(Orientation::Vertical, 10);
    set_margins(&root, 18);

    let title = Label::new(Some(&item.filename));
    title.set_halign(Align::Start);
    title.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    title.set_max_width_chars(52);
    title.set_tooltip_text(Some(&item.filename));
    title.add_css_class("lindm-prop-title");

    let detail = Label::new(Some(&completion_dialog_subtitle(item)));
    detail.set_halign(Align::Start);
    detail.set_wrap(true);
    detail.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    detail.set_max_width_chars(52);
    detail.add_css_class("dim-label");

    let never_show_cb = CheckButton::with_label("Never show this again");
    never_show_cb.set_halign(Align::Start);

    root.append(&title);
    root.append(&detail);
    root.append(&never_show_cb);
    root.append(&Separator::new(Orientation::Horizontal));

    let actions = GtkBox::new(Orientation::Horizontal, 8);
    actions.set_halign(Align::End);

    let close_btn = Button::with_label("Close");
    let open_folder_btn = Button::with_label("Open Folder");
    let open_file_btn = Button::with_label("Open File");
    open_file_btn.add_css_class("suggested-action");
    open_file_btn.add_css_class("lindm-primary-btn");

    actions.append(&close_btn);
    actions.append(&open_folder_btn);
    actions.append(&open_file_btn);
    root.append(&actions);

    dialog.set_child(Some(&root));

    let handled_close = Cell::new(false);
    let cb_close = never_show_cb.downgrade();
    let group_holder = RefCell::new(Some(window_group));
    dialog.connect_close_request(move |_| {
        let _ = group_holder.borrow_mut().take();
        if !handled_close.replace(true) && cb_close.upgrade().is_some_and(|cb| cb.is_active()) {
            on_never_show();
        }
        glib::Propagation::Proceed
    });

    let file_path = item.dest_path.clone();
    let dlg_open_file = dialog.downgrade();
    let rt_file = rt.clone();
    open_file_btn.connect_clicked(move |_| {
        open_path_async(&rt_file, file_path.clone());
        if let Some(d) = dlg_open_file.upgrade() {
            d.close();
        }
    });

    let folder_path = parent_folder(&item.dest_path).to_path_buf();
    let dlg_open_folder = dialog.downgrade();
    open_folder_btn.connect_clicked(move |_| {
        open_path_async(&rt, folder_path.clone());
        if let Some(d) = dlg_open_folder.upgrade() {
            d.close();
        }
    });

    let dlg_close = dialog.downgrade();
    close_btn.connect_clicked(move |_| {
        if let Some(d) = dlg_close.upgrade() {
            d.close();
        }
    });

    dialog.set_default_widget(Some(&open_file_btn));
    attach_escape_close(&dialog);
    dialog.present();
    open_file_btn.grab_focus();
    dialog
}

#[doc(hidden)]
pub fn exercise_progress_window_open_and_close(endpoint: DaemonEndpoint) -> anyhow::Result<()> {
    let app = Application::builder()
        .flags(ApplicationFlags::NON_UNIQUE)
        .build();
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
    );
    let ctrl = UiController::new(&app, endpoint, rt);
    let sample = |id: &str| DownloadItem {
        id: id.to_string(),
        url: "https://example.com/file.bin".to_string(),
        referer: None,
        filename: format!("{id}.bin"),
        dest_path: PathBuf::from(format!("/tmp/{id}.bin")),
        temp_path: None,
        category: None,
        resumable: true,
        created_at: 1,
        updated_at: 1,
        status: PersistedStatus::Downloading,
        downloaded_bytes: 512,
        total_bytes: Some(1024),
        speed_bps: 128,
        active_workers: 1,
        segments: Vec::new(),
        last_error: None,
        file_missing: false,
        options: DownloadOptions::default(),
        adaptive_concurrency_cap: None,
    };
    ctrl.model.borrow_mut().upsert_item(sample("dl-realized"));
    ctrl.model.borrow_mut().upsert_item(sample("dl-unrealized"));

    ctrl.open_or_focus_progress_window("dl-realized");
    let realized_win = ctrl
        .progress_windows
        .borrow()
        .get("dl-realized")
        .map(|s| s.window.clone())
        .ok_or_else(|| anyhow::anyhow!("expected dl-realized progress window"))?;
    gtk4::prelude::WidgetExt::realize(&realized_win);
    if !realized_win.is_realized() {
        anyhow::bail!("expected dl-realized progress window to be realized");
    }
    ctrl.close_progress_window("dl-realized");
    if ctrl.progress_windows.borrow().contains_key("dl-realized") {
        anyhow::bail!("dl-realized was not removed from progress_windows");
    }

    ctrl.open_or_focus_progress_window("dl-unrealized");
    let unrealized_win = ctrl
        .progress_windows
        .borrow()
        .get("dl-unrealized")
        .map(|s| s.window.clone())
        .ok_or_else(|| anyhow::anyhow!("expected dl-unrealized progress window"))?;
    gtk4::prelude::WidgetExt::unrealize(&unrealized_win);
    ctrl.close_progress_window("dl-unrealized");
    let ctx = glib::MainContext::default();
    while ctx.pending() {
        ctx.iteration(false);
    }
    if unrealized_win.is_visible() {
        anyhow::bail!("unrealized progress window must stay closed after idle flush");
    }
    ctrl.window.destroy();
    Ok(())
}

#[doc(hidden)]
pub fn exercise_transfer_list_and_redesign_lifecycle(
    endpoint: DaemonEndpoint,
) -> anyhow::Result<()> {
    let app = Application::builder()
        .flags(ApplicationFlags::NON_UNIQUE)
        .build();
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
    );
    let ctrl = UiController::new(&app, endpoint.clone(), rt);

    let make_item =
        |id: &str, name: &str, size: u64, status: PersistedStatus, ts: i64| DownloadItem {
            id: id.to_string(),
            url: format!("https://example.com/{name}"),
            referer: None,
            filename: name.to_string(),
            dest_path: PathBuf::from(format!("/tmp/{name}")),
            temp_path: None,
            category: None,
            resumable: true,
            created_at: ts,
            updated_at: ts,
            status,
            downloaded_bytes: size / 2,
            total_bytes: Some(size),
            speed_bps: if status == PersistedStatus::Downloading {
                2_048_000
            } else {
                0
            },
            active_workers: usize::from(status == PersistedStatus::Downloading),
            segments: Vec::new(),
            last_error: (status == PersistedStatus::Failed)
                .then(|| "HTTP 503 Service Unavailable".to_string()),
            file_missing: false,
            options: DownloadOptions::default(),
            adaptive_concurrency_cap: None,
        };

    ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(vec![
        make_item("a", "zebra.iso", 1000, PersistedStatus::Completed, 100),
        make_item("b", "alpha.tar.gz", 5000, PersistedStatus::Downloading, 200),
        make_item("c", "paused.zip", 4000, PersistedStatus::Paused, 150),
        make_item("d", "broken.bin", 2000, PersistedStatus::Failed, 180),
    ]));
    ctrl.window.present();
    let ctx = glib::MainContext::default();
    while ctx.pending() {
        ctx.iteration(false);
    }

    assert_eq!(
        ctrl.table_stack.visible_child_name().as_deref(),
        Some("list")
    );
    assert_eq!(ctrl.selection_model.n_items(), 4);
    assert!(ctrl.header_throughput_box.is_visible());
    assert!(ctrl.header_speed_label.text().starts_with("↓ "));
    assert_eq!(ctrl.header_active_label.text().as_str(), "· 1 active");
    assert_eq!(ctrl.nav_buttons[0].count_label.text().as_str(), "4");
    assert_eq!(ctrl.nav_buttons[1].count_label.text().as_str(), "1");
    assert_eq!(ctrl.nav_buttons[2].count_label.text().as_str(), "1");
    assert_eq!(ctrl.nav_buttons[3].count_label.text().as_str(), "1");
    assert_eq!(ctrl.nav_buttons[4].count_label.text().as_str(), "1");

    // Verify P3 inline progress bar semantics on bound transfer rows.
    let bound = ctrl.bound_rows.borrow();
    if let Some(active_row) = bound.get("b") {
        assert!(active_row.progress_bar.is_visible());
        assert!(!active_row.progress_bar.has_css_class("lindm-inline-paused"));
    }
    if let Some(paused_row) = bound.get("c") {
        assert!(paused_row.progress_bar.is_visible());
        assert!(paused_row.progress_bar.has_css_class("lindm-inline-paused"));
    }
    if let Some(done_row) = bound.get("a") {
        assert!(!done_row.progress_bar.is_visible());
    }
    if let Some(fail_row) = bound.get("d") {
        assert!(!fail_row.progress_bar.is_visible());
    }
    drop(bound);

    // Queue filter switching narrows visible rows cleanly.
    ctrl.nav_buttons[1].button.set_active(true);
    assert_eq!(ctrl.selection_model.n_items(), 1);
    assert_eq!(ctrl.view_title_label.text().as_str(), "Active");
    ctrl.nav_buttons[0].button.set_active(true);
    assert_eq!(ctrl.selection_model.n_items(), 4);

    // Sort selector & direction reversal work and persist cleanly.
    let visible_ids = |c: &UiController| -> Vec<String> {
        (0..c.selection_model.n_items())
            .filter_map(|i| {
                c.selection_model
                    .item(i)
                    .and_downcast::<StringObject>()
                    .map(|s| s.string().to_string())
            })
            .collect()
    };
    ctrl.apply_sort_selection(SortColumn::FileName, SortDirection::Asc, true);
    assert_eq!(visible_ids(&ctrl), vec!["b", "d", "c", "a"]);
    ctrl.apply_sort_selection(SortColumn::FileName, SortDirection::Desc, true);
    assert_eq!(visible_ids(&ctrl), vec!["a", "c", "d", "b"]);

    // Responsive narrow width <= 780px collapses rail to 56px; wider restores 224px.
    ctrl.sync_rail_for_window_width(780);
    assert!(ctrl.rail_is_compact.get());
    assert_eq!(ctrl.rail_box.width_request(), RAIL_COMPACT_WIDTH);
    for nav in &ctrl.nav_buttons {
        assert_eq!(nav.inner_row.halign(), Align::Center);
    }
    assert_eq!(ctrl.settings_nav_inner.halign(), Align::Center);
    ctrl.sync_rail_for_window_width(980);
    assert!(!ctrl.rail_is_compact.get());
    assert_eq!(ctrl.rail_box.width_request(), RAIL_EXPANDED_WIDTH);
    for nav in &ctrl.nav_buttons {
        assert_eq!(nav.inner_row.halign(), Align::Fill);
    }
    assert_eq!(ctrl.settings_nav_inner.halign(), Align::Fill);

    // Inline Settings opens inside workspace_stack (not a modal window) and reverts preview theme on close.
    let fake_client = DaemonClient::with_token(endpoint, "a".repeat(64))?;
    *ctrl.client.borrow_mut() = Some(fake_client);
    ctrl.open_settings_on_tab(SettingsTab::General);
    assert!(ctrl.is_settings_open());
    assert!(ctrl.active_modal_window().is_none());
    ctrl.close_inline_settings();
    assert!(!ctrl.is_settings_open());

    // Verify search filter & empty-match recovery.
    ctrl.search_entry.set_text("no-such-file");
    assert_eq!(ctrl.selection_model.n_items(), 0);
    assert_eq!(
        ctrl.table_stack.visible_child_name().as_deref(),
        Some("empty")
    );
    ctrl.search_entry.set_text("");
    assert_eq!(ctrl.selection_model.n_items(), 4);

    ctrl.window.destroy();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_download_item(id: &str) -> DownloadItem {
        DownloadItem {
            id: id.to_string(),
            url: "https://example.com/archive.tar.gz".to_string(),
            filename: format!("{id}.tar.gz"),
            dest_path: PathBuf::from(format!("/tmp/{id}.tar.gz")),
            category: None,
            referer: None,
            resumable: true,
            temp_path: Some(PathBuf::from(format!("/tmp/{id}.tar.gz.part"))),
            created_at: 1,
            updated_at: 1,
            status: PersistedStatus::Downloading,
            downloaded_bytes: 512,
            total_bytes: Some(1024),
            speed_bps: 128,
            active_workers: 1,
            segments: Vec::new(),
            last_error: None,
            file_missing: false,
            options: DownloadOptions::default(),
            adaptive_concurrency_cap: None,
        }
    }

    #[test]
    fn tray_toggle_window_does_not_hide_parent_while_modal_is_open() -> anyhow::Result<()> {
        crate::run_on_gtk_thread(|| {
            let app = Application::builder()
                .flags(ApplicationFlags::NON_UNIQUE)
                .build();
            let endpoint = DaemonEndpoint {
                port: 1,
                config_dir: PathBuf::from("/tmp/lindm-test-e08"),
                daemon_bin: None,
            };
            let rt = Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?,
            );
            let ctrl = UiController::new(&app, endpoint, rt);
            assert_eq!(ctrl.window.width_request(), NARROW_RAIL_BREAKPOINT);
            ctrl.window.present();
            ctrl.open_add_url_dialog(None);
            assert!(ctrl.active_modal_window().is_some());

            ctrl.handle_tray_command(TrayCommand::ToggleWindow);
            assert!(
                ctrl.window.is_visible(),
                "Tray ToggleWindow must not hide main window while a modal dialog is open"
            );

            if let Some(dlg) = ctrl.add_url_dialog.borrow_mut().take() {
                dlg.destroy();
            }
            ctrl.handle_tray_command(TrayCommand::ToggleWindow);
            assert!(
                !ctrl.window.is_visible(),
                "Tray ToggleWindow should hide main window when no modal is open"
            );

            ctrl.window.destroy();
            Ok(())
        })
    }

    fn collect_descendants(root: &gtk4::Widget, out: &mut Vec<gtk4::Widget>) {
        out.push(root.clone());
        let mut child = root.first_child();
        while let Some(w) = child {
            collect_descendants(&w, out);
            child = w.next_sibling();
        }
    }

    #[test]
    fn completion_notification_suppressed_when_dialog_enabled_and_app_active() {
        assert!(!should_send_completion_notification(true, true));
        assert!(should_send_completion_notification(true, false));
        assert!(should_send_completion_notification(false, true));
        assert!(should_send_completion_notification(false, false));
    }

    #[test]
    fn batch_outcomes_sync_open_progress_windows() -> anyhow::Result<()> {
        crate::run_on_gtk_thread(|| {
            let app = Application::builder()
                .flags(ApplicationFlags::NON_UNIQUE)
                .build();
            let endpoint = DaemonEndpoint {
                port: 1,
                config_dir: PathBuf::from("/tmp/lindm-test-e02"),
                daemon_bin: None,
            };
            let rt = Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?,
            );
            let ctrl = UiController::new(&app, endpoint, rt);
            let mut item = sample_download_item("dl-queued");
            item.status = PersistedStatus::Queued;
            ctrl.model.borrow_mut().upsert_item(item.clone());
            ctrl.open_or_focus_progress_window("dl-queued");
            let btn_before = ctrl
                .progress_windows
                .borrow()
                .get("dl-queued")
                .and_then(|s| s.pause_resume_btn.label())
                .map(|s| s.to_string());
            assert_eq!(btn_before.as_deref(), Some("Pause"));

            let mut paused = item;
            paused.status = PersistedStatus::Paused;
            ctrl.apply_item_batch_outcomes(Ok(vec![Ok(paused)]), "Paused", "", "Paused");

            let btn_after = ctrl
                .progress_windows
                .borrow()
                .get("dl-queued")
                .and_then(|s| s.pause_resume_btn.label())
                .map(|s| s.to_string());
            assert_eq!(
                btn_after.as_deref(),
                Some("Resume"),
                "batch pause must sync open Progress Window button to Resume"
            );
            ctrl.close_progress_window("dl-queued");
            ctrl.window.destroy();
            Ok(())
        })
    }

    #[test]
    fn completion_dialog_wraps_200_char_spaceless_path_and_sets_default_open_file(
    ) -> anyhow::Result<()> {
        crate::run_on_gtk_thread(|| {
            let app = Application::builder()
                .flags(ApplicationFlags::NON_UNIQUE)
                .build();
            let parent = Window::builder().application(&app).build();
            let rt = Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?,
            );
            let mut item = sample_download_item("dl-longpath");
            item.status = PersistedStatus::Completed;
            let long_segment = "a".repeat(200);
            item.dest_path = PathBuf::from(format!("/tmp/{long_segment}/archive.tar.gz"));

            let dialog = show_completion_dialog(&app, &parent, &item, rt, || {});
            assert!(
                dialog.application().is_some(),
                "Completion dialog must be attached to GtkApplication"
            );
            let mut widgets = Vec::new();
            collect_descendants(dialog.upcast_ref::<gtk4::Widget>(), &mut widgets);

            let detail_lbl = widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Label>())
                .find(|lbl| lbl.text().contains(&long_segment))
                .ok_or_else(|| anyhow::anyhow!("expected completion detail label"))?;
            assert_eq!(detail_lbl.wrap_mode(), gtk4::pango::WrapMode::WordChar);
            assert_eq!(detail_lbl.max_width_chars(), 52);

            let (_, natural) = dialog.preferred_size();
            assert!(
                natural.width() <= 680,
                "completion dialog natural width {} exceeded bounded wrap width on 200-char spaceless path",
                natural.width()
            );

            let default_btn = dialog
                .default_widget()
                .and_downcast::<Button>()
                .ok_or_else(|| {
                    anyhow::anyhow!("expected default widget button in Completion Dialog")
                })?;
            assert_eq!(default_btn.label().as_deref(), Some("Open File"));

            dialog.destroy();
            parent.destroy();
            Ok(())
        })
    }

    #[test]
    fn list_view_keyboard_context_menu_and_row_focus_detection() -> anyhow::Result<()> {
        crate::run_on_gtk_thread(|| {
            let app = Application::builder()
                .flags(ApplicationFlags::NON_UNIQUE)
                .build();
            let endpoint = DaemonEndpoint {
                port: 1,
                config_dir: PathBuf::from("/tmp/lindm-test-e04-e05"),
                daemon_bin: None,
            };
            let rt = Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?,
            );
            let ctrl = UiController::new(&app, endpoint, rt);
            ctrl.model
                .borrow_mut()
                .upsert_item(sample_download_item("dl-1"));
            ctrl.rebuild_or_update_table();
            ctrl.window.present();
            let ctx = glib::MainContext::default();
            for _ in 0..10 {
                if !ctx.pending() {
                    break;
                }
                ctx.iteration(false);
            }

            let mut descendants = Vec::new();
            collect_descendants(
                ctrl.list_view.upcast_ref::<gtk4::Widget>(),
                &mut descendants,
            );
            if let Some(row_widget) = descendants.iter().find(|w| w.css_name() == "row") {
                assert!(
                    is_focus_inside_list_row(row_widget, &ctrl.list_view),
                    "list row widget must be recognized as inside a list row"
                );
            }

            ctrl.selection_model.select_item(0, true);
            let opened_pos = Rc::new(Cell::new(None::<u32>));
            let opened_cb = opened_pos.clone();
            *ctrl.context_menu_cb.borrow_mut() = Some(Rc::new(move |pos, _x, _y| {
                opened_cb.set(Some(pos));
            }));
            assert!(ctrl.open_context_menu_for_selection());
            assert_eq!(opened_pos.get(), Some(0));

            ctrl.window.destroy();
            Ok(())
        })
    }

    #[test]
    fn properties_dialog_labels_cancel_for_editable_close_for_readonly_and_wires_enter(
    ) -> anyhow::Result<()> {
        crate::run_on_gtk_thread(|| {
            let app = Application::builder()
                .flags(ApplicationFlags::NON_UNIQUE)
                .build();
            let endpoint = DaemonEndpoint {
                port: 1,
                config_dir: PathBuf::from("/tmp/lindm-test-e07"),
                daemon_bin: None,
            };
            let rt = Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?,
            );
            let ctrl = UiController::new(&app, endpoint, rt);

            let mut paused = sample_download_item("dl-paused");
            paused.status = PersistedStatus::Paused;
            let mut completed = sample_download_item("dl-done");
            completed.status = PersistedStatus::Completed;
            ctrl.model.borrow_mut().upsert_item(paused);
            ctrl.model.borrow_mut().upsert_item(completed);

            ctrl.open_properties_dialog("dl-paused");
            let dlg_paused = ctrl
                .properties_dialog
                .borrow()
                .clone()
                .ok_or_else(|| anyhow::anyhow!("expected paused properties dialog"))?;
            let mut widgets = Vec::new();
            collect_descendants(dlg_paused.upcast_ref::<gtk4::Widget>(), &mut widgets);
            let btn_labels: Vec<String> = widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Button>())
                .filter_map(|b| b.label().map(|s| s.to_string()))
                .collect();
            assert!(btn_labels.iter().any(|l| l == "Cancel"));
            assert!(btn_labels.iter().any(|l| l == "Save"));
            assert!(!btn_labels.iter().any(|l| l == "OK"));

            let url_entry = widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Entry>())
                .find(|e| e.is_editable())
                .ok_or_else(|| anyhow::anyhow!("expected editable url entry"))?;
            url_entry.set_text("https://mirror.example.com/archive.tar.gz");
            url_entry.emit_activate();
            let err_visible = widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Label>())
                .any(|l| {
                    l.has_css_class("lindm-status-error")
                        && l.is_visible()
                        && l.text().contains("Not connected")
                });
            assert!(
                err_visible,
                "pressing Enter in editable URL entry must trigger the Save handler"
            );
            dlg_paused.close();
            *ctrl.properties_dialog.borrow_mut() = None;

            ctrl.open_properties_dialog("dl-done");
            let dlg_done = ctrl
                .properties_dialog
                .borrow()
                .clone()
                .ok_or_else(|| anyhow::anyhow!("expected completed properties dialog"))?;
            let mut done_widgets = Vec::new();
            collect_descendants(dlg_done.upcast_ref::<gtk4::Widget>(), &mut done_widgets);
            let done_labels: Vec<String> = done_widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Button>())
                .filter_map(|b| b.label().map(|s| s.to_string()))
                .collect();
            assert!(done_labels.iter().any(|l| l == "Close"));
            assert!(!done_labels.iter().any(|l| l == "OK"));
            assert!(!done_labels.iter().any(|l| l == "Save"));

            dlg_done.destroy();
            ctrl.window.destroy();
            Ok(())
        })
    }

    #[test]
    fn startup_keeps_connecting_state_until_initial_downloads_loaded() -> anyhow::Result<()> {
        crate::run_on_gtk_thread(|| {
            let dir = tempfile::tempdir()?;
            let endpoint = DaemonEndpoint {
                port: 47291,
                config_dir: dir.path().to_path_buf(),
                daemon_bin: None,
            };
            let app = Application::builder()
                .flags(ApplicationFlags::NON_UNIQUE)
                .build();
            let rt = Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?,
            );
            let ctrl = UiController::new(&app, endpoint.clone(), rt);

            let fake_client = DaemonClient::with_token(endpoint, "a".repeat(64))?;
            *ctrl.client.borrow_mut() = Some(fake_client);
            ctrl.update_search_and_empty_state();
            assert_eq!(
                ctrl.empty_label.text().as_str(),
                "Connecting to LinDM...",
                "must not flash 'No downloads yet' before initial DownloadsLoaded arrives"
            );

            ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(Vec::new()));
            assert!(
                ctrl.empty_label.text().contains("No downloads yet"),
                "expected empty state after DownloadsLoaded([]), got {:?}",
                ctrl.empty_label.text()
            );

            ctrl.window.destroy();
            Ok(())
        })
    }

    #[test]
    fn priority3_inline_progress_contextual_status_and_empty_state_isolation() -> anyhow::Result<()>
    {
        crate::run_on_gtk_thread(|| {
            let dir = tempfile::tempdir()?;
            let endpoint = DaemonEndpoint {
                port: 47291,
                config_dir: dir.path().to_path_buf(),
                daemon_bin: None,
            };
            let app = Application::builder()
                .flags(ApplicationFlags::NON_UNIQUE)
                .build();
            let rt = Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?,
            );
            let ctrl = UiController::new(&app, endpoint, rt);
            ctrl.window.present();

            // Connecting state: compact header connecting pill visible; no disconnected banner or active speed.
            assert!(ctrl.header_connecting_box.is_visible());
            assert!(!ctrl.conn_revealer.reveals_child());
            assert!(!ctrl.empty_action_btn.is_visible());
            assert!(!ctrl.header_throughput_box.is_visible());
            assert!(!ctrl.toast_revealer.reveals_child());

            // Disconnected state: contextual warning banner reveals with Retry button; connecting pill hides.
            ctrl.set_connection_disconnected("connection refused");
            assert!(!ctrl.header_connecting_box.is_visible());
            assert!(ctrl.conn_revealer.reveals_child());
            assert!(ctrl.conn_error_label.text().contains("Disconnected"));
            assert!(ctrl.conn_retry_btn.is_sensitive());
            assert!(!ctrl.empty_action_btn.is_visible());

            // Connected & idle: silent chrome (no connecting pill, no disconnected banner, no toast, no speed).
            ctrl.set_connection_connected();
            ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(Vec::new()));
            assert!(!ctrl.header_connecting_box.is_visible());
            assert!(!ctrl.conn_revealer.reveals_child());
            assert!(!ctrl.toast_revealer.reveals_child());
            assert!(!ctrl.header_throughput_box.is_visible());
            assert!(ctrl.empty_hints_box.is_visible());
            assert!(ctrl.empty_action_btn.is_visible());
            assert!(!ctrl.empty_action_btn.has_css_class("lindm-primary-btn"));

            // Active download: contextual throughput pill appears in workspace header.
            let mut active = sample_download_item("dl-active");
            active.speed_bps = 1_500_000;
            let mut done = sample_download_item("dl-done");
            done.status = PersistedStatus::Completed;
            done.speed_bps = 0;
            ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(vec![active, done]));
            assert!(ctrl.header_throughput_box.is_visible());
            assert!(ctrl.header_speed_label.text().starts_with("↓ "));
            assert_eq!(ctrl.header_active_label.text().as_str(), "· 1 active");

            // Reduced-motion toggle disables transitions cleanly.
            ctrl.sync_animations(false);
            assert_eq!(
                ctrl.workspace_stack.transition_type(),
                StackTransitionType::None
            );
            assert_eq!(ctrl.search_revealer.transition_duration(), 0);
            ctrl.sync_animations(true);
            assert_eq!(
                ctrl.workspace_stack.transition_type(),
                StackTransitionType::Crossfade
            );
            assert_eq!(
                ctrl.search_revealer.transition_duration(),
                REVEALER_TRANSITION_MS
            );

            ctrl.window.destroy();
            Ok(())
        })
    }

    #[test]
    fn progress_window_and_remove_dialog_refine_hierarchy_p3_rules_and_copy() -> anyhow::Result<()>
    {
        // 1. Strict P3 determinate progress helper never infers verification progress.
        let mut verifying_view = DownloadView::from_item(sample_download_item("dl-ver"));
        verifying_view.verifying = true;
        assert_eq!(progress_window_determinate_fraction(&verifying_view), None);

        let mut zero_item = sample_download_item("dl-zero");
        zero_item.total_bytes = Some(0);
        assert_eq!(
            progress_window_determinate_fraction(&DownloadView::from_item(zero_item)),
            None
        );

        // 2. Remove consequence copy matches verified daemon behavior across all modes.
        let (safe_copy, safe_danger) =
            remove_consequence_copy(RemoveMode::RemoveFromList, 1, 1, 1, false);
        assert!(!safe_danger);
        assert!(safe_copy.contains("will be kept"));

        let (inc_copy, inc_danger) =
            remove_consequence_copy(RemoveMode::RemoveFromList, 1, 0, 0, true);
        assert!(inc_danger);
        assert!(inc_copy.contains(".part"));

        let (del_copy, del_danger) =
            remove_consequence_copy(RemoveMode::DeleteFileKeepHistory, 2, 1, 1, true);
        assert!(del_danger);
        assert!(del_copy.contains("File missing") && del_copy.contains("not affected"));

        // 3. Live GTK4 Progress Window & Remove Download dialog structure checks.
        crate::run_on_gtk_thread(|| {
            let dir = tempfile::tempdir()?;
            let endpoint = DaemonEndpoint {
                port: 47292,
                config_dir: dir.path().to_path_buf(),
                daemon_bin: None,
            };
            let rt = Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?,
            );
            let app = Application::builder()
                .flags(ApplicationFlags::NON_UNIQUE)
                .build();
            let ctrl = UiController::new(&app, endpoint, rt);

            let mut item = sample_download_item("dl-prog-gtk");
            item.filename = "debian-12.9.0-amd64-netinst.iso".to_string();
            item.total_bytes = Some(664_000_000);
            item.downloaded_bytes = 332_000_000;
            item.speed_bps = 14_800_000;
            item.segments = vec![
                SegmentSnapshot {
                    segment_id: 0,
                    start_byte: 0,
                    end_byte: 331_999_999,
                    written_byte: 332_000_000,
                    completed: true,
                },
                SegmentSnapshot {
                    segment_id: 1,
                    start_byte: 332_000_000,
                    end_byte: 663_999_999,
                    written_byte: 452_000_000,
                    completed: false,
                },
            ];
            let segments = item.segments.clone();
            ctrl.model.borrow_mut().upsert_item(item);
            let _ = ctrl
                .model
                .borrow_mut()
                .apply_progress(&lindm_client::ProgressFrame {
                    download_id: "dl-prog-gtk".to_string(),
                    status: "downloading".to_string(),
                    downloaded_bytes: 332_000_000,
                    total_bytes: Some(664_000_000),
                    total_speed_bps: 14_800_000,
                    eta_seconds: Some(80),
                    segments,
                    last_error: None,
                    file_missing: false,
                    adaptive_concurrency_cap: None,
                });
            ctrl.open_or_focus_progress_window("dl-prog-gtk");

            let state = ctrl
                .progress_windows
                .borrow()
                .get("dl-prog-gtk")
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("expected open progress window"))?;
            assert_eq!(state.status_badge.text().as_str(), "Downloading");
            assert_eq!(state.percent_label.text().as_str(), "50.0%");
            assert_eq!(
                state.eta_label.text().as_str(),
                "1 min 20 sec",
                "Remaining value must omit redundant 'remaining' suffix"
            );
            assert_eq!(state.segments_title_label.text().as_str(), "Segments: 2");
            assert!(state.segment_strip.is_visible());
            assert!(state.pause_resume_btn.has_css_class("lindm-primary-btn"));

            // Independent compact non-resizable taskbar window: no transient_for, not modal, not hide_on_close.
            assert!(state.window.transient_for().is_none());
            assert!(!state.window.is_modal());
            assert!(!state.window.hides_on_close());
            assert!(state.window.is_decorated());
            assert!(
                !state.window.is_resizable(),
                "compact progress utility window must disable resizing/maximizing via set_resizable(false)"
            );
            assert_eq!(state.window.default_width(), PROGRESS_WINDOW_DEFAULT_WIDTH);
            assert_eq!(
                state.window.default_height(),
                PROGRESS_WINDOW_DEFAULT_HEIGHT
            );

            // 3-tab switcher present, zero Details expander arrow/revealer.
            let tab_labels: Vec<String> = state
                .tab_buttons
                .iter()
                .filter_map(|b| b.label().map(|s| s.to_string()))
                .collect();
            assert_eq!(tab_labels, vec!["Download", "Options", "Connections"]);
            assert_eq!(
                state.tab_stack.visible_child_name().as_deref(),
                Some("download")
            );

            // Download tab must be top-aligned directly on single surface with zero outer ScrolledWindow.
            let dl_page = state
                .tab_stack
                .child_by_name("download")
                .ok_or_else(|| anyhow::anyhow!("expected download stack page"))?;
            assert!(
                dl_page.downcast_ref::<ScrolledWindow>().is_none(),
                "Download tab must not be wrapped in a ScrolledWindow"
            );
            assert_eq!(
                dl_page.valign(),
                Align::Start,
                "Download tab content must be top-aligned"
            );
            let mut dl_widgets = Vec::new();
            collect_descendants(&dl_page, &mut dl_widgets);
            assert!(
                !dl_widgets
                    .iter()
                    .any(|w| w.downcast_ref::<ScrolledWindow>().is_some()),
                "Download tab must contain zero ScrolledWindow descendants"
            );
            assert!(
                dl_widgets
                    .iter()
                    .any(|w| w.has_css_class("lindm-progress-divider")),
                "Download tab should use subtle single-surface hairline separator"
            );
            for card_class in [
                "lindm-url-row",
                "lindm-progress-card",
                "lindm-segments-card",
            ] {
                assert!(
                    !dl_widgets.iter().any(|w| w.has_css_class(card_class)),
                    "Download tab must not use stacked card class {card_class}"
                );
            }

            // Connections tab retains internal ScrolledWindow for the live segment list.
            let conn_page = state
                .tab_stack
                .child_by_name("connections")
                .ok_or_else(|| anyhow::anyhow!("expected connections stack page"))?;
            let mut conn_widgets = Vec::new();
            collect_descendants(&conn_page, &mut conn_widgets);
            assert!(
                conn_widgets
                    .iter()
                    .any(|w| w.downcast_ref::<ScrolledWindow>().is_some()),
                "Connections tab must keep an internal ScrolledWindow for segment rows"
            );

            let mut prog_widgets = Vec::new();
            collect_descendants(state.window.upcast_ref::<gtk4::Widget>(), &mut prog_widgets);
            assert!(
                !prog_widgets
                    .iter()
                    .any(|w| w.downcast_ref::<Revealer>().is_some()),
                "Details expander revealer must be removed from progress window"
            );
            assert!(
                !prog_widgets
                    .iter()
                    .filter_map(|w| w.downcast_ref::<Label>())
                    .any(|l| l.text().as_str() == "Details"),
                "Details expander label must be removed from progress window"
            );

            let cancel_btn = prog_widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Button>())
                .find(|b| b.label().as_deref() == Some("Cancel Download"))
                .ok_or_else(|| anyhow::anyhow!("expected Cancel Download button"))?;
            assert!(cancel_btn.has_css_class("lindm-danger-subtle"));
            assert!(!cancel_btn.has_css_class("lindm-primary-btn"));

            // Verify switching tabs to Options and Connections and fluid layout (no rigid 544px narrow box).
            state.tab_buttons[1].set_active(true);
            assert_eq!(
                state.tab_stack.visible_child_name().as_deref(),
                Some("options")
            );
            state.tab_buttons[2].set_active(true);
            assert_eq!(
                state.tab_stack.visible_child_name().as_deref(),
                Some("connections")
            );
            assert_eq!(state.conn_rows.borrow().len(), 2);
            state.tab_buttons[0].set_active(true);
            assert_eq!(
                state.tab_stack.visible_child_name().as_deref(),
                Some("download")
            );

            // Closing progress window keeps download in model; activating row reopens it cleanly.
            ctrl.close_progress_window("dl-prog-gtk");
            assert!(!ctrl.progress_windows.borrow().contains_key("dl-prog-gtk"));
            ctrl.rebuild_or_update_table();
            ctrl.list_view.emit_by_name::<()>("activate", &[&0u32]);
            assert!(
                ctrl.progress_windows.borrow().contains_key("dl-prog-gtk"),
                "double-clicking active download row must reopen closed progress window"
            );
            ctrl.close_progress_window("dl-prog-gtk");

            // Open Remove Download dialog for incomplete item and verify danger confirm button.
            *ctrl.selected_ids.borrow_mut() = vec!["dl-prog-gtk".to_string()];
            ctrl.open_delete_confirm_dialog(RemoveMode::RemoveFromList);
            let dlg = ctrl
                .delete_dialog
                .borrow()
                .clone()
                .ok_or_else(|| anyhow::anyhow!("expected open remove dialog"))?;
            assert_eq!(dlg.title().as_deref(), Some("Remove Download"));
            let mut dlg_widgets = Vec::new();
            collect_descendants(dlg.upcast_ref::<gtk4::Widget>(), &mut dlg_widgets);
            let confirm_btn = dlg_widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Button>())
                .find(|b| b.label().as_deref() == Some("Remove from list"))
                .ok_or_else(|| anyhow::anyhow!("expected Remove from list confirm button"))?;
            assert!(
                confirm_btn.has_css_class("destructive-action"),
                "removing an incomplete download must style confirm button as destructive"
            );
            dlg.destroy();
            ctrl.window.destroy();
            Ok(())
        })
    }
}
