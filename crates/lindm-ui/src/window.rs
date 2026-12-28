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
    ListView, MultiSelection, Orientation, PackType, PolicyType, PopoverMenu, ProgressBar,
    PropagationPhase, Revealer, RevealerTransitionType, ScrolledWindow, SearchEntry, Separator,
    Shortcut, ShortcutController, ShortcutScope, ShortcutTrigger, SignalListItemFactory,
    SortListModel, SorterChange, Stack, StackTransitionType, StringList, StringObject,
    ToggleButton, Window, WindowControls, WindowGroup, WindowHandle, INVALID_LIST_POSITION,
};
use lindm_client::{
    apply_never_show_completion_dialog, clipboard_download_url, compare_download_views,
    completion_dialog_subtitle, count_label, detect_newly_started_ids, filter_view_ids,
    format_bandwidth, format_batch_status, format_bytes, format_eta_verbose, format_last_try,
    format_pairing_banner_label, format_progress_downloaded, format_progress_file_size,
    format_progress_status, format_progress_window_title, format_properties_file_size,
    format_properties_status, format_remaining_time, format_speed, format_speed_precise,
    format_table_size, format_timestamp_local, is_pausable_status, is_resumable_status,
    last_try_timestamp, load_ui_layout, load_ui_theme, matches_search, non_empty_trimmed,
    parent_folder, persist_disable_completion_dialog, redownload_request,
    sanitize_disconnect_message, save_ui_layout, segment_bar_slices, segment_fraction,
    should_delete_file_for, snapshot_completed_ids, CreateDownloadRequest, DaemonClient,
    DaemonEndpoint, DaemonEvent, DownloadItem, DownloadTableModel, DownloadView, PairingQueue,
    PairingRequest, RemoveMode, SelectionSummary, SettingsTab, SortColumn, SortDirection,
    UiLayoutPrefs, UiTheme, PAIRING_APPROVE_DELAY, PAIRING_BANNER_TTL,
};
use lindm_core::{validate_download_url, PersistedStatus, SegmentSnapshot, Settings};
use tokio::sync::{mpsc, watch};

use crate::settings_dialog::{build_inline_settings_view, InlineSettingsView};
use crate::tray::{
    open_http_url, open_with_default_app, send_completion_notification, spawn_tray, LindmTray,
    TrayCommand,
};

pub const APP_ID: &str = "io.github.lindm.ui";
pub const APP_ICON_NAME: &str = "lindm";
pub const MAIN_WINDOW_DEFAULT_WIDTH: i32 = 980;
pub const NARROW_RAIL_BREAKPOINT: i32 = 780;
const RAIL_EXPANDED_WIDTH: i32 = 192;
const RAIL_COMPACT_WIDTH: i32 = 56;
const LINUX_UPDATE_COMMAND: &str =
    "curl -fsSL https://raw.githubusercontent.com/jrproq/LinDM/main/install.sh | bash";
const STATUS_TRANSIENT_TTL: Duration = Duration::from_secs(4);
const LAYOUT_SAVE_DEBOUNCE: Duration = Duration::from_millis(250);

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
/* LinDM Midnight Navy & Signal Tangerine Transfer Workbench (GTK4, Light/Dark/HighContrast) */

/* Base Light Theme (Arctic Paper & Midnight Ink) */
window.lindm-light:not(.lindm-hc) {
    background-color: #FFFFFF;
    color: #0E162B;
}
window.lindm-light:not(.lindm-hc) .dim-label {
    color: #5C6A79;
    opacity: 1.0;
}
window.lindm-light:not(.lindm-hc) separator {
    background-color: rgba(14, 22, 43, 0.10);
    min-height: 1px;
    min-width: 1px;
}
window.lindm-light:not(.lindm-hc) entry,
window.lindm-light:not(.lindm-hc) passwordentry,
window.lindm-light:not(.lindm-hc) spinbutton {
    background-image: none;
    background-color: #FFFFFF;
    color: #0E162B;
    border: 1px solid #5C6A79;
    border-radius: 6px;
    box-shadow: none;
}
window.lindm-light:not(.lindm-hc) entry:disabled,
window.lindm-light:not(.lindm-hc) passwordentry:disabled,
window.lindm-light:not(.lindm-hc) spinbutton:disabled {
    background-color: #F3F5F9;
    color: #5C6A79;
    border-color: #CBD5E1;
}
window.lindm-light:not(.lindm-hc) entry placeholder,
window.lindm-light:not(.lindm-hc) passwordentry placeholder {
    color: #5C6A79;
}
window.lindm-light:not(.lindm-hc) spinbutton > text {
    background-color: transparent;
    color: #0E162B;
}
window.lindm-light:not(.lindm-hc) spinbutton > button {
    background-image: none;
    background-color: transparent;
    color: #0E162B;
    border: none;
    box-shadow: none;
}
window.lindm-light:not(.lindm-hc) spinbutton > button:hover {
    background-color: #ECEFF4;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.link) {
    background-image: none;
    background-color: #F3F5F9;
    color: #0E162B;
    border: 1px solid #5C6A79;
    border-radius: 6px;
    box-shadow: none;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:hover,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.link):hover {
    background-color: #E6EBF2;
    border-color: #0E162B;
    color: #0E162B;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:active,
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:checked,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.link):active {
    background-color: #DCE2EC;
    border-color: #0E162B;
    color: #0E162B;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:disabled,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.link):disabled {
    background-color: #F3F5F9;
    color: #5C6A79;
    border-color: #CBD5E1;
    opacity: 0.72;
}
window.lindm-light:not(.lindm-hc) popover > contents {
    background-image: none;
    background-color: #FFFFFF;
    color: #0E162B;
    border: 1px solid #5C6A79;
    border-radius: 8px;
}
window.lindm-light:not(.lindm-hc) popover listview,
window.lindm-light:not(.lindm-hc) popover listview > row,
window.lindm-light:not(.lindm-hc) popover.menu modelbutton {
    background-color: transparent;
    color: #0E162B;
}
window.lindm-light:not(.lindm-hc) popover listview > row:hover,
window.lindm-light:not(.lindm-hc) popover.menu modelbutton:hover {
    background-color: #ECEFF4;
    color: #0E162B;
}
window.lindm-light:not(.lindm-hc) popover listview > row:selected,
window.lindm-light:not(.lindm-hc) popover listview > row:selected:hover {
    background-color: #E6EBF2;
    color: #0E162B;
}
window.lindm-light:not(.lindm-hc) checkbutton > label {
    color: #0E162B;
}
window.lindm-light:not(.lindm-hc) checkbutton > check {
    background-image: none;
    background-color: #FFFFFF;
    border: 1.5px solid #5C6A79;
    border-radius: 4px;
    color: transparent;
    box-shadow: none;
    min-width: 16px;
    min-height: 16px;
}
window.lindm-light:not(.lindm-hc) checkbutton:hover > check {
    border-color: #0E162B;
    background-color: #F3F5F9;
}
window.lindm-light:not(.lindm-hc) checkbutton:checked > check {
    background-image: none;
    background-color: #0E162B;
    border-color: #0E162B;
    color: #FFFFFF;
    -gtk-icon-source: -gtk-icontheme("object-select-symbolic");
}
window.lindm-light:not(.lindm-hc) checkbutton:checked:hover > check {
    background-color: #1A2748;
    border-color: #1A2748;
    color: #FFFFFF;
}
window.lindm-light:not(.lindm-hc) checkbutton:disabled > check {
    opacity: 0.5;
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header windowcontrols > button {
    background-image: none;
    background-color: transparent;
    color: #5C6A79;
    border: none;
    border-radius: 6px;
    box-shadow: none;
    min-width: 26px;
    min-height: 26px;
    padding: 2px;
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header windowcontrols > button:hover {
    background-color: #ECEFF4;
    color: #0E162B;
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header windowcontrols > button.close:hover {
    background-color: #B91C1C;
    color: #FFFFFF;
}

/* Base Dark Theme (Midnight Navy Workbench) */
window.lindm-dark:not(.lindm-hc) {
    background-color: #0A1020;
    color: #F3F6FA;
}
window.lindm-dark:not(.lindm-hc) .dim-label {
    color: #97A6B8;
    opacity: 1.0;
}
window.lindm-dark:not(.lindm-hc) separator {
    background-color: rgba(255, 255, 255, 0.08);
    min-height: 1px;
    min-width: 1px;
}
window.lindm-dark:not(.lindm-hc) entry,
window.lindm-dark:not(.lindm-hc) passwordentry,
window.lindm-dark:not(.lindm-hc) spinbutton {
    background-image: none;
    background-color: #080D1B;
    color: #F3F6FA;
    border: 1px solid #6F7F96;
    border-radius: 6px;
    box-shadow: none;
}
window.lindm-dark:not(.lindm-hc) entry:disabled,
window.lindm-dark:not(.lindm-hc) passwordentry:disabled,
window.lindm-dark:not(.lindm-hc) spinbutton:disabled {
    background-color: #0E162B;
    color: #97A6B8;
    border-color: rgba(255, 255, 255, 0.14);
}
window.lindm-dark:not(.lindm-hc) entry placeholder,
window.lindm-dark:not(.lindm-hc) passwordentry placeholder {
    color: #97A6B8;
}
window.lindm-dark:not(.lindm-hc) spinbutton > text {
    background-color: transparent;
    color: #F3F6FA;
}
window.lindm-dark:not(.lindm-hc) spinbutton > button {
    background-image: none;
    background-color: transparent;
    color: #F3F6FA;
    border: none;
    box-shadow: none;
}
window.lindm-dark:not(.lindm-hc) spinbutton > button:hover {
    background-color: #1B2847;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.link) {
    background-image: none;
    background-color: #15203B;
    color: #F3F6FA;
    border: 1px solid #6F7F96;
    border-radius: 6px;
    box-shadow: none;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:hover,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.link):hover {
    background-color: #1B2847;
    border-color: #F1892D;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:active,
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:checked,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.link):active {
    background-color: #223256;
    border-color: #F1892D;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:disabled,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.link):disabled {
    background-color: #101930;
    color: #97A6B8;
    border-color: rgba(255, 255, 255, 0.14);
    opacity: 0.72;
}
window.lindm-dark:not(.lindm-hc) popover > contents {
    background-image: none;
    background-color: #15203B;
    color: #F3F6FA;
    border: 1px solid #6F7F96;
    border-radius: 8px;
}
window.lindm-dark:not(.lindm-hc) popover listview,
window.lindm-dark:not(.lindm-hc) popover listview > row,
window.lindm-dark:not(.lindm-hc) popover.menu modelbutton {
    background-color: transparent;
    color: #F3F6FA;
}
window.lindm-dark:not(.lindm-hc) popover listview > row:hover,
window.lindm-dark:not(.lindm-hc) popover.menu modelbutton:hover {
    background-color: #1B2847;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) popover listview > row:selected,
window.lindm-dark:not(.lindm-hc) popover listview > row:selected:hover {
    background-color: #223256;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) checkbutton > label {
    color: #F3F6FA;
}
window.lindm-dark:not(.lindm-hc) checkbutton > check {
    background-image: none;
    background-color: #080D1B;
    border: 1.5px solid #6F7F96;
    border-radius: 4px;
    color: transparent;
    box-shadow: none;
    min-width: 16px;
    min-height: 16px;
}
window.lindm-dark:not(.lindm-hc) checkbutton:hover > check {
    border-color: #F1892D;
    background-color: #15203B;
}
window.lindm-dark:not(.lindm-hc) checkbutton:checked > check {
    background-image: none;
    background-color: #F1892D;
    border-color: #F1892D;
    color: #0E162B;
    -gtk-icon-source: -gtk-icontheme("object-select-symbolic");
}
window.lindm-dark:not(.lindm-hc) checkbutton:checked:hover > check {
    background-color: #F59A47;
    border-color: #F59A47;
    color: #0E162B;
}
window.lindm-dark:not(.lindm-hc) checkbutton:disabled > check {
    opacity: 0.5;
}
window.lindm-dark:not(.lindm-hc) .lindm-workspace-header windowcontrols > button {
    background-image: none;
    background-color: transparent;
    color: #97A6B8;
    border: none;
    border-radius: 6px;
    box-shadow: none;
    min-width: 26px;
    min-height: 26px;
    padding: 2px;
}
window.lindm-dark:not(.lindm-hc) .lindm-workspace-header windowcontrols > button:hover {
    background-color: #1B2847;
    color: #F3F6FA;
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
    border-right: 1px solid alpha(currentColor, 0.10);
}
window.lindm-light:not(.lindm-hc) .lindm-rail-top,
window.lindm-light:not(.lindm-hc) .lindm-rail {
    background-color: #F3F5F9;
    border-right-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-rail-top,
window.lindm-dark:not(.lindm-hc) .lindm-rail {
    background-color: #0E162B;
    border-right-color: rgba(255, 255, 255, 0.08);
}
.lindm-rail-top {
    padding: 8px 12px;
    min-height: 46px;
}
.lindm-rail-compact .lindm-rail-top {
    padding: 8px 6px;
}
.lindm-rail {
    padding: 8px 10px 10px 10px;
}
.lindm-rail-compact .lindm-rail {
    padding: 8px 6px 10px 6px;
}
.lindm-brand-wordmark {
    font-weight: 700;
    font-size: 1.04em;
    letter-spacing: -0.015em;
}
.lindm-rail-toggle-btn {
    min-width: 28px;
    min-height: 28px;
    padding: 2px;
    border-radius: 6px;
}

/* Workspace Header */
.lindm-workspace-header {
    padding: 8px 16px;
    min-height: 46px;
    border-bottom: 1px solid alpha(currentColor, 0.10);
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header {
    background-color: #FFFFFF;
    border-bottom-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-workspace-header {
    background-color: #0A1020;
    border-bottom-color: rgba(255, 255, 255, 0.08);
}
.lindm-view-title {
    font-weight: 700;
    font-size: 1.12em;
    letter-spacing: -0.015em;
}
.lindm-count-pill {
    background-color: alpha(currentColor, 0.08);
    border-radius: 5px;
    padding: 1px 7px;
    font-size: 0.82em;
    font-weight: 600;
}
window.lindm-light:not(.lindm-hc) .lindm-count-pill {
    background-color: #E8EDF4;
    color: #5C6A79;
}
window.lindm-dark:not(.lindm-hc) .lindm-count-pill {
    background-color: #1B2847;
    color: #97A6B8;
}

/* Primary CTA Button: Navy/White in Light, Signal Tangerine/Midnight Navy in Dark */
button.suggested-action.lindm-primary-btn {
    border-radius: 6px;
    font-weight: 600;
    padding: 5px 12px;
    min-height: 32px;
}
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn {
    background-image: none;
    background-color: #0E162B;
    color: #FFFFFF;
    border: 1px solid #0E162B;
}
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn:hover {
    background-color: #1A2748;
    border-color: #1A2748;
}
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn:active {
    background-color: #24355E;
}
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn {
    background-image: none;
    background-color: #F1892D;
    color: #0E162B;
    border: 1px solid #F1892D;
}
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn:hover {
    background-color: #F59A47;
    border-color: #F59A47;
}
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn:active {
    background-color: #D9751E;
}
button.suggested-action.lindm-primary-btn:disabled,
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn:disabled,
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn:disabled {
    background-image: none;
    background-color: alpha(currentColor, 0.10);
    color: alpha(currentColor, 0.45);
    border-color: alpha(currentColor, 0.12);
}

/* Rail Navigation Buttons */
.lindm-nav-btn {
    border-radius: 6px;
    padding: 6px 10px;
    min-height: 34px;
    border: none;
    box-shadow: none;
    background-image: none;
    background-color: transparent;
    -gtk-icon-palette: error currentColor, warning currentColor, success currentColor;
}
.lindm-rail-compact .lindm-nav-btn {
    padding: 6px;
}
.lindm-nav-btn:hover {
    background-color: alpha(currentColor, 0.06);
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn {
    color: #0E162B;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn {
    color: #F3F6FA;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:hover {
    background-color: #E6EBF2;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:hover {
    background-color: #15203B;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:active {
    background-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:active {
    background-color: #1B2847;
}
.lindm-nav-btn:checked {
    font-weight: 600;
    box-shadow: inset 3px 0 0 #C45A08;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:checked {
    background-color: #E6EBF2;
    color: #0E162B;
    box-shadow: inset 3px 0 0 #C45A08;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:checked {
    background-color: #182647;
    color: #FFFFFF;
    box-shadow: inset 3px 0 0 #F1892D;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:focus-visible {
    outline: 1.5px solid #475569;
    outline-offset: -2px;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:focus-visible {
    outline: 1.5px solid rgba(243, 246, 250, 0.72);
    outline-offset: -2px;
}
window.lindm-light:not(.lindm-hc) .lindm-rail.lindm-settings-open .lindm-nav-btn:checked:not(.lindm-settings-nav),
window.lindm-dark:not(.lindm-hc) .lindm-rail.lindm-settings-open .lindm-nav-btn:checked:not(.lindm-settings-nav),
.lindm-rail.lindm-settings-open .lindm-nav-btn:checked:not(.lindm-settings-nav) {
    background-color: transparent;
    box-shadow: none;
    font-weight: 500;
}
.lindm-rail-compact .lindm-rail-top {
    padding: 0 10px;
}
window.lindm-dark:not(.lindm-hc) *:focus-visible {
    outline-color: #F1892D;
}
window.lindm-light:not(.lindm-hc) *:focus-visible {
    outline-color: #C45A08;
}
window.lindm-dark:not(.lindm-hc) entry:focus-within,
window.lindm-dark:not(.lindm-hc) spinbutton:focus-within {
    border-color: #F1892D;
    outline-color: rgba(241, 137, 45, 0.35);
    box-shadow: inset 0 0 0 1px #F1892D;
}
window.lindm-light:not(.lindm-hc) entry:focus-within,
window.lindm-light:not(.lindm-hc) spinbutton:focus-within {
    border-color: #0E162B;
    outline-color: rgba(14, 22, 43, 0.28);
    box-shadow: inset 0 0 0 1px #0E162B;
}
.lindm-nav-count {
    font-size: 0.80em;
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
}
.lindm-header-flat-btn:hover {
    background-color: alpha(currentColor, 0.07);
}
window.lindm-light:not(.lindm-hc) .lindm-header-flat-btn {
    color: #0E162B;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn {
    color: #F3F6FA;
}
window.lindm-light:not(.lindm-hc) .lindm-header-flat-btn:hover {
    background-color: #ECEFF4;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn:hover {
    background-color: #1B2847;
}
window.lindm-light:not(.lindm-hc) .lindm-header-flat-btn:active {
    background-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn:active {
    background-color: #223256;
}
.lindm-header-flat-btn:disabled {
    opacity: 0.45;
}
.lindm-header-flat-btn:checked {
    background-color: rgba(196, 90, 8, 0.12);
    color: #AD4C05;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn:checked {
    background-color: rgba(241, 137, 45, 0.18);
    color: #F1892D;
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
}
window.lindm-light:not(.lindm-hc) dropdown.lindm-sort-dropdown > button {
    border: none;
    background-color: transparent;
    color: #0E162B;
}
window.lindm-dark:not(.lindm-hc) dropdown.lindm-sort-dropdown > button {
    border: none;
    background-color: transparent;
    color: #F3F6FA;
}
.lindm-sort-dropdown > button:hover {
    background-color: alpha(currentColor, 0.07);
}
window.lindm-light:not(.lindm-hc) dropdown.lindm-sort-dropdown > button:hover {
    background-color: #ECEFF4;
}
window.lindm-dark:not(.lindm-hc) dropdown.lindm-sort-dropdown > button:hover {
    background-color: #1B2847;
}

/* Search Bar */
.lindm-search-bar {
    padding: 8px 16px;
    border-bottom: 1px solid alpha(currentColor, 0.10);
}
window.lindm-light:not(.lindm-hc) .lindm-search-bar {
    background-color: #F8FAFC;
    border-bottom-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-search-bar {
    background-color: #0E162B;
    border-bottom-color: rgba(255, 255, 255, 0.08);
}

/* Transfer List (Transmission-inspired rows on open canvas) */
listview.lindm-transfer-list {
    background-color: transparent;
}
listview.lindm-transfer-list > row {
    padding: 0;
    margin: 0;
    min-height: 68px;
    border-bottom: 1px solid alpha(currentColor, 0.09);
    background-color: transparent;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row {
    border-bottom-color: #E6EBF2;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row {
    border-bottom-color: rgba(255, 255, 255, 0.08);
}
listview.lindm-transfer-list > row:hover:not(:selected) {
    background-color: alpha(currentColor, 0.04);
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:hover:not(:selected) {
    background-color: #F5F7FA;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:hover:not(:selected) {
    background-color: #131D36;
}
listview.lindm-transfer-list > row:selected {
    box-shadow: inset 3px 0 0 #C45A08;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected {
    background-color: #EFF2F7;
    color: #0E162B;
    box-shadow: inset 3px 0 0 #C45A08;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected {
    background-color: #182647;
    color: #F3F6FA;
    box-shadow: inset 3px 0 0 #F1892D;
}
listview.lindm-transfer-list > row:focus-visible {
    outline: 2px solid #C45A08;
    outline-offset: -2px;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:focus-visible {
    outline: 2px solid #F1892D;
    outline-offset: -2px;
}

.lindm-transfer-row {
    padding: 10px 16px;
}
.lindm-file-icon-box {
    min-width: 32px;
    min-height: 32px;
    border-radius: 6px;
    background-color: alpha(currentColor, 0.07);
}
window.lindm-light:not(.lindm-hc) .lindm-file-icon-box {
    background-color: #EEF2F7;
    color: #5C6A79;
}
window.lindm-dark:not(.lindm-hc) .lindm-file-icon-box {
    background-color: #15203B;
    color: #97A6B8;
}
.lindm-filename-label {
    font-weight: 600;
    font-size: 0.97em;
}
.lindm-row-metric {
    font-size: 0.86em;
    font-weight: 600;
}
.lindm-row-meta {
    font-size: 0.84em;
}
.lindm-row-action-btn {
    min-width: 28px;
    min-height: 28px;
    padding: 4px;
    border-radius: 6px;
    border: none;
    background-image: none;
    background-color: transparent;
}
window.lindm-light:not(.lindm-hc) .lindm-row-action-btn {
    color: #5C6A79;
}
window.lindm-dark:not(.lindm-hc) .lindm-row-action-btn {
    color: #97A6B8;
}
.lindm-row-action-btn:hover {
    background-color: alpha(currentColor, 0.10);
}
window.lindm-light:not(.lindm-hc) .lindm-row-action-btn:hover {
    background-color: #E4E9F0;
    color: #0E162B;
}
window.lindm-dark:not(.lindm-hc) .lindm-row-action-btn:hover {
    background-color: #223256;
    color: #F3F6FA;
}
window.lindm-light:not(.lindm-hc) .lindm-row-action-btn:active {
    background-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-row-action-btn:active {
    background-color: #2A3D66;
}
.lindm-row-action-btn:disabled {
    opacity: 0.4;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-row-action-btn,
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-file-icon-box {
    color: #0E162B;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-row-action-btn,
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-file-icon-box {
    color: #F3F6FA;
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
    background-color: #22304F;
}
.lindm-inline-progress progress {
    min-width: 0;
    min-height: 4px;
    margin: 0;
    padding: 0;
    border-radius: 2px;
    background-color: #C45A08;
    border: none;
}
window.lindm-dark:not(.lindm-hc) .lindm-inline-progress progress {
    background-color: #F1892D;
}
.lindm-inline-progress.lindm-inline-paused progress {
    background-color: #5C6A79;
}
window.lindm-dark:not(.lindm-hc) .lindm-inline-progress.lindm-inline-paused progress {
    background-color: #8FA0B3;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-inline-progress trough {
    background-color: #CFD8E6;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-inline-progress trough {
    background-color: #0F1A33;
}

/* Semantic Status Colors (WCAG AA Verified on Canvas, Rail, and Selected Row) */
.lindm-numeric {
    font-variant-numeric: tabular-nums;
}
.lindm-status-complete {
    color: #137538;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-complete {
    color: #4ADE80;
}
.lindm-status-downloading {
    color: #AD4C05;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-downloading {
    color: #F1892D;
}
.lindm-status-warning {
    color: #A34A08;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-warning {
    color: #FBBF24;
}
.lindm-status-error {
    color: #B91C1C;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-error {
    color: #F87171;
}
window.lindm-dark:not(.lindm-hc) button.destructive-action.flat {
    color: #F87171;
}

/* Inline Unboxed Settings */
.lindm-settings-header {
    padding: 8px 24px 0 24px;
    border-bottom: 1px solid alpha(currentColor, 0.10);
}
window.lindm-light:not(.lindm-hc) .lindm-settings-header {
    border-bottom-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-settings-header {
    border-bottom-color: rgba(255, 255, 255, 0.08);
}
.lindm-tab-btn {
    border-radius: 0;
    padding: 8px 12px;
    min-height: 32px;
    border: none;
    background-image: none;
    background-color: transparent;
    font-weight: 500;
}
window.lindm-light:not(.lindm-hc) .lindm-tab-btn {
    color: #5C6A79;
}
window.lindm-dark:not(.lindm-hc) .lindm-tab-btn {
    color: #97A6B8;
}
window.lindm-light:not(.lindm-hc) .lindm-tab-btn:hover {
    color: #0E162B;
}
window.lindm-dark:not(.lindm-hc) .lindm-tab-btn:hover {
    color: #F3F6FA;
}
.lindm-tab-btn:checked {
    font-weight: 700;
    color: #AD4C05;
    box-shadow: inset 0 -2px 0 #C45A08;
}
window.lindm-dark:not(.lindm-hc) .lindm-tab-btn:checked {
    color: #F1892D;
    box-shadow: inset 0 -2px 0 #F1892D;
}
.lindm-settings-footer {
    padding: 10px 24px;
    border-top: 1px solid alpha(currentColor, 0.10);
}
window.lindm-light:not(.lindm-hc) .lindm-settings-footer {
    background-color: #F8FAFC;
    border-top-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-settings-footer {
    background-color: #0E162B;
    border-top-color: rgba(255, 255, 255, 0.08);
}
.lindm-plain-list {
    background-color: transparent;
}
.lindm-plain-list > row {
    padding: 2px 0;
    border-bottom: 1px solid alpha(currentColor, 0.08);
    background-color: transparent;
}
.lindm-plain-list > row:last-child {
    border-bottom: none;
}
.lindm-link {
    padding: 2px 0;
    min-height: 24px;
    color: #AD4C05;
}
window.lindm-dark:not(.lindm-hc) .lindm-link {
    color: #F1892D;
}

/* Segments Drawer & Progress Strip */
.lindm-seg-progress trough,
.lindm-seg-progress progress {
    min-height: 8px;
    margin: 0;
    border-radius: 3px;
}
.lindm-drawer {
    border-top: 1px solid alpha(currentColor, 0.10);
    padding: 12px 16px;
}
window.lindm-light:not(.lindm-hc) .lindm-drawer {
    background-color: #F8FAFC;
    border-top-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-drawer {
    background-color: #0E162B;
    border-top-color: rgba(255, 255, 255, 0.08);
}

/* Calm Bottom Telemetry Strip */
.lindm-status-bar {
    padding: 8px 16px;
    border-top: 1px solid alpha(currentColor, 0.10);
    font-size: 0.85em;
}
window.lindm-light:not(.lindm-hc) .lindm-status-bar {
    background-color: #FFFFFF;
    border-top-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-bar {
    background-color: #0A1020;
    border-top-color: rgba(255, 255, 255, 0.08);
}
.lindm-speed-badge {
    font-weight: 700;
}
.lindm-status-dot {
    min-width: 8px;
    min-height: 8px;
    border-radius: 999px;
}
.lindm-dot-ready {
    background-color: #15803D;
}
window.lindm-dark:not(.lindm-hc) .lindm-dot-ready {
    background-color: #4ADE80;
}
.lindm-dot-connecting {
    background-color: #B45309;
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

/* Quiet Unboxed Empty State */
.lindm-empty-box {
    padding: 28px 32px;
}
.lindm-empty-icon {
    opacity: 0.72;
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
    font-size: 1.18em;
    letter-spacing: -0.015em;
}

/* Pairing & Update Banners (3px Signal Tangerine Left Rail) */
.lindm-pair-bar,
.lindm-update-bar {
    padding: 8px 16px;
    border-bottom: 1px solid alpha(currentColor, 0.10);
    box-shadow: inset 3px 0 0 #C45A08;
}
window.lindm-light:not(.lindm-hc) .lindm-pair-bar,
window.lindm-light:not(.lindm-hc) .lindm-update-bar {
    background-color: #FFF6EE;
    border-bottom-color: #F2D7BF;
    box-shadow: inset 3px 0 0 #C45A08;
}
window.lindm-dark:not(.lindm-hc) .lindm-pair-bar,
window.lindm-dark:not(.lindm-hc) .lindm-update-bar {
    background-color: #15213C;
    border-bottom-color: rgba(255, 255, 255, 0.08);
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
    color: #AD4C05;
}
window.lindm-dark:not(.lindm-hc) .lindm-pair-code {
    background-color: #0E162B;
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
    font-weight: 700;
    font-size: 0.96em;
    letter-spacing: -0.01em;
}
.lindm-dialog-footer {
    border-top: 1px solid alpha(currentColor, 0.12);
    padding-top: 10px;
    margin-top: 4px;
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
    metric_label: Label,
    progress_bar: ProgressBar,
    meta_label: Label,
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
    let size = format_table_size(view);
    let date = format_short_date(last_try_timestamp(&view.item));
    if date.is_empty() || size == "-" {
        (size, false)
    } else {
        (format!("{size} · {date}"), false)
    }
}

fn format_row_metadata(view: &DownloadView) -> (String, &'static str) {
    if view.verifying {
        let size = format_table_size(view);
        return (format!("{size} · Verifying..."), "dim-label");
    }
    match view.item.status {
        PersistedStatus::Downloading => match (view.item.total_bytes, view.progress_fraction()) {
            (Some(total), Some(frac)) if total > 0 => (
                format!(
                    "{} of {} ({:.1}%) · Downloading",
                    format_bytes(view.item.downloaded_bytes),
                    format_bytes(total),
                    (frac * 100.0).clamp(0.0, 100.0)
                ),
                "dim-label",
            ),
            _ => (
                format!("{} · Downloading", format_bytes(view.item.downloaded_bytes)),
                "dim-label",
            ),
        },
        PersistedStatus::Paused => match (view.item.total_bytes, view.progress_fraction()) {
            (Some(total), Some(frac)) if total > 0 => (
                format!(
                    "Paused · {:.0}% · {} of {}",
                    (frac * 100.0).clamp(0.0, 100.0),
                    format_bytes(view.item.downloaded_bytes),
                    format_bytes(total)
                ),
                "dim-label",
            ),
            _ => ("Paused".to_string(), "dim-label"),
        },
        PersistedStatus::Queued => ("Queued".to_string(), "dim-label"),
        PersistedStatus::Completed if view.item.file_missing => {
            ("File missing".to_string(), "lindm-status-warning")
        }
        PersistedStatus::Completed => ("Complete".to_string(), "lindm-status-complete"),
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
                ("Failed".to_string(), "lindm-status-error")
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

#[derive(Clone)]
struct ProgressWindowState {
    window: Window,
    _window_group: WindowGroup,
    url_label: Label,
    status_label: Label,
    size_label: Label,
    downloaded_label: Label,
    speed_label: Label,
    eta_label: Label,
    resumable_label: Label,
    progress_bar: ProgressBar,
    segments_label: Label,
    segment_strip: DrawingArea,
    segments_data: Rc<RefCell<(Vec<SegmentSnapshot>, Option<u64>)>>,
    pause_resume_btn: Button,
    action_error_label: Label,
    rpc_in_flight: Rc<Cell<bool>>,
    current_status: Rc<Cell<PersistedStatus>>,
}

struct NavButtonWidgets {
    button: ToggleButton,
    label: Label,
    count_label: Label,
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
    back_to_downloads_btn: Button,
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
    empty_add_btn: Button,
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

    // Pairing & Update banners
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

    // Telemetry footer
    status_dot: GtkBox,
    status_label: Label,
    status_generation: Rc<Cell<u64>>,
    footer_conn: Rc<Cell<FooterConnection>>,
    disconnected_reason: Rc<RefCell<Option<String>>>,
    selection_count_label: Label,
    selection_sep: Separator,
    speed_label: Label,
    speed_sep: Separator,
    summary_count_label: Label,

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

        let view_title_label = Label::new(Some("All Downloads"));
        view_title_label.set_halign(Align::Start);
        view_title_label.add_css_class("lindm-view-title");

        let view_count_pill = Label::new(Some("0"));
        view_count_pill.set_valign(Align::Center);
        view_count_pill.add_css_class("lindm-count-pill");
        view_count_pill.add_css_class("lindm-numeric");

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

        let back_to_downloads_btn = Button::with_label("Back to Downloads");
        back_to_downloads_btn.add_css_class("flat");
        back_to_downloads_btn.add_css_class("lindm-header-flat-btn");
        back_to_downloads_btn.set_tooltip_text(Some("Return to Downloads (Esc)"));
        back_to_downloads_btn.set_visible(false);

        let win_controls = WindowControls::new(PackType::End);

        workspace_header.append(&view_title_label);
        workspace_header.append(&view_count_pill);
        workspace_header.append(&header_spacer);
        workspace_header.append(&back_to_downloads_btn);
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
            let row = GtkBox::new(Orientation::Horizontal, 8);
            row.set_valign(Align::Center);
            let icon = Image::from_icon_name(filter.icon_name());
            icon.set_pixel_size(15);
            icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
            let label = Label::new(Some(filter.label()));
            label.set_halign(Align::Start);
            label.set_hexpand(true);
            label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            let count_label = Label::new(Some("0"));
            count_label.add_css_class("lindm-nav-count");
            count_label.add_css_class("lindm-numeric");
            count_label.set_visible(filter == QueueFilter::All);
            row.append(&icon);
            row.append(&label);
            row.append(&count_label);

            let button = ToggleButton::new();
            button.set_child(Some(&row));
            button.add_css_class("flat");
            button.add_css_class("lindm-nav-btn");
            button.set_tooltip_text(Some(filter.label()));
            button.update_property(&[gtk4::accessible::Property::Label(filter.label())]);
            rail_box.append(&button);
            NavButtonWidgets {
                button,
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

        let settings_nav_row = GtkBox::new(Orientation::Horizontal, 8);
        settings_nav_row.set_valign(Align::Center);
        let settings_icon = Image::from_icon_name("emblem-system-symbolic");
        settings_icon.set_pixel_size(15);
        settings_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
        let settings_nav_label = Label::new(Some("Settings"));
        settings_nav_label.set_halign(Align::Start);
        settings_nav_label.set_hexpand(true);
        settings_nav_row.append(&settings_icon);
        settings_nav_row.append(&settings_nav_label);

        let settings_nav_btn = ToggleButton::new();
        settings_nav_btn.set_child(Some(&settings_nav_row));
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

        let pair_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(120)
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
            .transition_duration(120)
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
            .transition_duration(100)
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
                icon_box.set_size_request(32, 32);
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
                file_icon.set_size_request(32, 32);
                file_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
                icon_box.append(&file_icon);

                let center = GtkBox::new(Orientation::Vertical, 3);
                center.set_hexpand(true);
                center.set_valign(Align::Center);

                let top_line = GtkBox::new(Orientation::Horizontal, 10);
                let filename_label = Label::new(None);
                filename_label.set_xalign(0.0);
                filename_label.set_hexpand(true);
                filename_label.set_single_line_mode(true);
                filename_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                filename_label.add_css_class("lindm-filename-label");

                let metric_label = Label::new(None);
                metric_label.set_xalign(1.0);
                metric_label.set_single_line_mode(true);
                metric_label.add_css_class("lindm-numeric");
                metric_label.add_css_class("lindm-row-metric");
                metric_label.add_css_class("dim-label");

                top_line.append(&filename_label);
                top_line.append(&metric_label);

                let progress_bar = ProgressBar::new();
                progress_bar.add_css_class("lindm-inline-progress");
                progress_bar.set_hexpand(true);
                progress_bar.set_visible(false);
                progress_bar.set_accessible_role(gtk4::AccessibleRole::Presentation);

                let meta_label = Label::new(None);
                meta_label.set_xalign(0.0);
                meta_label.set_single_line_mode(true);
                meta_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                meta_label.add_css_class("lindm-numeric");
                meta_label.add_css_class("lindm-row-meta");
                meta_label.add_css_class("dim-label");

                center.append(&top_line);
                center.append(&progress_bar);
                center.append(&meta_label);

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
                    metric_label,
                    progress_bar,
                    meta_label,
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

        // Quiet, unboxed Empty State (no nested card border)
        let empty_box = GtkBox::new(Orientation::Vertical, 10);
        empty_box.set_valign(Align::Center);
        empty_box.set_halign(Align::Center);
        empty_box.add_css_class("lindm-empty-box");

        let empty_icon = Image::from_icon_name("folder-download-symbolic");
        empty_icon.set_pixel_size(36);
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

        let (empty_add_btn, _) = make_icon_text_button("list-add-symbolic", "Add URL");
        empty_add_btn.add_css_class("suggested-action");
        empty_add_btn.add_css_class("lindm-primary-btn");
        empty_add_btn.set_tooltip_text(Some("Add download URL (Ctrl+N)"));
        empty_add_btn.update_property(&[gtk4::accessible::Property::Label("Add URL")]);
        empty_add_btn.set_halign(Align::Center);
        empty_add_btn.set_margin_top(6);
        empty_add_btn.set_visible(false);

        let empty_clear_btn = Button::with_label("Clear Search");
        empty_clear_btn.set_halign(Align::Center);
        empty_clear_btn.set_margin_top(6);
        empty_clear_btn.set_visible(false);

        empty_box.append(&empty_icon);
        empty_box.append(&empty_label);
        empty_box.append(&empty_subtitle_label);
        empty_box.append(&empty_add_btn);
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
            .transition_duration(120)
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

        let segment_box = GtkBox::new(Orientation::Vertical, 5);
        let seg_scroller = ScrolledWindow::builder()
            .min_content_height(120)
            .max_content_height(200)
            .hscrollbar_policy(PolicyType::Never)
            .child(&segment_box)
            .build();
        drawer_box.append(&seg_scroller);
        drawer_revealer.set_child(Some(&drawer_box));
        downloads_page.append(&drawer_revealer);

        // Calm Bottom Telemetry Strip
        let status_bar = GtkBox::new(Orientation::Horizontal, 8);
        status_bar.add_css_class("lindm-status-bar");
        let status_dot = GtkBox::new(Orientation::Horizontal, 0);
        status_dot.set_valign(Align::Center);
        status_dot.add_css_class("lindm-status-dot");
        status_dot.add_css_class("lindm-dot-connecting");
        status_dot.set_accessible_role(gtk4::AccessibleRole::Presentation);

        let status_label = Label::new(Some("Connecting to LinDM..."));
        status_label.set_halign(Align::Start);
        status_label.set_hexpand(true);
        status_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        status_label.add_css_class("dim-label");

        let selection_count_label = Label::new(None);
        selection_count_label.add_css_class("dim-label");
        selection_count_label.add_css_class("lindm-numeric");
        selection_count_label.set_visible(false);
        let selection_sep = Separator::new(Orientation::Vertical);
        selection_sep.set_visible(false);

        let speed_label = Label::new(None);
        speed_label.add_css_class("lindm-numeric");
        speed_label.add_css_class("lindm-status-downloading");
        speed_label.add_css_class("lindm-speed-badge");
        speed_label.set_visible(false);
        let speed_sep = Separator::new(Orientation::Vertical);
        speed_sep.set_visible(false);

        let summary_count_label = Label::new(Some("0 active · 0 total"));
        summary_count_label.add_css_class("dim-label");
        summary_count_label.add_css_class("lindm-numeric");

        status_bar.append(&status_dot);
        status_bar.append(&status_label);
        status_bar.append(&selection_count_label);
        status_bar.append(&selection_sep);
        status_bar.append(&speed_label);
        status_bar.append(&speed_sep);
        status_bar.append(&summary_count_label);
        downloads_page.append(&status_bar);

        let settings_slot = GtkBox::new(Orientation::Vertical, 0);
        settings_slot.set_vexpand(true);
        settings_slot.set_hexpand(true);

        let workspace_stack = Stack::new();
        workspace_stack.set_transition_type(StackTransitionType::None);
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
            settings_nav_label,
            rail_manual_compact: Cell::new(None),
            rail_is_compact: Cell::new(false),
            active_filter,
            workspace_stack,
            settings_slot,
            inline_settings: RefCell::new(None),
            view_title_label,
            view_count_pill,
            back_to_downloads_btn,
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
            empty_add_btn,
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
            status_dot,
            status_label,
            status_generation: Rc::new(Cell::new(0)),
            footer_conn: Rc::new(Cell::new(FooterConnection::Connecting)),
            disconnected_reason: Rc::new(RefCell::new(None)),
            selection_count_label,
            selection_sep,
            speed_label,
            speed_sep,
            summary_count_label,
            progress_windows: RefCell::new(HashMap::new()),
            add_url_dialog: RefCell::new(None),
            delete_dialog: RefCell::new(None),
            properties_dialog: RefCell::new(None),
        });

        controller.wire_signals(&drawer_close, &search_close_btn);
        controller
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
        if let Some(child) = self.settings_nav_btn.child() {
            child.set_halign(nav_row_align);
        }
        for nav in &self.nav_buttons {
            nav.label.set_visible(!compact);
            if let Some(child) = nav.button.child() {
                child.set_halign(nav_row_align);
            }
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
            let show_pill = !compact && (n > 0 || *filter == QueueFilter::All);
            nav.count_label.set_visible(show_pill);
        }
        if !self.is_settings_open() {
            let active_count = counts.for_filter(self.active_filter.get());
            self.view_count_pill.set_text(&active_count.to_string());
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

        // Settings rail button & header Back to Downloads button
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
        {
            let ctrl = self.clone();
            self.back_to_downloads_btn.connect_clicked(move |_| {
                ctrl.close_inline_settings();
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
                    ctrl.open_properties_dialog(&so.string());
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
            self.empty_add_btn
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
            &[("Pause", "row.pause"), ("Resume", "row.resume")][..],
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

    fn apply_footer_dot(dot: &GtkBox, conn: FooterConnection) {
        let target = match conn {
            FooterConnection::Ready => "lindm-dot-ready",
            FooterConnection::Connecting => "lindm-dot-connecting",
            FooterConnection::Disconnected => "lindm-dot-error",
        };
        for cls in ["lindm-dot-ready", "lindm-dot-connecting", "lindm-dot-error"] {
            if cls == target {
                if !dot.has_css_class(cls) {
                    dot.add_css_class(cls);
                }
            } else if dot.has_css_class(cls) {
                dot.remove_css_class(cls);
            }
        }
    }

    fn restore_idle_status_label(
        lbl: &Label,
        conn: FooterConnection,
        disconnected_reason: Option<&str>,
    ) {
        match conn {
            FooterConnection::Disconnected => {
                Self::apply_status_style(lbl, true);
                let text = match disconnected_reason {
                    Some(reason) if !reason.is_empty() => format!("Disconnected: {reason}"),
                    _ => "Disconnected".to_string(),
                };
                lbl.set_text(&text);
            }
            FooterConnection::Connecting => {
                Self::apply_status_style(lbl, false);
                lbl.set_text("Connecting to LinDM...");
            }
            FooterConnection::Ready => {
                Self::apply_status_style(lbl, false);
                lbl.set_text("Ready");
            }
        }
    }

    fn set_transient_status(&self, msg: &str) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        self.status_label.remove_css_class("lindm-status-error");
        self.status_label.remove_css_class("dim-label");
        self.status_label.set_text(msg);
        let gen_ref = self.status_generation.clone();
        let lbl_w = self.status_label.downgrade();
        let conn_ref = self.footer_conn.clone();
        let disc_ref = self.disconnected_reason.clone();
        glib::timeout_add_local_once(STATUS_TRANSIENT_TTL, move || {
            if gen_ref.get() == next_gen {
                if let Some(lbl) = lbl_w.upgrade() {
                    Self::restore_idle_status_label(
                        &lbl,
                        conn_ref.get(),
                        disc_ref.borrow().as_deref(),
                    );
                }
            }
        });
    }

    fn set_sticky_status(&self, msg: &str) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        Self::apply_status_style(&self.status_label, false);
        self.status_label.set_text(msg);
    }

    fn set_error_status(&self, msg: &str) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        Self::apply_status_style(&self.status_label, true);
        self.status_label.set_text(msg);
    }

    fn clear_status(&self) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        Self::restore_idle_status_label(
            &self.status_label,
            self.footer_conn.get(),
            self.disconnected_reason.borrow().as_deref(),
        );
    }

    fn set_connection_disconnected(&self, reason: &str) {
        let sanitized = sanitize_disconnect_message(reason);
        *self.disconnected_reason.borrow_mut() = Some(sanitized.clone());
        self.footer_conn.set(FooterConnection::Disconnected);
        Self::apply_footer_dot(&self.status_dot, FooterConnection::Disconnected);
        let text = if sanitized.is_empty() {
            "Disconnected".to_string()
        } else {
            format!("Disconnected: {sanitized}")
        };
        self.set_error_status(&text);
        self.update_search_and_empty_state();
    }

    fn set_connection_connected(&self) {
        *self.disconnected_reason.borrow_mut() = None;
        self.footer_conn.set(FooterConnection::Ready);
        Self::apply_footer_dot(&self.status_dot, FooterConnection::Ready);
        self.clear_status();
        self.update_search_and_empty_state();
    }

    fn refresh_footer_speed(&self) {
        let speed_bps = self.model.borrow().aggregate_speed_bps();
        if speed_bps > 0 {
            let text = format!("↓ {}", format_speed(speed_bps));
            if self.speed_label.text().as_str() != text {
                self.speed_label.set_text(&text);
            }
            self.speed_label.set_visible(true);
            self.speed_sep.set_visible(true);
        } else {
            if !self.speed_label.text().is_empty() {
                self.speed_label.set_text("");
            }
            self.speed_label.set_visible(false);
            self.speed_sep.set_visible(false);
        }
    }

    fn refresh_status_counts(&self) {
        let selected = self.selected_ids.borrow().len();
        if selected > 0 {
            self.selection_count_label
                .set_text(&format!("{selected} selected"));
            self.selection_count_label.set_visible(true);
            self.selection_sep.set_visible(true);
        } else {
            self.selection_count_label.set_text("");
            self.selection_count_label.set_visible(false);
            self.selection_sep.set_visible(false);
        }
        self.refresh_footer_speed();
        let model = self.model.borrow();
        let active = model.active_count();
        let total = model.len();
        self.summary_count_label
            .set_text(&format!("{active} active · {total} total"));
        drop(model);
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
                self.empty_add_btn.set_visible(false);
                self.empty_clear_btn.set_visible(false);
            } else if !self.model.borrow().is_initialized() {
                self.empty_icon
                    .set_icon_name(Some("folder-download-symbolic"));
                self.empty_icon.remove_css_class("lindm-empty-icon-error");
                self.empty_label.set_text("Connecting to LinDM...");
                self.empty_subtitle_label
                    .set_text("Loading your download list from the background service.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_add_btn.set_visible(false);
                self.empty_clear_btn.set_visible(false);
            } else if has_query {
                self.empty_icon.set_icon_name(Some("edit-find-symbolic"));
                self.empty_icon.remove_css_class("lindm-empty-icon-error");
                self.empty_label.set_text("No matching downloads");
                self.empty_subtitle_label
                    .set_text("No downloads match your search query.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_add_btn.set_visible(false);
                self.empty_clear_btn.set_label("Clear Search");
                self.empty_clear_btn.set_visible(true);
            } else {
                self.empty_icon
                    .set_icon_name(Some("folder-download-symbolic"));
                self.empty_icon.remove_css_class("lindm-empty-icon-error");
                self.empty_label.set_text("No downloads yet");
                self.empty_subtitle_label
                    .set_text("Add a link to start downloading, or press Ctrl+N.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_add_btn.set_visible(true);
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
            self.empty_add_btn.set_visible(false);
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

        let title_lbl = Label::new(Some("Add Download URL"));
        title_lbl.set_halign(Align::Start);
        title_lbl.add_css_class("lindm-prop-title");
        root.append(&title_lbl);

        let grid = Grid::new();
        grid.set_row_spacing(10);
        grid.set_column_spacing(12);

        let url_entry = Entry::builder()
            .placeholder_text("https://example.com/file.iso")
            .hexpand(true)
            .build();
        if let Some(url) = initial_url {
            url_entry.set_text(&url);
        }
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

        let url_lbl = Label::new(Some("URL:"));
        url_lbl.set_halign(Align::End);
        url_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            url_lbl.upcast_ref()
        ])]);
        let file_lbl = Label::new(Some("Save as:"));
        file_lbl.set_halign(Align::End);
        filename_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            file_lbl.upcast_ref()
        ])]);
        let ref_lbl = Label::new(Some("Referer:"));
        ref_lbl.set_halign(Align::End);
        referer_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            ref_lbl.upcast_ref()
        ])]);
        let checksum_lbl = Label::new(Some("Checksum:"));
        checksum_lbl.set_halign(Align::End);
        checksum_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            checksum_lbl.upcast_ref()
        ])]);

        grid.attach(&url_lbl, 0, 0, 1, 1);
        grid.attach(&url_entry, 1, 0, 1, 1);
        grid.attach(&file_lbl, 0, 1, 1, 1);
        grid.attach(&filename_entry, 1, 1, 1, 1);
        grid.attach(&ref_lbl, 0, 2, 1, 1);
        grid.attach(&referer_entry, 1, 2, 1, 1);
        grid.attach(&checksum_lbl, 0, 3, 1, 1);
        grid.attach(&checksum_entry, 1, 3, 1, 1);
        root.append(&grid);

        let err_label = Label::new(None);
        err_label.set_halign(Align::Start);
        err_label.set_wrap(true);
        err_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        err_label.set_max_width_chars(52);
        err_label.add_css_class("lindm-status-error");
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
                return;
            }
            let Some(client) = ctrl.client.borrow().clone() else {
                err_w.remove_css_class("dim-label");
                err_w.add_css_class("lindm-status-error");
                err_w.set_text("Not connected to LinDM yet.");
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
        let (ids, completed_ids, single_name, summary) = {
            let selected = self.selected_ids.borrow();
            let model = self.model.borrow();
            let views: Vec<&DownloadView> =
                selected.iter().filter_map(|id| model.get(id)).collect();
            if views.is_empty() {
                return;
            }
            let summary = SelectionSummary::from_views(&views);
            let completed_ids = snapshot_completed_ids(&views);
            let single_name = (views.len() == 1).then(|| views[0].item.filename.clone());
            (
                views.iter().map(|v| v.item.id.clone()).collect::<Vec<_>>(),
                completed_ids,
                single_name,
                summary,
            )
        };

        let can_delete_disk = summary.completed_present > 0;
        let effective_mode = if can_delete_disk {
            initial_mode
        } else {
            RemoveMode::RemoveFromList
        };

        let is_single = single_name.is_some();
        let title_for_mode = move |mode: RemoveMode| -> &'static str {
            match (mode, is_single) {
                (RemoveMode::RemoveFromList, true) => "Remove Download",
                (RemoveMode::RemoveFromList, false) => "Remove Downloads",
                (RemoveMode::DeleteFileKeepHistory, true) => "Delete File",
                (RemoveMode::DeleteFileKeepHistory, false) => "Delete Files",
                (RemoveMode::RemoveAndDeleteFile, true) => "Remove and Delete File",
                (RemoveMode::RemoveAndDeleteFile, false) => "Remove and Delete Files",
            }
        };

        let dialog = Window::builder()
            .title(title_for_mode(effective_mode))
            .transient_for(&self.window)
            .modal(true)
            .default_width(440)
            .resizable(false)
            .build();
        attach_dark_class_sync(&dialog);

        let root = GtkBox::new(Orientation::Vertical, 12);
        set_margins(&root, 18);

        let (heading_text, heading_tooltip) = match single_name {
            Some(name) => {
                let display = middle_truncate_chars(&name, 72);
                let tip = (display != name).then_some(name);
                let text = if can_delete_disk {
                    format!("Manage \"{display}\"?")
                } else {
                    format!("Remove \"{display}\" from list?")
                };
                (text, tip)
            }
            None => {
                let text = if can_delete_disk {
                    format!("Manage {} selected downloads?", summary.total)
                } else {
                    format!("Remove {} selected downloads from list?", summary.total)
                };
                (text, None)
            }
        };
        let heading = Label::builder()
            .label(&heading_text)
            .halign(Align::Start)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .max_width_chars(46)
            .build();
        heading.add_css_class("lindm-prop-title");
        if let Some(tip) = heading_tooltip {
            heading.set_tooltip_text(Some(&tip));
        }
        root.append(&heading);

        if summary.total > 1 {
            let parts: Vec<String> = [
                (summary.pausable, "active/queued"),
                (summary.resumable, "paused/failed"),
                (summary.completed, "completed"),
            ]
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, label)| format!("{n} {label}"))
            .collect();
            let detail = Label::builder()
                .label(parts.join(" · "))
                .halign(Align::Start)
                .build();
            detail.add_css_class("dim-label");
            root.append(&detail);
        }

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
            root.append(&rb_remove_list);
            root.append(&rb_delete_file_only);
            root.append(&rb_remove_and_delete);
        }

        let has_incomplete = summary.pausable > 0 || summary.resumable > 0;
        let warning_for_mode = move |mode: RemoveMode| -> String {
            let base = mode.warning_text();
            if has_incomplete && mode != RemoveMode::DeleteFileKeepHistory {
                if base.is_empty() {
                    "Active or paused downloads will be aborted and partial (.part) data deleted."
                        .to_string()
                } else {
                    format!(
                        "{base} Active or paused downloads will also be aborted and partial data deleted."
                    )
                }
            } else {
                base.to_string()
            }
        };
        let apply_confirm_style = |btn: &Button, mode: RemoveMode| match mode {
            RemoveMode::DeleteFileKeepHistory | RemoveMode::RemoveAndDeleteFile => {
                btn.remove_css_class("suggested-action");
                btn.remove_css_class("lindm-primary-btn");
                btn.add_css_class("destructive-action");
            }
            RemoveMode::RemoveFromList => {
                btn.remove_css_class("destructive-action");
                btn.add_css_class("suggested-action");
                btn.add_css_class("lindm-primary-btn");
            }
        };

        let initial_warn = warning_for_mode(effective_mode);
        let warn_lbl = Label::builder()
            .label(&initial_warn)
            .halign(Align::Start)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .max_width_chars(46)
            .visible(!initial_warn.is_empty())
            .build();
        warn_lbl.add_css_class("lindm-status-error");
        root.append(&warn_lbl);

        root.append(&Separator::new(Orientation::Horizontal));

        let buttons = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .halign(Align::End)
            .build();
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
            let confirm = confirm_btn.downgrade();
            let dlg_title = dialog.downgrade();
            rb.connect_toggled(move |btn| {
                if btn.is_active() {
                    mode_cell.set(mode);
                    let txt = warning_for_mode(mode);
                    if let Some(w) = warn.upgrade() {
                        w.set_text(&txt);
                        w.set_visible(!txt.is_empty());
                    }
                    if let Some(c) = confirm.upgrade() {
                        c.set_label(mode.confirm_label());
                        apply_confirm_style(&c, mode);
                    }
                    if let Some(d) = dlg_title.upgrade() {
                        d.set_title(Some(title_for_mode(mode)));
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
            self.back_to_downloads_btn.set_visible(true);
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
        self.back_to_downloads_btn.set_visible(true);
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
        self.view_count_pill.set_visible(true);
        self.back_to_downloads_btn.set_visible(false);
        self.downloads_header_controls.set_visible(true);
        if self.settings_nav_btn.is_active() {
            self.settings_nav_btn.set_active(false);
        }
        self.refresh_queue_counts();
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
            if let Some(view) = self.model.borrow().get(id) {
                apply_view_to_progress_window(&existing, view);
            }
            bring_window_to_front(&existing.window);
            return;
        }
        let Some(view) = self.model.borrow().get(id).cloned() else {
            return;
        };

        let win = Window::builder()
            .application(&self.app)
            .title(format_progress_window_title(&view))
            .default_width(510)
            .default_height(390)
            .height_request(320)
            .resizable(true)
            .build();
        attach_dark_class_sync(&win);
        let window_group = isolate_window_in_group(&win);

        let root = GtkBox::new(Orientation::Vertical, 12);
        set_margins(&root, 16);

        let body = GtkBox::new(Orientation::Vertical, 10);

        let grid = Grid::new();
        grid.set_row_spacing(6);
        grid.set_column_spacing(12);

        let url_row = GtkBox::new(Orientation::Horizontal, 6);
        url_row.set_hexpand(true);
        let url_label = Label::new(Some(&view.item.url));
        url_label.set_halign(Align::Start);
        url_label.set_hexpand(true);
        url_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        url_label.set_tooltip_text(Some(&view.item.url));
        let copy_url_btn = Button::with_label("Copy");
        copy_url_btn.add_css_class("flat");
        url_row.append(&url_label);
        url_row.append(&copy_url_btn);

        let make_val_label = |mono: bool| {
            let lbl = Label::new(None);
            lbl.set_halign(Align::Start);
            lbl.set_hexpand(true);
            lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            if mono {
                lbl.add_css_class("lindm-mono");
            }
            lbl
        };

        let status_label = make_val_label(false);
        status_label.add_css_class("lindm-numeric");
        let size_label = make_val_label(true);
        let downloaded_label = make_val_label(true);
        let speed_label = make_val_label(true);
        let eta_label = make_val_label(true);
        let resumable_label = make_val_label(false);

        attach_kv_row(&grid, 0, "Download URL:", &url_row);
        attach_kv_row(&grid, 1, "Status:", &status_label);
        attach_kv_row(&grid, 2, "File Size:", &size_label);
        attach_kv_row(&grid, 3, "Downloaded:", &downloaded_label);
        attach_kv_row(&grid, 4, "Speed:", &speed_label);
        attach_kv_row(&grid, 5, "Remaining Time:", &eta_label);
        attach_kv_row(&grid, 6, "Resumable:", &resumable_label);
        body.append(&grid);

        let progress_bar = ProgressBar::new();
        progress_bar.add_css_class("lindm-seg-progress");
        progress_bar.add_css_class("lindm-inline-progress");
        progress_bar.set_hexpand(true);
        body.append(&progress_bar);

        let segments_label = Label::new(Some("Segments: 0"));
        segments_label.set_halign(Align::Start);
        segments_label.add_css_class("dim-label");
        segments_label.add_css_class("lindm-numeric");
        body.append(&segments_label);

        let segments_data: Rc<RefCell<(Vec<SegmentSnapshot>, Option<u64>)>> = Rc::new(
            RefCell::new((view.item.segments.clone(), view.item.total_bytes)),
        );
        let segment_strip = DrawingArea::new();
        segment_strip.set_content_height(14);
        segment_strip.set_hexpand(true);
        let strip_data = segments_data.clone();
        segment_strip.set_draw_func(move |area, cr, width, height| {
            let (ref segs, total_opt) = *strip_data.borrow();
            let w = f64::from(width.max(1));
            let h = f64::from(height.max(1));
            let fg = area.color();
            let fg_r = f64::from(fg.red());
            let fg_g = f64::from(fg.green());
            let fg_b = f64::from(fg.blue());
            let is_dark = (0.2126 * fg_r + 0.7152 * fg_g + 0.0722 * fg_b) > 0.5;

            cr.set_source_rgba(fg_r, fg_g, fg_b, 0.14);
            cr.rectangle(0.0, 0.0, w, h);
            let _ = cr.fill();

            for (i, slice) in segment_bar_slices(segs, total_opt).into_iter().enumerate() {
                let x0 = slice.start_frac * w;
                let fill_w = slice.fill_frac * w;
                if slice.completed {
                    if is_dark {
                        // #4ADE80
                        cr.set_source_rgba(0.290, 0.871, 0.502, 0.94);
                    } else {
                        // #137538
                        cr.set_source_rgba(0.075, 0.459, 0.220, 0.94);
                    }
                } else if is_dark {
                    // #F1892D Signal Tangerine
                    cr.set_source_rgba(0.945, 0.537, 0.176, 0.96);
                } else {
                    // #C45A08 Burnt Tangerine
                    cr.set_source_rgba(0.769, 0.353, 0.031, 0.96);
                }
                if fill_w > 0.0 {
                    cr.rectangle(x0, 0.0, fill_w, h);
                    let _ = cr.fill();
                }
                if i > 0 {
                    cr.set_source_rgba(fg_r, fg_g, fg_b, 0.28);
                    cr.set_line_width(1.0);
                    cr.move_to(x0, 0.0);
                    cr.line_to(x0, h);
                    let _ = cr.stroke();
                }
            }

            cr.set_source_rgba(fg_r, fg_g, fg_b, 0.40);
            cr.set_line_width(1.0);
            cr.rectangle(0.5, 0.5, (w - 1.0).max(0.0), (h - 1.0).max(0.0));
            let _ = cr.stroke();
        });
        body.append(&segment_strip);

        let body_scroller = ScrolledWindow::builder()
            .vexpand(true)
            .min_content_height(220)
            .hscrollbar_policy(PolicyType::Never)
            .child(&body)
            .build();
        root.append(&body_scroller);

        let action_error_label = Label::new(None);
        action_error_label.set_halign(Align::Start);
        action_error_label.set_wrap(true);
        action_error_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        action_error_label.add_css_class("lindm-status-error");
        action_error_label.set_visible(false);
        root.append(&action_error_label);

        root.append(&Separator::new(Orientation::Horizontal));

        let actions = GtkBox::new(Orientation::Horizontal, 8);
        actions.set_halign(Align::End);
        let cancel_btn = Button::with_label("Cancel Download");
        cancel_btn.add_css_class("destructive-action");
        cancel_btn.set_tooltip_text(Some("Abort download and remove partial data"));
        let close_btn = Button::with_label("Close");
        close_btn.set_tooltip_text(Some("Close this window without stopping the download"));
        let pause_resume_btn = Button::with_label("Pause");
        actions.append(&cancel_btn);
        actions.append(&close_btn);
        actions.append(&pause_resume_btn);
        root.append(&actions);

        let confirm_box = GtkBox::new(Orientation::Vertical, 6);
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
        root.append(&confirm_box);

        win.set_child(Some(&root));

        let current_status = Rc::new(Cell::new(view.item.status));
        let rpc_in_flight = Rc::new(Cell::new(false));
        let state = ProgressWindowState {
            window: win.clone(),
            _window_group: window_group,
            url_label: url_label.clone(),
            status_label,
            size_label,
            downloaded_label,
            speed_label,
            eta_label,
            resumable_label,
            progress_bar,
            segments_label,
            segment_strip,
            segments_data,
            pause_resume_btn: pause_resume_btn.clone(),
            action_error_label: action_error_label.clone(),
            rpc_in_flight: rpc_in_flight.clone(),
            current_status: current_status.clone(),
        };
        apply_view_to_progress_window(&state, &view);

        {
            let url_lbl = url_label.downgrade();
            let ctrl = self.clone();
            copy_url_btn.connect_clicked(move |btn| {
                if let Some(lbl) = url_lbl.upgrade() {
                    if copy_to_clipboard(&lbl.text()) {
                        ctrl.set_transient_status("URL copied to clipboard");
                        btn.set_label("Copied");
                        let btn_reset = btn.downgrade();
                        glib::timeout_add_local_once(Duration::from_secs(2), move || {
                            if let Some(b) = btn_reset.upgrade() {
                                b.set_label("Copy");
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
        if let Some(view) = self.model.borrow().get(id) {
            apply_view_to_progress_window(&state, view);
        }
    }

    fn sync_all_progress_windows(&self) {
        let open_ids: Vec<String> = self.progress_windows.borrow().keys().cloned().collect();
        for id in open_ids {
            let view_opt = self.model.borrow().get(&id).cloned();
            match view_opt {
                Some(view) if view.item.status != PersistedStatus::Completed => {
                    if let Some(state) = self.progress_windows.borrow().get(&id).cloned() {
                        apply_view_to_progress_window(&state, &view);
                    }
                }
                _ => {
                    self.close_progress_window(&id);
                }
            }
        }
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

fn apply_view_to_progress_window(state: &ProgressWindowState, view: &DownloadView) {
    let title = format_progress_window_title(view);
    if state.window.title().as_deref() != Some(title.as_str()) {
        state.window.set_title(Some(&title));
    }
    if state.url_label.text().as_str() != view.item.url {
        state.url_label.set_text(&view.item.url);
    }
    if state.url_label.tooltip_text().as_deref() != Some(view.item.url.as_str()) {
        state.url_label.set_tooltip_text(Some(&view.item.url));
    }
    state.status_label.set_text(&format_progress_status(view));
    state
        .size_label
        .set_text(&format_progress_file_size(view.item.total_bytes));
    state
        .downloaded_label
        .set_text(&format_progress_downloaded(view));
    state
        .speed_label
        .set_text(&format_speed_precise(view.speed_bps));
    state
        .eta_label
        .set_text(&format_eta_verbose(view.eta_seconds));

    state
        .resumable_label
        .set_text(if view.item.resumable { "Yes" } else { "No" });

    match view.progress_fraction() {
        Some(frac) => state.progress_bar.set_fraction(frac),
        None if is_pausable_status(view.item.status) || view.verifying => {
            state.progress_bar.pulse();
        }
        None => state.progress_bar.set_fraction(0.0),
    }

    state
        .segments_label
        .set_text(&format!("Segments: {}", view.item.segments.len()));
    *state.segments_data.borrow_mut() = (view.item.segments.clone(), view.item.total_bytes);
    state.segment_strip.queue_draw();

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
    assert_eq!(
        ctrl.summary_count_label.text().as_str(),
        "1 active · 4 total"
    );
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

    // Responsive narrow width <= 780px collapses rail to 56px; wider restores 192px.
    ctrl.sync_rail_for_window_width(780);
    assert!(ctrl.rail_is_compact.get());
    assert_eq!(ctrl.rail_box.width_request(), RAIL_COMPACT_WIDTH);
    for nav in &ctrl.nav_buttons {
        assert_eq!(nav.button.child().map(|w| w.halign()), Some(Align::Center));
    }
    assert_eq!(
        ctrl.settings_nav_btn.child().map(|w| w.halign()),
        Some(Align::Center)
    );
    ctrl.sync_rail_for_window_width(980);
    assert!(!ctrl.rail_is_compact.get());
    assert_eq!(ctrl.rail_box.width_request(), RAIL_EXPANDED_WIDTH);
    for nav in &ctrl.nav_buttons {
        assert_eq!(nav.button.child().map(|w| w.halign()), Some(Align::Fill));
    }
    assert_eq!(
        ctrl.settings_nav_btn.child().map(|w| w.halign()),
        Some(Align::Fill)
    );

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
    fn priority3_inline_progress_footer_telemetry_and_empty_state_isolation() -> anyhow::Result<()>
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

            assert!(ctrl.status_dot.has_css_class("lindm-dot-connecting"));
            assert!(!ctrl.empty_add_btn.is_visible());
            assert!(!ctrl.speed_label.is_visible());

            ctrl.set_connection_disconnected("connection refused");
            assert!(ctrl.status_dot.has_css_class("lindm-dot-error"));
            assert!(ctrl.status_label.has_css_class("lindm-status-error"));
            assert!(ctrl.status_label.text().contains("Disconnected"));
            assert!(!ctrl.empty_add_btn.is_visible());

            ctrl.set_connection_connected();
            assert!(ctrl.status_dot.has_css_class("lindm-dot-ready"));
            assert_eq!(ctrl.status_label.text().as_str(), "Ready");

            let mut active = sample_download_item("dl-active");
            active.speed_bps = 1_500_000;
            let mut done = sample_download_item("dl-done");
            done.status = PersistedStatus::Completed;
            done.speed_bps = 0;
            ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(vec![active, done]));
            assert!(ctrl.speed_label.is_visible());
            assert!(ctrl.speed_label.text().starts_with("↓ "));

            ctrl.window.destroy();
            Ok(())
        })
    }
}
