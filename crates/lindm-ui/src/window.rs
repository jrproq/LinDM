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
    CheckButton, ColumnView, ColumnViewColumn, ColumnViewSorter, CssProvider, CustomFilter,
    CustomSorter, DrawingArea, Entry, EventControllerKey, EventControllerMotion,
    EventSequenceState, FilterChange, FilterListModel, GestureClick, GestureDrag, Grid, HeaderBar,
    Image, Label, ListItem, MultiSelection, Orientation, PolicyType, PopoverMenu, ProgressBar,
    PropagationPhase, Revealer, RevealerTransitionType, ScrolledWindow, SearchEntry, Separator,
    Shortcut, ShortcutController, ShortcutScope, ShortcutTrigger, SignalListItemFactory,
    SortListModel, SortType, SorterChange, Stack, StringObject, ToggleButton, Window, WindowGroup,
    INVALID_LIST_POSITION,
};
use lindm_client::{
    apply_never_show_completion_dialog, clamp_metric_column_width, clipboard_download_url,
    compare_download_views, completion_dialog_subtitle, count_label, detect_newly_started_ids,
    drag_divider_from_anchor, filter_view_ids, format_bandwidth, format_batch_status, format_bytes,
    format_eta_verbose, format_last_try, format_pairing_banner_label, format_progress_downloaded,
    format_progress_file_size, format_progress_status, format_progress_window_title,
    format_properties_file_size, format_properties_status, format_remaining_time, format_speed,
    format_speed_precise, format_table_size, format_table_status, format_timestamp_local,
    is_pausable_status, is_resumable_status, last_try_timestamp, load_ui_layout, load_ui_theme,
    matches_search, metric_widths_changed, non_empty_trimmed, parent_folder,
    persist_disable_completion_dialog, redownload_request, reset_divider_metrics,
    sanitize_disconnect_message, save_ui_layout, segment_bar_slices, segment_fraction,
    should_delete_file_for, snapshot_completed_ids, CreateDownloadRequest, DaemonClient,
    DaemonEndpoint, DaemonEvent, DownloadItem, DownloadTableModel, DownloadView, PairingQueue,
    PairingRequest, RemoveMode, SelectionSummary, SettingsTab, SortColumn, SortDirection,
    TableColumnLayout, UiLayoutPrefs, UiTheme, DEFAULT_METRIC_COLUMN_WIDTHS, METRIC_COLUMN_COUNT,
    PAIRING_APPROVE_DELAY, PAIRING_BANNER_TTL, TABLE_COLUMN_COUNT, UI_LAYOUT_VERSION,
};
use lindm_core::{validate_download_url, PersistedStatus, SegmentSnapshot, Settings};
use tokio::sync::{mpsc, watch};

use crate::settings_dialog::open_settings_dialog;
use crate::tray::{
    open_http_url, open_with_default_app, send_completion_notification, spawn_tray, LindmTray,
    TrayCommand,
};

pub const APP_ID: &str = "io.github.lindm.ui";
pub const APP_ICON_NAME: &str = "lindm";
pub const MAIN_WINDOW_DEFAULT_WIDTH: i32 = 980;
const LINUX_UPDATE_COMMAND: &str =
    "curl -fsSL https://raw.githubusercontent.com/jrproq/LinDM/main/install.sh | bash";
const STATUS_TRANSIENT_TTL: Duration = Duration::from_secs(4);
const LAYOUT_SAVE_DEBOUNCE: Duration = Duration::from_millis(250);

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

fn is_focus_inside_table_row(widget: &gtk4::Widget, column_view: &ColumnView) -> bool {
    let mut cur = Some(widget.clone());
    while let Some(w) = cur {
        if w == *column_view {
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
/* LinDM Precision Transfer Workbench (theme-aware GTK4 CSS) */
.lindm-headerbar {
    background-color: alpha(currentColor, 0.035);
    border-bottom: 1px solid alpha(currentColor, 0.16);
    padding-top: 3px;
    padding-bottom: 3px;
}
.lindm-brand-title {
    font-weight: 700;
    font-size: 1.02em;
    letter-spacing: -0.01em;
}
.lindm-tool-group {
    background-color: alpha(currentColor, 0.045);
    border: 1px solid alpha(currentColor, 0.12);
    border-radius: 6px;
    padding: 2px;
}
.lindm-tool-group button,
.lindm-tool-group togglebutton {
    border-radius: 4px;
    min-height: 24px;
    padding: 2px 8px;
}
.lindm-tool-group togglebutton:checked {
    background-color: rgba(29, 78, 216, 0.14);
    color: #1D4ED8;
}
.lindm-dark .lindm-tool-group togglebutton:checked {
    background-color: rgba(110, 180, 255, 0.18);
    color: #6EB4FF;
}
.lindm-icon-btn {
    min-width: 28px;
    padding: 2px 6px;
}
button.suggested-action.lindm-primary-btn {
    background-image: none;
    background-color: #1D4ED8;
    color: #FFFFFF;
    border: 1px solid #1E40AF;
    border-radius: 6px;
    font-weight: 600;
    padding: 3px 12px;
    min-height: 28px;
}
button.suggested-action.lindm-primary-btn:hover {
    background-color: #1E40AF;
}
button.suggested-action.lindm-primary-btn:active {
    background-color: #1E3A8A;
}
.lindm-dark button.suggested-action.lindm-primary-btn {
    background-color: #266AE6;
    border-color: #1E58C7;
    color: #FFFFFF;
}
.lindm-dark button.suggested-action.lindm-primary-btn:hover {
    background-color: #2C6EE6;
}
.lindm-dark button.suggested-action.lindm-primary-btn:active {
    background-color: #1E58C7;
}
button.suggested-action.lindm-primary-btn:disabled,
.lindm-dark button.suggested-action.lindm-primary-btn:disabled {
    background-image: none;
    background-color: alpha(currentColor, 0.08);
    color: alpha(currentColor, 0.45);
    border-color: alpha(currentColor, 0.14);
}
.lindm-search-bar {
    background-color: alpha(currentColor, 0.03);
    padding: 7px 12px;
    border-bottom: 1px solid alpha(currentColor, 0.16);
}
.lindm-count-pill {
    background-color: alpha(currentColor, 0.08);
    border-radius: 4px;
    padding: 2px 7px;
    font-size: 0.85em;
}
.lindm-column-view header {
    background-color: alpha(currentColor, 0.045);
    border-bottom: 1px solid alpha(currentColor, 0.16);
}
.lindm-column-view header button {
    font-weight: 700;
    font-size: 0.85em;
    letter-spacing: 0.015em;
    padding: 5px 8px;
    min-height: 28px;
}
.lindm-column-view row {
    min-height: 36px;
}
.lindm-column-view row cell {
    padding-left: 0;
    padding-right: 0;
}
.lindm-column-view row:not(:selected):nth-child(even) {
    background-color: alpha(currentColor, 0.02);
}
.lindm-column-view row:not(:selected):hover {
    background-color: alpha(currentColor, 0.055);
}
.lindm-column-view row:selected {
    box-shadow: inset 3px 0 0 currentColor;
}
.lindm-col-cell {
    padding: 4px 8px;
    font-size: 0.92em;
}
.lindm-filename-cell {
    padding: 4px 8px 4px 10px;
}
.lindm-filename-icon {
    opacity: 0.72;
}
.lindm-filename-label {
    font-weight: 600;
    font-size: 0.95em;
}
.lindm-status-cell {
    padding: 3px 2px;
    min-width: 0;
}
.lindm-status-cell-label {
    padding: 0;
    min-width: 0;
    font-size: 0.82em;
    font-weight: 600;
}
.lindm-inline-progress {
    min-width: 0;
    min-height: 4px;
    margin: 0;
    padding: 0;
}
.lindm-inline-progress trough {
    min-width: 0;
    min-height: 4px;
    margin: 0;
    padding: 0;
    border-radius: 2px;
    background-color: alpha(currentColor, 0.16);
    border: none;
}
.lindm-inline-progress progress {
    min-width: 0;
    min-height: 4px;
    margin: 0;
    padding: 0;
    border-radius: 2px;
    background-color: #1D4ED8;
    border: none;
}
.lindm-dark .lindm-inline-progress progress {
    background-color: #6EB4FF;
}
.lindm-inline-progress.lindm-inline-paused progress {
    background-color: alpha(currentColor, 0.52);
}
.lindm-column-view row:selected .lindm-inline-progress trough {
    background-color: rgba(255, 255, 255, 0.28);
}
.lindm-column-view row:selected .lindm-inline-progress progress {
    background-color: #FFFFFF;
}
.lindm-column-view row:selected .lindm-inline-progress.lindm-inline-paused progress {
    background-color: rgba(255, 255, 255, 0.78);
}
.lindm-numeric {
    font-variant-numeric: tabular-nums;
}
.lindm-status-complete {
    color: #157347;
}
.lindm-dark .lindm-status-complete {
    color: #5AD488;
}
.lindm-status-downloading {
    color: #1D4ED8;
}
.lindm-dark .lindm-status-downloading {
    color: #6EB4FF;
}
.lindm-status-warning {
    color: #9A4D00;
}
.lindm-dark .lindm-status-warning {
    color: #F2BA54;
}
.lindm-status-error {
    color: #B91C1C;
}
.lindm-dark .lindm-status-error {
    color: #F6867E;
}
.lindm-dark button.destructive-action.flat {
    color: #F6867E;
}
.lindm-column-view row:selected .dim-label,
.lindm-column-view row:selected .lindm-filename-icon {
    opacity: 0.92;
}
.lindm-column-view row:selected .lindm-status-complete,
.lindm-column-view row:selected .lindm-status-downloading,
.lindm-column-view row:selected .lindm-status-warning,
.lindm-column-view row:selected .lindm-status-error {
    color: inherit;
}
.lindm-boxed-list {
    background-color: alpha(currentColor, 0.03);
    border: 1px solid alpha(currentColor, 0.16);
    border-radius: 6px;
}
.lindm-boxed-list > row {
    border-bottom: 1px solid alpha(currentColor, 0.10);
}
.lindm-boxed-list > row:last-child {
    border-bottom: none;
}
.lindm-settings-card {
    background-color: alpha(currentColor, 0.028);
    border: 1px solid alpha(currentColor, 0.13);
    border-radius: 8px;
    padding: 12px 14px;
}
.lindm-link {
    padding: 2px 0;
    min-height: 24px;
}
.lindm-seg-progress trough,
.lindm-seg-progress progress {
    min-height: 8px;
    margin: 0;
    border-radius: 3px;
}
.lindm-drawer {
    background-color: alpha(currentColor, 0.038);
    border-top: 1px solid alpha(currentColor, 0.16);
    padding: 10px 14px;
}
.lindm-status-bar {
    background-color: alpha(currentColor, 0.045);
    padding: 6px 12px;
    border-top: 1px solid alpha(currentColor, 0.16);
    font-size: 0.86em;
}
.lindm-speed-pill {
    background-color: rgba(29, 78, 216, 0.10);
    border-radius: 4px;
    padding: 1px 7px;
    font-weight: 600;
}
.lindm-dark .lindm-speed-pill {
    background-color: rgba(110, 180, 255, 0.16);
}
.lindm-status-dot {
    min-width: 8px;
    min-height: 8px;
    border-radius: 999px;
}
.lindm-dot-ready {
    background-color: #157347;
}
.lindm-dark .lindm-dot-ready {
    background-color: #5AD488;
}
.lindm-dot-connecting {
    background-color: #9A4D00;
}
.lindm-dark .lindm-dot-connecting {
    background-color: #F2BA54;
}
.lindm-dot-error {
    background-color: #B91C1C;
}
.lindm-dark .lindm-dot-error {
    background-color: #F6867E;
}
.lindm-empty-card {
    background-color: alpha(currentColor, 0.03);
    border: 1px solid alpha(currentColor, 0.14);
    border-radius: 10px;
    padding: 28px 36px;
}
.lindm-empty-icon-badge {
    background-color: rgba(29, 78, 216, 0.10);
    color: #1D4ED8;
    border-radius: 12px;
    min-width: 48px;
    min-height: 48px;
}
.lindm-dark .lindm-empty-icon-badge {
    background-color: rgba(110, 180, 255, 0.15);
    color: #6EB4FF;
}
.lindm-empty-icon-badge.lindm-empty-badge-error {
    background-color: rgba(185, 28, 28, 0.10);
    color: #B91C1C;
}
.lindm-dark .lindm-empty-icon-badge.lindm-empty-badge-error {
    background-color: rgba(246, 134, 126, 0.16);
    color: #F6867E;
}
.lindm-empty-title {
    font-weight: 700;
    font-size: 1.18em;
    letter-spacing: -0.01em;
}
.lindm-pair-bar {
    padding: 8px 14px;
    border-bottom: 1px solid alpha(currentColor, 0.16);
    background-color: rgba(29, 78, 216, 0.09);
    box-shadow: inset 3px 0 0 #1D4ED8;
}
.lindm-dark .lindm-pair-bar {
    background-color: rgba(110, 180, 255, 0.14);
    box-shadow: inset 3px 0 0 #6EB4FF;
}
.lindm-update-bar {
    padding: 8px 14px;
    border-bottom: 1px solid alpha(currentColor, 0.16);
    background-color: rgba(29, 78, 216, 0.06);
    box-shadow: inset 3px 0 0 #1D4ED8;
}
.lindm-dark .lindm-update-bar {
    background-color: rgba(110, 180, 255, 0.11);
    box-shadow: inset 3px 0 0 #6EB4FF;
}
.lindm-pair-code {
    font-family: monospace;
    font-weight: 700;
    font-variant-numeric: tabular-nums;
    letter-spacing: 0.10em;
    background-color: alpha(currentColor, 0.08);
    border-radius: 4px;
    padding: 2px 8px;
}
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
    font-size: 0.94em;
}
.lindm-dialog-footer {
    border-top: 1px solid alpha(currentColor, 0.14);
    padding-top: 10px;
    margin-top: 4px;
}
"#;

pub fn app_css() -> &'static str {
    COMPACT_CSS
}

fn sync_dark_class_from_widget(widget: &gtk4::Widget) {
    let fg = widget.color();
    let lum = 0.2126 * fg.red() + 0.7152 * fg.green() + 0.0722 * fg.blue();
    let is_dark = lum > 0.5;
    if is_dark != widget.has_css_class("lindm-dark") {
        if is_dark {
            widget.add_css_class("lindm-dark");
        } else {
            widget.remove_css_class("lindm-dark");
        }
    }
}

pub(crate) fn attach_dark_class_sync(widget: &impl IsA<gtk4::Widget>) {
    let w: &gtk4::Widget = widget.upcast_ref();
    sync_dark_class_from_widget(w);
    w.connect_realize(sync_dark_class_from_widget);
    if let Some(settings) = gtk4::Settings::default() {
        let schedule_sync = |weak: glib::WeakRef<gtk4::Widget>| {
            if let Some(widget) = weak.upgrade() {
                sync_dark_class_from_widget(&widget);
                let idle_w = widget.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(widget) = idle_w.upgrade() {
                        sync_dark_class_from_widget(&widget);
                    }
                });
            }
        };
        let mut handler_ids = Vec::with_capacity(3);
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
    if let Some(settings) = gtk4::Settings::default() {
        let used_color_scheme = apply_gtk_color_scheme_property(&settings, theme);
        match theme {
            UiTheme::Light => {
                if !used_color_scheme {
                    settings.set_gtk_application_prefer_dark_theme(false);
                }
                if let Some(current) = settings.gtk_theme_name() {
                    if let Some(fallback) = resolve_light_theme_fallback(current.as_str()) {
                        settings.set_gtk_theme_name(Some(&fallback));
                    }
                }
            }
            UiTheme::Dark => {
                settings.reset_property("gtk-theme-name");
                if !used_color_scheme {
                    settings.set_gtk_application_prefer_dark_theme(true);
                }
            }
            UiTheme::System => {
                settings.reset_property("gtk-theme-name");
                if !used_color_scheme {
                    settings.reset_property("gtk-application-prefer-dark-theme");
                }
            }
        }
    }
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
        controller.window.present();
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

const INLINE_PROGRESS_MIN_COL_WIDTH: i32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FooterConnection {
    Connecting,
    Ready,
    Disconnected,
}

#[derive(Clone)]
struct BoundFilenameCell {
    icon: Image,
    label: Label,
}

#[derive(Clone)]
struct BoundStatusCell {
    label: Label,
    bar: ProgressBar,
}

#[derive(Default)]
struct BoundRowLabels {
    filename: Option<BoundFilenameCell>,
    size: Option<Label>,
    status: Option<BoundStatusCell>,
    bandwidth: Option<Label>,
    remaining_time: Option<Label>,
    last_try: Option<Label>,
}

impl BoundRowLabels {
    fn label_slot_mut(&mut self, col: SortColumn) -> Option<&mut Option<Label>> {
        match col {
            SortColumn::FileName | SortColumn::Status => None,
            SortColumn::Size => Some(&mut self.size),
            SortColumn::Bandwidth => Some(&mut self.bandwidth),
            SortColumn::RemainingTime => Some(&mut self.remaining_time),
            SortColumn::LastTry => Some(&mut self.last_try),
        }
    }

    fn is_empty(&self) -> bool {
        self.filename.is_none()
            && self.size.is_none()
            && self.status.is_none()
            && self.bandwidth.is_none()
            && self.remaining_time.is_none()
            && self.last_try.is_none()
    }

    fn apply_view(&self, view: &DownloadView, show_inline_bar: bool) {
        if let Some(fname) = &self.filename {
            apply_filename_cell(fname, view);
        }
        for (col, slot) in [
            (SortColumn::Size, &self.size),
            (SortColumn::Bandwidth, &self.bandwidth),
            (SortColumn::RemainingTime, &self.remaining_time),
            (SortColumn::LastTry, &self.last_try),
        ] {
            if let Some(lbl) = slot {
                apply_column_cell(col, lbl, view);
            }
        }
        if let Some(status) = &self.status {
            apply_status_cell(status, view, show_inline_bar);
        }
    }

    fn apply_progress_view(&self, view: &DownloadView, show_inline_bar: bool) {
        // Routine 250ms progress ticks never alter filename, path tooltip, or LastTry.
        for (col, slot) in [
            (SortColumn::Size, &self.size),
            (SortColumn::Bandwidth, &self.bandwidth),
            (SortColumn::RemainingTime, &self.remaining_time),
        ] {
            if let Some(lbl) = slot {
                apply_column_cell(col, lbl, view);
            }
        }
        if let Some(status) = &self.status {
            apply_status_cell(status, view, show_inline_bar);
        }
    }
}

type ContextMenuCallback = Rc<RefCell<Option<Rc<dyn Fn(u32, i32, i32)>>>>;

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

    search_revealer: Revealer,
    search_entry: SearchEntry,
    search_count_label: Label,
    search_query: Rc<RefCell<String>>,

    list_store: gio::ListStore,
    custom_filter: CustomFilter,
    filter_model: FilterListModel,
    selection_model: MultiSelection,
    table_scroller: ScrolledWindow,
    column_view: ColumnView,
    columns: [ColumnViewColumn; TABLE_COLUMN_COUNT],
    table_stack: Stack,
    empty_badge: GtkBox,
    empty_icon: Image,
    empty_label: Label,
    empty_subtitle_label: Label,
    empty_add_btn: Button,
    empty_clear_btn: Button,
    bound_rows: Rc<RefCell<HashMap<String, BoundRowLabels>>>,
    status_bar_allowed: Rc<Cell<bool>>,
    context_menu_cb: ContextMenuCallback,
    layout_prefs: Rc<RefCell<UiLayoutPrefs>>,
    layout_save_source: Rc<RefCell<Option<glib::SourceId>>>,
    suppress_sort_save: Rc<Cell<bool>>,

    add_btn: Button,
    pause_btn: Button,
    pause_btn_label: Label,
    resume_btn: Button,
    resume_btn_label: Label,
    delete_btn: Button,
    delete_btn_label: Label,
    search_btn: ToggleButton,
    details_btn: ToggleButton,
    settings_btn: Button,

    drawer_revealer: Revealer,
    drawer_title: Label,
    drawer_subtitle: Label,
    segment_box: GtkBox,
    segment_rows: RefCell<Vec<SegmentRowWidgets>>,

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
    progress_windows: RefCell<HashMap<String, ProgressWindowState>>,
    settings_dialog: RefCell<Option<(Window, gtk4::Notebook)>>,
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
            .default_height(560)
            .width_request(780)
            .build();
        attach_dark_class_sync(&window);

        let header = HeaderBar::new();
        header.set_show_title_buttons(true);
        header.add_css_class("lindm-headerbar");

        let brand_box = GtkBox::new(Orientation::Horizontal, 6);
        brand_box.set_valign(Align::Center);
        let brand_icon = Image::from_icon_name(APP_ICON_NAME);
        brand_icon.set_pixel_size(18);
        brand_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
        let brand_label = Label::new(Some("LinDM"));
        brand_label.add_css_class("lindm-brand-title");
        brand_box.append(&brand_icon);
        brand_box.append(&brand_label);
        header.set_title_widget(Some(&brand_box));

        let (add_btn, _) = make_icon_text_button("list-add-symbolic", "Add URL");
        add_btn.add_css_class("suggested-action");
        add_btn.add_css_class("lindm-primary-btn");
        add_btn.set_tooltip_text(Some("Add download URL (Ctrl+N)"));
        add_btn.update_property(&[gtk4::accessible::Property::Label("Add URL")]);

        let (pause_btn, pause_btn_label) =
            make_icon_text_button("media-playback-pause-symbolic", "Pause");
        pause_btn.add_css_class("flat");
        pause_btn.set_tooltip_text(Some("Pause selected downloads (Space)"));
        let (resume_btn, resume_btn_label) =
            make_icon_text_button("media-playback-start-symbolic", "Resume");
        resume_btn.add_css_class("flat");
        resume_btn.set_tooltip_text(Some("Resume selected downloads (Space)"));
        let (delete_btn, delete_btn_label) = make_icon_text_button("user-trash-symbolic", "Delete");
        delete_btn.add_css_class("flat");
        delete_btn.set_tooltip_text(Some("Remove selected downloads (Delete / Shift+Delete)"));

        pause_btn.set_sensitive(false);
        resume_btn.set_sensitive(false);
        delete_btn.set_sensitive(false);

        let transfer_group = GtkBox::new(Orientation::Horizontal, 2);
        transfer_group.set_valign(Align::Center);
        transfer_group.add_css_class("lindm-tool-group");
        transfer_group.append(&pause_btn);
        transfer_group.append(&resume_btn);
        transfer_group.append(&delete_btn);

        add_btn.set_valign(Align::Center);
        let left_tools = GtkBox::new(Orientation::Horizontal, 8);
        left_tools.set_valign(Align::Center);
        left_tools.append(&add_btn);
        left_tools.append(&transfer_group);
        header.pack_start(&left_tools);

        let search_btn = ToggleButton::new();
        search_btn.set_icon_name("system-search-symbolic");
        search_btn.add_css_class("flat");
        search_btn.add_css_class("lindm-icon-btn");
        search_btn.set_tooltip_text(Some("Filter downloads (Ctrl+F)"));
        search_btn.update_property(&[gtk4::accessible::Property::Label("Search")]);

        let details_btn = ToggleButton::new();
        details_btn.set_icon_name("view-list-symbolic");
        details_btn.add_css_class("flat");
        details_btn.add_css_class("lindm-icon-btn");
        details_btn.set_tooltip_text(Some("Toggle connection segments drawer"));
        details_btn.update_property(&[gtk4::accessible::Property::Label("Segments")]);

        let settings_btn = Button::from_icon_name("emblem-system-symbolic");
        settings_btn.add_css_class("flat");
        settings_btn.add_css_class("lindm-icon-btn");
        settings_btn.set_tooltip_text(Some("Open Settings (Ctrl+,)"));
        settings_btn.update_property(&[gtk4::accessible::Property::Label("Settings")]);

        let right_group = GtkBox::new(Orientation::Horizontal, 2);
        right_group.set_valign(Align::Center);
        right_group.add_css_class("lindm-tool-group");
        right_group.append(&search_btn);
        right_group.append(&details_btn);
        right_group.append(&settings_btn);
        header.pack_end(&right_group);

        window.set_titlebar(Some(&header));

        let root = GtkBox::new(Orientation::Vertical, 0);

        let pair_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(150)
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

        pair_bar.append(&pair_label);
        pair_bar.append(&pair_code_label);
        pair_bar.append(&pair_deny_btn);
        pair_bar.append(&pair_approve_btn);
        pair_revealer.set_child(Some(&pair_bar));
        root.append(&pair_revealer);

        let update_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(150)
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
        let update_release_btn = Button::with_label("Release Notes");
        let update_dismiss_btn = Button::with_label("Dismiss");
        update_dismiss_btn.add_css_class("flat");

        update_bar.append(&update_label);
        update_bar.append(&update_copy_btn);
        update_bar.append(&update_release_btn);
        update_bar.append(&update_dismiss_btn);
        update_revealer.set_child(Some(&update_bar));
        root.append(&update_revealer);

        let search_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideDown)
            .transition_duration(120)
            .reveal_child(false)
            .build();
        let search_bar = GtkBox::new(Orientation::Horizontal, 8);
        search_bar.add_css_class("lindm-search-bar");
        let search_entry = SearchEntry::builder()
            .placeholder_text("Filter by filename or URL…")
            .hexpand(true)
            .build();
        let search_count_label = Label::new(None);
        search_count_label.add_css_class("dim-label");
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
        root.append(&search_revealer);

        let saved_layout = load_ui_layout(&endpoint.config_dir);
        let mut initial_model = DownloadTableModel::default();
        initial_model.set_sort(saved_layout.sort_column, saved_layout.sort_direction);
        let model = Rc::new(RefCell::new(initial_model));
        let search_query = Rc::new(RefCell::new(String::new()));
        let bound_rows: Rc<RefCell<HashMap<String, BoundRowLabels>>> =
            Rc::new(RefCell::new(HashMap::new()));
        let context_menu_cb: ContextMenuCallback = Rc::new(RefCell::new(None));
        let layout_prefs = Rc::new(RefCell::new(saved_layout));
        let layout_save_source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let suppress_sort_save = Rc::new(Cell::new(true));

        let list_store = gio::ListStore::new::<StringObject>();
        let custom_filter = {
            let model_f = model.clone();
            let query_f = search_query.clone();
            CustomFilter::new(move |obj| {
                let Some(so) = obj.downcast_ref::<StringObject>() else {
                    return false;
                };
                let query = query_f.borrow();
                model_f
                    .borrow()
                    .get(&so.string())
                    .is_some_and(|view| matches_search(view, &query))
            })
        };
        let filter_model =
            FilterListModel::new(Some(list_store.clone()), Some(custom_filter.clone()));

        let column_view = ColumnView::new(None::<gtk4::SelectionModel>);
        column_view.set_single_click_activate(false);
        column_view.set_show_column_separators(true);
        column_view.set_show_row_separators(true);
        column_view.set_reorderable(false);
        column_view.add_css_class("lindm-column-view");

        let col_view_sorter = column_view.sorter();
        let sort_model = SortListModel::new(Some(filter_model.clone()), col_view_sorter.clone());
        let selection_model = MultiSelection::new(Some(sort_model));
        column_view.set_model(Some(&selection_model));

        let initial_col_widths = TableColumnLayout::compute(
            MAIN_WINDOW_DEFAULT_WIDTH as f32,
            saved_layout.metric_widths,
        )
        .rounded_widths(MAIN_WINDOW_DEFAULT_WIDTH);
        let status_bar_allowed = Rc::new(Cell::new(
            initial_col_widths[SortColumn::Status.index()] >= INLINE_PROGRESS_MIN_COL_WIDTH,
        ));

        let columns: [ColumnViewColumn; TABLE_COLUMN_COUNT] = SortColumn::ALL.map(|sort_col| {
            let col_idx = sort_col.index();
            let factory = SignalListItemFactory::new();
            {
                let view_w = column_view.downgrade();
                let ctx_cb = context_menu_cb.clone();
                factory.connect_setup(move |_, obj| {
                    let Some(list_item) = obj.downcast_ref::<ListItem>() else {
                        return;
                    };
                    let click = GestureClick::new();
                    click.set_button(3);
                    let item_w = list_item.downgrade();
                    let cv_w = view_w.clone();
                    let cb_ref = ctx_cb.clone();
                    if sort_col == SortColumn::FileName {
                        let container = GtkBox::new(Orientation::Horizontal, 8);
                        container.set_valign(Align::Center);
                        container.set_hexpand(true);
                        container.add_css_class("lindm-filename-cell");

                        let icon = Image::from_icon_name("text-x-generic-symbolic");
                        icon.set_pixel_size(15);
                        icon.add_css_class("lindm-filename-icon");
                        icon.set_accessible_role(gtk4::AccessibleRole::Presentation);

                        let label = create_column_cell_label(sort_col);
                        label.remove_css_class("lindm-col-cell");
                        label.add_css_class("lindm-filename-label");
                        label.set_hexpand(true);

                        container.append(&icon);
                        container.append(&label);

                        let box_w = container.downgrade();
                        click.connect_pressed(move |_, _, x, y| {
                            let (Some(li), Some(w), Some(cv)) =
                                (item_w.upgrade(), box_w.upgrade(), cv_w.upgrade())
                            else {
                                return;
                            };
                            let pos = li.position();
                            if pos == INVALID_LIST_POSITION {
                                return;
                            }
                            let pt = w
                                .compute_point(&cv, &gtk4::graphene::Point::new(x as f32, y as f32))
                                .unwrap_or_else(|| gtk4::graphene::Point::new(x as f32, y as f32));
                            let handler = cb_ref.borrow().clone();
                            if let Some(cb) = handler {
                                cb(pos, pt.x() as i32, pt.y() as i32);
                            }
                        });
                        container.add_controller(click);
                        list_item.set_child(Some(&container));
                    } else if sort_col == SortColumn::Status {
                        let container = GtkBox::new(Orientation::Vertical, 2);
                        container.set_valign(Align::Center);
                        container.set_hexpand(true);
                        container.add_css_class("lindm-status-cell");

                        let label = create_column_cell_label(sort_col);
                        label.remove_css_class("lindm-col-cell");
                        label.add_css_class("lindm-status-cell-label");

                        let bar = ProgressBar::new();
                        bar.add_css_class("lindm-inline-progress");
                        bar.set_hexpand(true);
                        bar.set_visible(false);
                        bar.set_accessible_role(gtk4::AccessibleRole::Presentation);

                        container.append(&label);
                        container.append(&bar);

                        let box_w = container.downgrade();
                        click.connect_pressed(move |_, _, x, y| {
                            let (Some(li), Some(w), Some(cv)) =
                                (item_w.upgrade(), box_w.upgrade(), cv_w.upgrade())
                            else {
                                return;
                            };
                            let pos = li.position();
                            if pos == INVALID_LIST_POSITION {
                                return;
                            }
                            let pt = w
                                .compute_point(&cv, &gtk4::graphene::Point::new(x as f32, y as f32))
                                .unwrap_or_else(|| gtk4::graphene::Point::new(x as f32, y as f32));
                            let handler = cb_ref.borrow().clone();
                            if let Some(cb) = handler {
                                cb(pos, pt.x() as i32, pt.y() as i32);
                            }
                        });
                        container.add_controller(click);
                        list_item.set_child(Some(&container));
                    } else {
                        let label = create_column_cell_label(sort_col);
                        let lbl_w = label.downgrade();
                        click.connect_pressed(move |_, _, x, y| {
                            let (Some(li), Some(lbl), Some(cv)) =
                                (item_w.upgrade(), lbl_w.upgrade(), cv_w.upgrade())
                            else {
                                return;
                            };
                            let pos = li.position();
                            if pos == INVALID_LIST_POSITION {
                                return;
                            }
                            let pt = lbl
                                .compute_point(&cv, &gtk4::graphene::Point::new(x as f32, y as f32))
                                .unwrap_or_else(|| gtk4::graphene::Point::new(x as f32, y as f32));
                            let handler = cb_ref.borrow().clone();
                            if let Some(cb) = handler {
                                cb(pos, pt.x() as i32, pt.y() as i32);
                            }
                        });
                        label.add_controller(click);
                        list_item.set_child(Some(&label));
                    }
                });
            }
            {
                let model_b = model.clone();
                let bound_b = bound_rows.clone();
                let bar_allowed_b = status_bar_allowed.clone();
                factory.connect_bind(move |_, obj| {
                    let Some(list_item) = obj.downcast_ref::<ListItem>() else {
                        return;
                    };
                    let Some(so) = list_item.item().and_downcast::<StringObject>() else {
                        return;
                    };
                    let id = so.string().to_string();
                    if sort_col == SortColumn::FileName {
                        let Some(container) = list_item.child().and_downcast::<GtkBox>() else {
                            return;
                        };
                        let Some(icon) = container.first_child().and_downcast::<Image>() else {
                            return;
                        };
                        let Some(label) = icon.next_sibling().and_downcast::<Label>() else {
                            return;
                        };
                        let cell = BoundFilenameCell { icon, label };
                        if let Some(view) = model_b.borrow().get(&id) {
                            apply_filename_cell(&cell, view);
                        }
                        bound_b.borrow_mut().entry(id).or_default().filename = Some(cell);
                    } else if sort_col == SortColumn::Status {
                        let Some(container) = list_item.child().and_downcast::<GtkBox>() else {
                            return;
                        };
                        let Some(label) = container.first_child().and_downcast::<Label>() else {
                            return;
                        };
                        let Some(bar) = label.next_sibling().and_downcast::<ProgressBar>() else {
                            return;
                        };
                        let cell = BoundStatusCell { label, bar };
                        if let Some(view) = model_b.borrow().get(&id) {
                            apply_status_cell(&cell, view, bar_allowed_b.get());
                        } else {
                            reset_status_bar_widget(&cell.bar);
                        }
                        bound_b.borrow_mut().entry(id).or_default().status = Some(cell);
                    } else {
                        let Some(label) = list_item.child().and_downcast::<Label>() else {
                            return;
                        };
                        if let Some(view) = model_b.borrow().get(&id) {
                            apply_column_cell(sort_col, &label, view);
                        }
                        if let Some(slot) = bound_b
                            .borrow_mut()
                            .entry(id)
                            .or_default()
                            .label_slot_mut(sort_col)
                        {
                            *slot = Some(label);
                        }
                    }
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
                    let mut map = bound_u.borrow_mut();
                    let should_remove = if sort_col == SortColumn::FileName {
                        let unbound_label = list_item
                            .child()
                            .and_downcast::<GtkBox>()
                            .and_then(|c| c.first_child())
                            .and_then(|ic| ic.next_sibling())
                            .and_downcast::<Label>();
                        if let Some(entry) = map.get_mut(id.as_str()) {
                            if unbound_label.as_ref().is_none_or(|l| {
                                entry.filename.as_ref().is_some_and(|f| &f.label == l)
                            }) {
                                entry.filename = None;
                            }
                            entry.is_empty()
                        } else {
                            false
                        }
                    } else if sort_col == SortColumn::Status {
                        let unbound_label = list_item
                            .child()
                            .and_downcast::<GtkBox>()
                            .and_then(|c| c.first_child().and_downcast::<Label>());
                        if let Some(bar) = unbound_label
                            .as_ref()
                            .and_then(|l| l.next_sibling().and_downcast::<ProgressBar>())
                        {
                            reset_status_bar_widget(&bar);
                        }
                        if let Some(entry) = map.get_mut(id.as_str()) {
                            if unbound_label.as_ref().is_none_or(|l| {
                                entry.status.as_ref().is_some_and(|s| &s.label == l)
                            }) {
                                entry.status = None;
                            }
                            entry.is_empty()
                        } else {
                            false
                        }
                    } else {
                        let label = list_item.child().and_downcast::<Label>();
                        if let Some(entry) = map.get_mut(id.as_str()) {
                            if let Some(slot) = entry.label_slot_mut(sort_col) {
                                if label.as_ref().is_none_or(|l| slot.as_ref() == Some(l)) {
                                    *slot = None;
                                }
                            }
                            entry.is_empty()
                        } else {
                            false
                        }
                    };
                    if should_remove {
                        map.remove(id.as_str());
                    }
                });
            }

            let sorter = {
                let model_s = model.clone();
                let cv_sorter_w = col_view_sorter
                    .as_ref()
                    .and_then(|s| s.downcast_ref::<ColumnViewSorter>())
                    .map(glib::object::ObjectExt::downgrade);
                CustomSorter::new(move |a, b| {
                    let (Some(sa), Some(sb)) = (
                        a.downcast_ref::<StringObject>(),
                        b.downcast_ref::<StringObject>(),
                    ) else {
                        return gtk4::Ordering::Equal;
                    };
                    let id_a = sa.string();
                    let id_b = sb.string();
                    let descending = cv_sorter_w
                        .as_ref()
                        .and_then(glib::WeakRef::upgrade)
                        .is_some_and(|s| s.primary_sort_order() == SortType::Descending);
                    let m = model_s.borrow();
                    match (m.get(id_a.as_str()), m.get(id_b.as_str())) {
                        (Some(va), Some(vb)) => {
                            compare_views_for_column(va, vb, sort_col, descending)
                        }
                        (Some(_), None) => gtk4::Ordering::Smaller,
                        (None, Some(_)) => gtk4::Ordering::Larger,
                        (None, None) => id_a.as_str().cmp(id_b.as_str()).into(),
                    }
                })
            };

            let col = ColumnViewColumn::new(Some(sort_col.label()), Some(factory));
            col.set_sorter(Some(&sorter));
            col.set_expand(false);
            col.set_resizable(false);
            col.set_fixed_width(initial_col_widths[col_idx]);
            column_view.append_column(&col);
            col
        });

        let initial_sort_type = match saved_layout.sort_direction {
            SortDirection::Asc => SortType::Ascending,
            SortDirection::Desc => SortType::Descending,
        };
        column_view.sort_by_column(
            Some(&columns[saved_layout.sort_column.index()]),
            initial_sort_type,
        );
        suppress_sort_save.set(false);

        // PolicyType::External hides the horizontal scrollbar without locking GtkWindow's
        // minimum width to sum(col.fixed_width), so shrinking and unmaximizing work freely.
        let table_scroller = ScrolledWindow::builder()
            .vexpand(true)
            .hexpand(true)
            .hscrollbar_policy(PolicyType::External)
            .child(&column_view)
            .build();

        let empty_box = GtkBox::new(Orientation::Vertical, 10);
        empty_box.set_valign(Align::Center);
        empty_box.set_halign(Align::Center);
        empty_box.add_css_class("lindm-empty-card");

        let empty_badge = GtkBox::new(Orientation::Horizontal, 0);
        empty_badge.set_halign(Align::Center);
        empty_badge.set_valign(Align::Center);
        empty_badge.add_css_class("lindm-empty-icon-badge");
        empty_badge.set_accessible_role(gtk4::AccessibleRole::Presentation);

        let empty_icon = Image::from_icon_name("folder-download-symbolic");
        empty_icon.set_pixel_size(24);
        empty_icon.set_hexpand(true);
        empty_icon.set_halign(Align::Center);
        empty_icon.set_valign(Align::Center);
        empty_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
        empty_badge.append(&empty_icon);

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
        let empty_add_btn = Button::with_label("Add Download URL");
        empty_add_btn.set_halign(Align::Center);
        empty_add_btn.set_margin_top(6);
        empty_add_btn.set_visible(false);
        let empty_clear_btn = Button::with_label("Clear Search");
        empty_clear_btn.set_halign(Align::Center);
        empty_clear_btn.set_margin_top(6);
        empty_clear_btn.set_visible(false);
        empty_box.append(&empty_badge);
        empty_box.append(&empty_label);
        empty_box.append(&empty_subtitle_label);
        empty_box.append(&empty_add_btn);
        empty_box.append(&empty_clear_btn);

        let table_stack = Stack::new();
        table_stack.set_vexpand(true);
        table_stack.set_hexpand(true);
        table_stack.add_named(&table_scroller, Some("table"));
        table_stack.add_named(&empty_box, Some("empty"));
        table_stack.set_visible_child_name("empty");
        root.append(&table_stack);

        let drawer_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::SlideUp)
            .transition_duration(150)
            .reveal_child(false)
            .build();

        let drawer_box = GtkBox::new(Orientation::Vertical, 6);
        drawer_box.add_css_class("lindm-drawer");

        let drawer_head = GtkBox::new(Orientation::Horizontal, 8);
        let drawer_title = Label::new(Some("Connection Segments"));
        drawer_title.set_halign(Align::Start);
        drawer_title.set_hexpand(true);
        drawer_title.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);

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
            .min_content_height(130)
            .max_content_height(210)
            .hscrollbar_policy(PolicyType::Never)
            .child(&segment_box)
            .build();
        drawer_box.append(&seg_scroller);

        drawer_revealer.set_child(Some(&drawer_box));
        root.append(&drawer_revealer);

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
        selection_count_label.add_css_class("lindm-mono");
        selection_count_label.set_visible(false);
        let selection_sep = Separator::new(Orientation::Vertical);
        selection_sep.set_visible(false);

        let speed_label = Label::new(None);
        speed_label.add_css_class("lindm-mono");
        speed_label.add_css_class("lindm-status-downloading");
        speed_label.add_css_class("lindm-speed-pill");
        speed_label.set_visible(false);
        let speed_sep = Separator::new(Orientation::Vertical);
        speed_sep.set_visible(false);

        let summary_count_label = Label::new(Some("0 active / 0 total"));
        summary_count_label.add_css_class("dim-label");
        summary_count_label.add_css_class("lindm-mono");

        status_bar.append(&status_dot);
        status_bar.append(&status_label);
        status_bar.append(&selection_count_label);
        status_bar.append(&selection_sep);
        status_bar.append(&speed_label);
        status_bar.append(&speed_sep);
        status_bar.append(&summary_count_label);
        root.append(&status_bar);

        window.set_child(Some(&root));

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
            search_revealer,
            search_entry,
            search_count_label,
            search_query,
            list_store,
            custom_filter,
            filter_model,
            selection_model,
            table_scroller,
            column_view,
            columns,
            table_stack,
            empty_badge,
            empty_icon,
            empty_label,
            empty_subtitle_label,
            empty_add_btn,
            empty_clear_btn,
            bound_rows,
            status_bar_allowed,
            context_menu_cb,
            layout_prefs,
            layout_save_source,
            suppress_sort_save,
            add_btn,
            pause_btn,
            pause_btn_label,
            resume_btn,
            resume_btn_label,
            delete_btn,
            delete_btn_label,
            search_btn,
            details_btn: details_btn.clone(),
            settings_btn,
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
            settings_dialog: RefCell::new(None),
            add_url_dialog: RefCell::new(None),
            delete_dialog: RefCell::new(None),
            properties_dialog: RefCell::new(None),
        });

        controller.wire_signals(&drawer_close, &search_close_btn);
        controller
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
            self.column_view.connect_activate(move |_, pos| {
                if let Some(so) = ctrl
                    .selection_model
                    .item(pos)
                    .and_downcast::<StringObject>()
                {
                    ctrl.open_properties_dialog(&so.string());
                }
            });
        }

        self.wire_column_resizing();

        if let Some(cv_sorter) = self.column_view.sorter().and_downcast::<ColumnViewSorter>() {
            let ctrl = self.clone();
            cv_sorter.connect_changed(move |sorter, change| {
                if ctrl.suppress_sort_save.get() {
                    return;
                }
                let Some(primary_col) = sorter.primary_sort_column() else {
                    return;
                };
                let Some(sort_col) = ctrl
                    .columns
                    .iter()
                    .position(|c| c == &primary_col)
                    .and_then(|idx| SortColumn::ALL.get(idx).copied())
                else {
                    return;
                };
                let sort_dir = match sorter.primary_sort_order() {
                    SortType::Ascending => SortDirection::Asc,
                    SortType::Descending => SortDirection::Desc,
                    _ => SortDirection::Desc,
                };
                // GtkSortListModel reverses in-place on Inverted without calling CustomSorter;
                // force a full re-compare on RemainingTime so None ETAs stay at the bottom.
                if change == SorterChange::Inverted && sort_col == SortColumn::RemainingTime {
                    if let Some(col_sorter) = primary_col.sorter() {
                        ctrl.suppress_sort_save.set(true);
                        col_sorter.changed(SorterChange::Different);
                        ctrl.suppress_sort_save.set(false);
                    }
                }
                let changed = {
                    let mut prefs = ctrl.layout_prefs.borrow_mut();
                    if prefs.sort_column != sort_col || prefs.sort_direction != sort_dir {
                        prefs.sort_column = sort_col;
                        prefs.sort_direction = sort_dir;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    ctrl.model.borrow_mut().set_sort(sort_col, sort_dir);
                    schedule_layout_save(
                        ctrl.endpoint.config_dir.clone(),
                        ctrl.layout_prefs.clone(),
                        ctrl.layout_save_source.clone(),
                    );
                }
            });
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
                ctrl.column_view.grab_focus();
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
                    ctrl.column_view.grab_focus();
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
            self.settings_btn
                .connect_clicked(move |_| ctrl.open_settings_on_tab(SettingsTab::General));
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

    fn table_available_width(&self) -> i32 {
        let page = self.table_scroller.hadjustment().page_size().round() as i32;
        if page > 0 {
            return page;
        }
        let cv_w = self.column_view.width();
        if cv_w > 0 {
            return cv_w;
        }
        let win_w = self.window.width();
        if win_w > 0 {
            return win_w;
        }
        self.window.default_width().max(MAIN_WINDOW_DEFAULT_WIDTH)
    }

    fn apply_column_widths(&self, avail_w: i32) {
        if avail_w <= 0 {
            return;
        }
        let metric_widths = self.layout_prefs.borrow().metric_widths;
        let widths =
            TableColumnLayout::compute(avail_w as f32, metric_widths).rounded_widths(avail_w);
        for (col, &target_w) in self.columns.iter().zip(widths.iter()) {
            if col.fixed_width() != target_w {
                col.set_fixed_width(target_w);
            }
        }
        let allow_bar = widths[SortColumn::Status.index()] >= INLINE_PROGRESS_MIN_COL_WIDTH;
        if self.status_bar_allowed.replace(allow_bar) != allow_bar {
            let model = self.model.borrow();
            let bound = self.bound_rows.borrow();
            for (id, row) in bound.iter() {
                if let (Some(status), Some(view)) = (&row.status, model.get(id)) {
                    apply_status_cell(status, view, allow_bar);
                }
            }
        }
    }

    fn header_height(&self) -> f64 {
        self.column_view
            .first_child()
            .map(|h| h.height())
            .filter(|&h| h > 0)
            .unwrap_or(32) as f64
    }

    fn divider_hit_at(&self, x: f64, y: f64) -> Option<usize> {
        if y < 0.0 || y > self.header_height() {
            return None;
        }
        let avail_w = self.table_available_width();
        if !TableColumnLayout::dividers_resizable(avail_w as f32) {
            return None;
        }
        let mut acc = 0.0_f64;
        let mut best: Option<(usize, f64)> = None;
        for (idx, col) in self.columns[..METRIC_COLUMN_COUNT].iter().enumerate() {
            acc += f64::from(col.fixed_width().max(0));
            let dist = (x - acc).abs();
            if dist <= 6.0 && best.is_none_or(|(_, best_dist)| dist < best_dist) {
                best = Some((idx, dist));
            }
        }
        best.map(|(idx, _)| idx)
    }

    fn apply_anchored_divider_drag(
        &self,
        anchor_metrics: [f32; METRIC_COLUMN_COUNT],
        divider_idx: usize,
        total_delta_x: f32,
    ) -> bool {
        let avail_w = self.table_available_width();
        let Some(next) =
            drag_divider_from_anchor(anchor_metrics, divider_idx, total_delta_x, avail_w as f32)
        else {
            return false;
        };
        let current = self.layout_prefs.borrow().metric_widths;
        let changed = metric_widths_changed(current, next);
        if changed {
            self.layout_prefs.borrow_mut().metric_widths = next;
        }
        self.apply_column_widths(avail_w);
        changed
    }

    fn reset_column_divider(&self, divider_idx: usize) {
        let changed = {
            let mut prefs = self.layout_prefs.borrow_mut();
            let before = prefs.metric_widths;
            reset_divider_metrics(&mut prefs.metric_widths, divider_idx);
            metric_widths_changed(before, prefs.metric_widths)
        };
        if changed {
            self.apply_column_widths(self.table_available_width());
            schedule_layout_save(
                self.endpoint.config_dir.clone(),
                self.layout_prefs.clone(),
                self.layout_save_source.clone(),
            );
        }
    }

    fn reset_all_column_widths(&self) {
        let changed = {
            let mut prefs = self.layout_prefs.borrow_mut();
            let before = prefs.metric_widths;
            prefs.metric_widths = DEFAULT_METRIC_COLUMN_WIDTHS;
            metric_widths_changed(before, prefs.metric_widths)
        };
        if changed {
            self.apply_column_widths(self.table_available_width());
            schedule_layout_save(
                self.endpoint.config_dir.clone(),
                self.layout_prefs.clone(),
                self.layout_save_source.clone(),
            );
        }
    }

    fn auto_fit_all_columns(&self) {
        let mut next = self.layout_prefs.borrow().metric_widths;
        let before = next;
        let visible_count = self.selection_model.n_items().min(64);
        let model = self.model.borrow();
        let pango_layout = self.column_view.create_pango_layout(None);
        for (metric_idx, width_slot) in next.iter_mut().enumerate() {
            let col = SortColumn::ALL[metric_idx + 1];
            pango_layout.set_text(col.label());
            let mut max_w = (pango_layout.pixel_size().0 as f32).max(0.0) + 14.0;
            for row_idx in 0..visible_count {
                let Some(so) = self
                    .selection_model
                    .item(row_idx)
                    .and_downcast::<StringObject>()
                else {
                    continue;
                };
                let Some(view) = model.get(so.string().as_str()) else {
                    continue;
                };
                let text = match col {
                    SortColumn::FileName => view.item.filename.clone(),
                    SortColumn::Size => format_table_size(view),
                    SortColumn::Status => format_table_status(view),
                    SortColumn::Bandwidth => format_bandwidth(view),
                    SortColumn::RemainingTime => format_remaining_time(view),
                    SortColumn::LastTry => format_last_try(last_try_timestamp(&view.item)),
                };
                if text.is_empty() {
                    continue;
                }
                pango_layout.set_text(&text);
                max_w = max_w.max((pango_layout.pixel_size().0 as f32).max(0.0));
            }
            *width_slot = clamp_metric_column_width(metric_idx, max_w + 24.0);
        }
        drop(model);
        if metric_widths_changed(before, next) {
            self.layout_prefs.borrow_mut().metric_widths = next;
            self.apply_column_widths(self.table_available_width());
            schedule_layout_save(
                self.endpoint.config_dir.clone(),
                self.layout_prefs.clone(),
                self.layout_save_source.clone(),
            );
        }
    }

    fn wire_column_resizing(self: &Rc<Self>) {
        // Keep column widths locked to the live table viewport on resize and scrollbar changes.
        let schedule_sync = |ctrl_weak: std::rc::Weak<Self>, pending: Rc<Cell<bool>>| {
            if pending.replace(true) {
                return;
            }
            glib::idle_add_local_once(move || {
                pending.set(false);
                if let Some(ctrl) = ctrl_weak.upgrade() {
                    ctrl.apply_column_widths(ctrl.table_available_width());
                }
            });
        };
        let sync_pending = Rc::new(Cell::new(false));
        {
            let ctrl_w = Rc::downgrade(self);
            let pending = sync_pending.clone();
            self.table_scroller
                .hadjustment()
                .connect_page_size_notify(move |adj| {
                    let page = adj.page_size().round() as i32;
                    if page > 0 {
                        schedule_sync(ctrl_w.clone(), pending.clone());
                    }
                });
        }
        {
            let ctrl_w = Rc::downgrade(self);
            let pending = sync_pending.clone();
            self.table_scroller
                .vscrollbar()
                .connect_visible_notify(move |_| {
                    schedule_sync(ctrl_w.clone(), pending.clone());
                });
        }
        {
            let ctrl_w = Rc::downgrade(self);
            let pending = sync_pending.clone();
            self.window.connect_maximized_notify(move |_| {
                schedule_sync(ctrl_w.clone(), pending.clone());
            });
        }
        {
            let ctrl_w = Rc::downgrade(self);
            let pending = sync_pending.clone();
            self.window.connect_realize(move |win| {
                if let Some(surface) = win.surface() {
                    let cw = ctrl_w.clone();
                    let p = pending.clone();
                    surface.connect_width_notify(move |_| {
                        schedule_sync(cw.clone(), p.clone());
                    });
                }
            });
        }

        // Header right-click menu ("Auto-Fit All Columns" / "Reset Column Widths").
        let header_group = gio::SimpleActionGroup::new();
        {
            let ctrl_w = Rc::downgrade(self);
            let act_fit = gio::SimpleAction::new("autofit", None);
            act_fit.connect_activate(move |_, _| {
                if let Some(ctrl) = ctrl_w.upgrade() {
                    ctrl.auto_fit_all_columns();
                }
            });
            header_group.add_action(&act_fit);

            let ctrl_w = Rc::downgrade(self);
            let act_reset = gio::SimpleAction::new("reset", None);
            act_reset.connect_activate(move |_, _| {
                if let Some(ctrl) = ctrl_w.upgrade() {
                    ctrl.reset_all_column_widths();
                }
            });
            header_group.add_action(&act_reset);
        }
        self.column_view
            .insert_action_group("col", Some(&header_group));
        let header_menu = gio::Menu::new();
        header_menu.append(Some("Auto-Fit All Columns"), Some("col.autofit"));
        header_menu.append(Some("Reset Column Widths"), Some("col.reset"));
        let header_popover = PopoverMenu::from_model(Some(&header_menu));
        header_popover.set_parent(&self.column_view);
        header_popover.set_has_arrow(false);
        header_popover.set_halign(Align::Start);
        let hp_destroy = header_popover.clone();
        self.column_view
            .connect_destroy(move |_| hp_destroy.unparent());

        // Stationary Capture-phase controllers on column_view so moving dividers never shift the drag origin.
        type HeaderDragAnchor = Option<(usize, [f32; METRIC_COLUMN_COUNT])>;
        let drag_anchor: Rc<RefCell<HeaderDragAnchor>> = Rc::new(RefCell::new(None));
        let cursor_is_resize = Rc::new(Cell::new(false));

        let motion = EventControllerMotion::new();
        motion.set_propagation_phase(PropagationPhase::Capture);
        {
            let ctrl_w = Rc::downgrade(self);
            let anchor = drag_anchor.clone();
            let cursor_flag = cursor_is_resize.clone();
            motion.connect_motion(move |_, x, y| {
                let Some(ctrl) = ctrl_w.upgrade() else {
                    return;
                };
                let want_resize = anchor.borrow().is_some() || ctrl.divider_hit_at(x, y).is_some();
                if want_resize != cursor_flag.get() {
                    cursor_flag.set(want_resize);
                    ctrl.column_view
                        .set_cursor_from_name(want_resize.then_some("col-resize"));
                }
            });
        }
        {
            let ctrl_w = Rc::downgrade(self);
            let anchor = drag_anchor.clone();
            let cursor_flag = cursor_is_resize.clone();
            motion.connect_leave(move |_| {
                if anchor.borrow().is_none() && cursor_flag.replace(false) {
                    if let Some(ctrl) = ctrl_w.upgrade() {
                        ctrl.column_view.set_cursor_from_name(None);
                    }
                }
            });
        }
        self.column_view.add_controller(motion);

        let drag = GestureDrag::new();
        drag.set_button(1);
        drag.set_propagation_phase(PropagationPhase::Capture);
        {
            let ctrl_w = Rc::downgrade(self);
            let anchor = drag_anchor.clone();
            let cursor_flag = cursor_is_resize.clone();
            drag.connect_drag_begin(move |gesture, start_x, start_y| {
                let Some(ctrl) = ctrl_w.upgrade() else {
                    return;
                };
                if let Some(div_idx) = ctrl.divider_hit_at(start_x, start_y) {
                    let snapshot = ctrl.layout_prefs.borrow().metric_widths;
                    *anchor.borrow_mut() = Some((div_idx, snapshot));
                    if !cursor_flag.replace(true) {
                        ctrl.column_view.set_cursor_from_name(Some("col-resize"));
                    }
                    gesture.set_state(EventSequenceState::Claimed);
                } else {
                    *anchor.borrow_mut() = None;
                    gesture.set_state(EventSequenceState::Denied);
                }
            });
        }
        {
            let ctrl_w = Rc::downgrade(self);
            let anchor = drag_anchor.clone();
            drag.connect_drag_update(move |_, offset_x, _| {
                let Some((div_idx, anchor_metrics)) = *anchor.borrow() else {
                    return;
                };
                if let Some(ctrl) = ctrl_w.upgrade() {
                    ctrl.apply_anchored_divider_drag(anchor_metrics, div_idx, offset_x as f32);
                }
            });
        }
        {
            let ctrl_w = Rc::downgrade(self);
            let anchor = drag_anchor.clone();
            let cursor_flag = cursor_is_resize.clone();
            drag.connect_drag_end(move |_, _, _| {
                let Some((_, anchor_metrics)) = anchor.borrow_mut().take() else {
                    return;
                };
                if let Some(ctrl) = ctrl_w.upgrade() {
                    if cursor_flag.replace(false) {
                        ctrl.column_view.set_cursor_from_name(None);
                    }
                    let current = ctrl.layout_prefs.borrow().metric_widths;
                    if metric_widths_changed(anchor_metrics, current) {
                        schedule_layout_save(
                            ctrl.endpoint.config_dir.clone(),
                            ctrl.layout_prefs.clone(),
                            ctrl.layout_save_source.clone(),
                        );
                    }
                }
            });
        }
        {
            let ctrl_w = Rc::downgrade(self);
            let anchor = drag_anchor.clone();
            let cursor_flag = cursor_is_resize.clone();
            drag.connect_cancel(move |_, _| {
                *anchor.borrow_mut() = None;
                if cursor_flag.replace(false) {
                    if let Some(ctrl) = ctrl_w.upgrade() {
                        ctrl.column_view.set_cursor_from_name(None);
                    }
                }
            });
        }

        let dbl_click = GestureClick::new();
        dbl_click.set_button(1);
        dbl_click.set_propagation_phase(PropagationPhase::Capture);
        dbl_click.group_with(&drag);
        {
            let ctrl_w = Rc::downgrade(self);
            let anchor = drag_anchor.clone();
            dbl_click.connect_pressed(move |gesture, n_press, x, y| {
                if n_press != 2 {
                    return;
                }
                let Some(ctrl) = ctrl_w.upgrade() else {
                    return;
                };
                if let Some(div_idx) = ctrl.divider_hit_at(x, y) {
                    *anchor.borrow_mut() = None;
                    gesture.set_state(EventSequenceState::Claimed);
                    ctrl.reset_column_divider(div_idx);
                }
            });
        }

        let right_click = GestureClick::new();
        right_click.set_button(3);
        right_click.set_propagation_phase(PropagationPhase::Capture);
        {
            let ctrl_w = Rc::downgrade(self);
            let popover = header_popover.clone();
            right_click.connect_pressed(move |gesture, _, x, y| {
                let Some(ctrl) = ctrl_w.upgrade() else {
                    return;
                };
                if y >= 0.0 && y <= ctrl.header_height() {
                    gesture.set_state(EventSequenceState::Claimed);
                    popover.set_pointing_to(Some(&gdk::Rectangle::new(
                        x.round() as i32,
                        y.round() as i32,
                        1,
                        1,
                    )));
                    popover.popup();
                } else {
                    gesture.set_state(EventSequenceState::Denied);
                }
            });
        }

        self.column_view.add_controller(drag);
        self.column_view.add_controller(dbl_click);
        self.column_view.add_controller(right_click);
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
        self.column_view.insert_action_group("row", Some(&group));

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
        popover.set_parent(&self.column_view);
        popover.set_has_arrow(false);
        popover.set_halign(Align::Start);
        let pop_destroy = popover.clone();
        self.column_view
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
            .filter(|w| is_focus_inside_table_row(w, &self.column_view))
            .and_then(|w| {
                w.compute_point(
                    &self.column_view,
                    &gtk4::graphene::Point::new(24.0, (w.height() as f32) * 0.5),
                )
            })
            .map(|pt| (pt.x().max(0.0) as i32, pt.y().max(0.0) as i32))
            .unwrap_or((24, (self.column_view.height() / 2).max(32)));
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
        add("<Control>v", true, |c| c.paste_url_from_clipboard());
        add("<Control>f", false, |c| {
            c.search_btn.set_active(true);
            c.search_revealer.set_reveal_child(true);
            c.focus_search_entry();
        });
        add("<Control>a", true, |c| c.select_all_visible());
        add("<Control><Shift>a", true, |c| {
            c.selection_model.unselect_all();
        });
        add("<Control>o", true, |c| {
            if c.selected_ids.borrow().len() == 1 {
                c.open_selected_path(true);
            }
        });
        add("Delete", true, |c| {
            if !c.selected_ids.borrow().is_empty() {
                c.open_delete_confirm_dialog(RemoveMode::RemoveFromList);
            }
        });
        add("<Shift>Delete", true, |c| {
            if !c.selected_ids.borrow().is_empty() {
                c.open_delete_confirm_dialog(RemoveMode::RemoveAndDeleteFile);
            }
        });
        add("<Control>comma", false, |c| {
            c.open_settings_on_tab(SettingsTab::General)
        });
        add("<Control>q", false, |c| c.quit_ui());

        let c = self.clone();
        sc.add_shortcut(Shortcut::new(
            ShortcutTrigger::parse_string("Escape"),
            Some(CallbackAction::new(move |_, _| {
                if c.search_revealer.reveals_child() {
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
                    .is_some_and(|w| is_focus_inside_table_row(&w, &c.column_view));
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
                    && is_focus_inside_table_row(&w, &c.column_view)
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
        self.column_view.add_controller(key_ctrl);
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
            .set_text(&format!("{active} active / {total} total"));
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
        self.column_view.grab_focus();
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
        if let Some(cv_sorter) = self.column_view.sorter().and_downcast::<ColumnViewSorter>() {
            if let Some(primary_col) = cv_sorter.primary_sort_column() {
                if let Some(col_sorter) = primary_col.sorter() {
                    self.suppress_sort_save.set(true);
                    col_sorter.changed(SorterChange::Different);
                    self.suppress_sort_save.set(false);
                }
            }
        }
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
                self.empty_badge.add_css_class("lindm-empty-badge-error");
                self.empty_label.set_text("Cannot reach LinDM service");
                self.empty_subtitle_label.set_text(reason);
                self.empty_subtitle_label.set_visible(!reason.is_empty());
                self.empty_add_btn.set_visible(false);
                self.empty_clear_btn.set_visible(false);
            } else if !self.model.borrow().is_initialized() {
                self.empty_icon
                    .set_icon_name(Some("folder-download-symbolic"));
                self.empty_badge.remove_css_class("lindm-empty-badge-error");
                self.empty_label.set_text("Connecting to LinDM...");
                self.empty_subtitle_label
                    .set_text("Loading your download list from the background service.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_add_btn.set_visible(false);
                self.empty_clear_btn.set_visible(false);
            } else if has_query {
                self.empty_icon.set_icon_name(Some("edit-find-symbolic"));
                self.empty_badge.remove_css_class("lindm-empty-badge-error");
                self.empty_label.set_text("No matching downloads");
                self.empty_subtitle_label
                    .set_text("No downloads match your search query.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_add_btn.set_visible(false);
                self.empty_clear_btn.set_visible(true);
            } else {
                self.empty_icon
                    .set_icon_name(Some("folder-download-symbolic"));
                self.empty_badge.remove_css_class("lindm-empty-badge-error");
                self.empty_label.set_text("No downloads yet");
                self.empty_subtitle_label
                    .set_text("Add a link to start downloading, or press Ctrl+N.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_add_btn.set_visible(true);
                self.empty_clear_btn.set_visible(false);
            }
            self.table_stack.set_visible_child_name("empty");
        } else if visible == 0 {
            self.empty_icon.set_icon_name(Some("edit-find-symbolic"));
            self.empty_badge.remove_css_class("lindm-empty-badge-error");
            self.empty_label.set_text("No matching downloads");
            self.empty_subtitle_label
                .set_text("No downloads match your search query.");
            self.empty_subtitle_label.set_visible(true);
            self.empty_add_btn.set_visible(false);
            self.empty_clear_btn.set_visible(true);
            self.table_stack.set_visible_child_name("empty");
        } else {
            let switching_to_table =
                self.table_stack.visible_child_name().as_deref() != Some("table");
            self.table_stack.set_visible_child_name("table");
            if switching_to_table {
                self.apply_column_widths(self.table_available_width());
            }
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
            .or_else(|| {
                self.settings_dialog
                    .borrow()
                    .as_ref()
                    .map(|(win, _)| win.clone())
            })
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
                    if let Some(modal) = self.active_modal_window() {
                        bring_window_to_front(&modal);
                    }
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
        // Batch removals via splice to avoid firing items-changed once per deleted row.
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
            let show_inline_bar = self.status_bar_allowed.get();
            let model = self.model.borrow();
            let bound = self.bound_rows.borrow();
            for (id, labels) in bound.iter() {
                if let Some(view) = model.get(id) {
                    labels.apply_view(view, show_inline_bar);
                }
            }
        }

        if structure_changed || !self.search_query.borrow().is_empty() {
            self.custom_filter.changed(FilterChange::Different);
        }
        self.re_sort_table();
        self.update_search_and_empty_state();
        self.sync_selected_ids_from_selection();
        self.sync_tray_badge();
    }

    fn update_single_row(&self, id: &str, status_changed: bool) {
        let show_inline_bar = self.status_bar_allowed.get();
        {
            let model = self.model.borrow();
            let Some(view) = model.get(id) else {
                return;
            };
            if let Some(labels) = self.bound_rows.borrow().get(id) {
                if status_changed {
                    labels.apply_view(view, show_inline_bar);
                } else {
                    labels.apply_progress_view(view, show_inline_bar);
                }
            }
        }

        // Only re-sort on status change so rows never jump during 250ms progress ticks.
        if status_changed {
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
        self.resume_btn.set_sensitive(s.resumable > 0);
        self.delete_btn.set_sensitive(s.total > 0);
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
            _ => format!("{}  →  {}", view.item.url, view.item.dest_path.display()),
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
        set_margins(&root, 16);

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
            err_w.set_text("Starting download…");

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
        set_margins(&root, 16);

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
                .label(parts.join(" • "))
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
        if let Some((existing, notebook)) = self.settings_dialog.borrow().as_ref() {
            notebook.set_current_page(Some(tab.page_index()));
            existing.present();
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            self.set_error_status("Wait until LinDM is connected before opening Settings.");
            return;
        };
        let current = self.settings.borrow().clone();
        let ctrl = self.clone();
        let ctrl_update = self.clone();
        let (dialog, notebook) = open_settings_dialog(
            self.window.upcast_ref::<Window>(),
            client,
            self.rt.clone(),
            current,
            tab,
            move |saved| {
                *ctrl.settings.borrow_mut() = saved;
                ctrl.set_transient_status("Settings saved");
            },
            move |latest, release_url| {
                ctrl_update.show_update_banner(latest, release_url);
            },
        );
        let ctrl_close = self.clone();
        dialog.connect_close_request(move |_| {
            *ctrl_close.settings_dialog.borrow_mut() = None;
            glib::Propagation::Proceed
        });
        *self.settings_dialog.borrow_mut() = Some((dialog, notebook));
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
                        cr.set_source_rgba(0.353, 0.831, 0.533, 0.92);
                    } else {
                        cr.set_source_rgba(0.082, 0.451, 0.278, 0.92);
                    }
                } else if is_dark {
                    cr.set_source_rgba(0.431, 0.706, 1.0, 0.92);
                } else {
                    cr.set_source_rgba(0.102, 0.337, 0.859, 0.92);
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

            cr.set_source_rgba(fg_r, fg_g, fg_b, 0.50);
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
        set_margins(&root, 16);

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
    let content = GtkBox::new(Orientation::Horizontal, 5);
    content.set_valign(Align::Center);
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

fn apply_filename_cell(cell: &BoundFilenameCell, view: &DownloadView) {
    let icon_name = icon_name_for_filename(&view.item.filename);
    if cell.icon.icon_name().as_deref() != Some(icon_name) {
        cell.icon.set_icon_name(Some(icon_name));
    }
    apply_column_cell(SortColumn::FileName, &cell.label, view);
}

fn create_column_cell_label(col: SortColumn) -> Label {
    let label = Label::new(None);
    label.set_single_line_mode(true);
    label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    label.set_width_chars(-1);
    label.set_width_request(-1);
    label.add_css_class("lindm-col-cell");
    match col {
        SortColumn::FileName => {
            label.set_xalign(0.0);
        }
        SortColumn::Size
        | SortColumn::Status
        | SortColumn::Bandwidth
        | SortColumn::RemainingTime => {
            label.set_xalign(0.5);
            label.add_css_class("lindm-numeric");
        }
        SortColumn::LastTry => {
            label.set_xalign(0.5);
            label.add_css_class("lindm-numeric");
            label.add_css_class("dim-label");
        }
    }
    label
}

fn reset_status_bar_widget(bar: &ProgressBar) {
    bar.set_visible(false);
    bar.set_fraction(0.0);
    bar.remove_css_class("lindm-inline-paused");
}

fn apply_status_cell(cell: &BoundStatusCell, view: &DownloadView, show_inline_bar: bool) {
    apply_column_cell(SortColumn::Status, &cell.label, view);
    if !show_inline_bar {
        reset_status_bar_widget(&cell.bar);
        return;
    }
    if let Some(frac) = view.inline_progress_fraction() {
        let is_paused = view.item.status == PersistedStatus::Paused;
        if is_paused {
            if !cell.bar.has_css_class("lindm-inline-paused") {
                cell.bar.add_css_class("lindm-inline-paused");
            }
        } else if cell.bar.has_css_class("lindm-inline-paused") {
            cell.bar.remove_css_class("lindm-inline-paused");
        }
        cell.bar.set_fraction(frac);
        cell.bar.set_visible(true);
    } else {
        reset_status_bar_widget(&cell.bar);
    }
}

fn apply_column_cell(col: SortColumn, label: &Label, view: &DownloadView) {
    match col {
        SortColumn::FileName => {
            if label.text().as_str() != view.item.filename {
                label.set_text(&view.item.filename);
            }
            let dest = view.item.dest_path.to_string_lossy();
            if label.tooltip_text().as_deref() != Some(dest.as_ref()) {
                label.set_tooltip_text(Some(dest.as_ref()));
            }
        }
        SortColumn::Size => {
            let text = format_table_size(view);
            if label.text().as_str() != text {
                label.set_text(&text);
            }
        }
        SortColumn::Status => {
            let text = format_table_status(view);
            if label.text().as_str() != text {
                label.set_text(&text);
            }
            let target_cls = match view.item.status {
                PersistedStatus::Completed if view.item.file_missing => "lindm-status-warning",
                PersistedStatus::Completed => "lindm-status-complete",
                PersistedStatus::Failed => "lindm-status-error",
                PersistedStatus::Downloading => "lindm-status-downloading",
                PersistedStatus::Queued | PersistedStatus::Paused => "dim-label",
            };
            for cls in [
                "lindm-status-complete",
                "lindm-status-downloading",
                "lindm-status-warning",
                "lindm-status-error",
                "dim-label",
            ] {
                if cls == target_cls {
                    if !label.has_css_class(cls) {
                        label.add_css_class(cls);
                    }
                } else if label.has_css_class(cls) {
                    label.remove_css_class(cls);
                }
            }
            let error_tip = (view.item.status == PersistedStatus::Failed)
                .then_some(view.item.last_error.as_deref())
                .flatten();
            if label.tooltip_text().as_deref() != error_tip {
                label.set_tooltip_text(error_tip);
            }
        }
        SortColumn::Bandwidth => {
            let text = format_bandwidth(view);
            if label.text().as_str() != text {
                label.set_text(&text);
            }
        }
        SortColumn::RemainingTime => {
            let text = format_remaining_time(view);
            if label.text().as_str() != text {
                label.set_text(&text);
            }
        }
        SortColumn::LastTry => {
            let text = format_last_try(last_try_timestamp(&view.item));
            if label.text().as_str() != text {
                label.set_text(&text);
            }
        }
    }
}

fn compare_views_for_column(
    va: &DownloadView,
    vb: &DownloadView,
    col: SortColumn,
    descending: bool,
) -> gtk4::Ordering {
    let ord = if descending {
        compare_download_views(va, vb, col, SortDirection::Desc).reverse()
    } else {
        compare_download_views(va, vb, col, SortDirection::Asc)
    }
    .then_with(|| va.item.id.cmp(&vb.item.id));
    ord.into()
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
            "{} – {}",
            format_bytes(seg.start_byte),
            format_bytes(seg.end_byte)
        )
    } else {
        format!("{} – stream", format_bytes(seg.start_byte))
    };
    w.range_label.set_text(&range_text);

    let frac = segment_fraction(seg);
    w.progress_bar.set_fraction(frac);

    let done = seg.written_byte.saturating_sub(seg.start_byte);
    let detail = if seg.completed {
        format!("{} • Done", format_bytes(done))
    } else if seg.end_byte > seg.start_byte {
        format!("{:.0}% ({})", frac * 100.0, format_bytes(done))
    } else {
        format!("{} • Active", format_bytes(done))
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
    set_margins(&root, 14);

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
    Ok(())
}

#[doc(hidden)]
pub fn exercise_column_view_and_progress_lifecycle(endpoint: DaemonEndpoint) -> anyhow::Result<()> {
    let app = Application::builder()
        .flags(ApplicationFlags::NON_UNIQUE)
        .build();
    let rt = Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
    );
    let ctrl = UiController::new(&app, endpoint.clone(), rt);

    // 1) Verify ColumnView has 6 non-reorderable, fixed-width columns with no horizontal scrollbar.
    assert!(!ctrl.column_view.is_reorderable());
    assert!(ctrl.column_view.shows_column_separators());
    assert_eq!(
        ctrl.table_scroller.hscrollbar_policy(),
        PolicyType::External
    );
    assert_eq!(ctrl.columns.len(), TABLE_COLUMN_COUNT);
    for col in &ctrl.columns {
        assert!(
            !col.is_resizable(),
            "native GTK ColumnViewColumn resizing must be disabled in favor of stationary Capture-phase dragging"
        );
        assert!(
            !col.expands(),
            "all 6 columns must use explicit fixed widths without native GTK expand"
        );
        assert!(
            col.fixed_width() > 0,
            "expected explicit positive fixed_width on all 6 columns"
        );
    }
    let initial_sum: i32 = ctrl.columns.iter().map(ColumnViewColumn::fixed_width).sum();
    assert_eq!(initial_sum, MAIN_WINDOW_DEFAULT_WIDTH);

    // Verify NDM-style cell alignment: File Name left-aligned, all 5 metric columns centered.
    assert!((create_column_cell_label(SortColumn::FileName).xalign() - 0.0).abs() < f32::EPSILON);
    for col in &SortColumn::ALL[1..] {
        assert!(
            (create_column_cell_label(*col).xalign() - 0.5).abs() < f32::EPSILON,
            "expected {col:?} cell label to be center-aligned (xalign 0.5)"
        );
    }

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
                1024
            } else {
                0
            },
            active_workers: usize::from(status == PersistedStatus::Downloading),
            segments: Vec::new(),
            last_error: None,
            file_missing: false,
        };

    // 2) Populate items, realize ColumnView, verify sorting and status counts.
    ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(vec![
        make_item("a", "zebra.iso", 1000, PersistedStatus::Completed, 100),
        make_item("b", "alpha.tar.gz", 5000, PersistedStatus::Downloading, 200),
    ]));
    ctrl.window.present();
    let ctx = glib::MainContext::default();
    while ctx.pending() {
        ctx.iteration(false);
    }

    assert_eq!(
        ctrl.table_stack.visible_child_name().as_deref(),
        Some("table")
    );
    assert_eq!(ctrl.selection_model.n_items(), 2);
    assert_eq!(
        ctrl.summary_count_label.text().as_str(),
        "1 active / 2 total"
    );

    // Default sort is LastTry Desc -> "b" (200) before "a" (100).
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
    assert_eq!(visible_ids(&ctrl), vec!["b", "a"]);

    // 3) Sort by File Name Ascending -> "alpha" ("b") before "zebra" ("a"), then Descending -> "a" before "b".
    ctrl.column_view.sort_by_column(
        Some(&ctrl.columns[SortColumn::FileName.index()]),
        SortType::Ascending,
    );
    assert_eq!(visible_ids(&ctrl), vec!["b", "a"]);
    ctrl.column_view.sort_by_column(
        Some(&ctrl.columns[SortColumn::FileName.index()]),
        SortType::Descending,
    );
    assert_eq!(visible_ids(&ctrl), vec!["a", "b"]);

    // 4) Sort by Bandwidth Desc, then deliver a 250ms progress tick (status unchanged):
    //    bound labels update in-place WITHOUT re-sorting rows under the cursor.
    ctrl.column_view.sort_by_column(
        Some(&ctrl.columns[SortColumn::Bandwidth.index()]),
        SortType::Descending,
    );
    ctrl.model.borrow_mut().upsert_item(make_item(
        "c",
        "middle.bin",
        2000,
        PersistedStatus::Downloading,
        150,
    ));
    ctrl.rebuild_or_update_table();
    let order_before_tick = visible_ids(&ctrl);
    // Boost "c"'s speed above "b"'s speed without changing status: order must NOT jump!
    ctrl.handle_daemon_event(DaemonEvent::Progress(lindm_client::ProgressFrame {
        download_id: "c".to_string(),
        status: "downloading".to_string(),
        downloaded_bytes: 1500,
        total_bytes: Some(2000),
        total_speed_bps: 999_999,
        eta_seconds: Some(1),
        segments: Vec::new(),
        last_error: None,
        file_missing: false,
    }));
    assert_eq!(
        visible_ids(&ctrl),
        order_before_tick,
        "250ms progress tick without status change must not re-sort rows"
    );

    // 4b) RemainingTime Asc <-> Desc toggle keeps items without an ETA at the bottom.
    ctrl.handle_daemon_event(DaemonEvent::Progress(lindm_client::ProgressFrame {
        download_id: "b".to_string(),
        status: "downloading".to_string(),
        downloaded_bytes: 2500,
        total_bytes: Some(5000),
        total_speed_bps: 1024,
        eta_seconds: Some(10),
        segments: Vec::new(),
        last_error: None,
        file_missing: false,
    }));
    ctrl.column_view.sort_by_column(
        Some(&ctrl.columns[SortColumn::RemainingTime.index()]),
        SortType::Ascending,
    );
    assert_eq!(visible_ids(&ctrl), vec!["c", "b", "a"]);
    ctrl.column_view.sort_by_column(
        Some(&ctrl.columns[SortColumn::RemainingTime.index()]),
        SortType::Descending,
    );
    assert_eq!(visible_ids(&ctrl), vec!["b", "c", "a"]);
    ctrl.column_view.sort_by_column(
        Some(&ctrl.columns[SortColumn::Bandwidth.index()]),
        SortType::Descending,
    );

    // 5) Search filtering, match count, empty state, and hidden-row non-selection.
    ctrl.search_entry.set_text("zebra");
    assert_eq!(ctrl.selection_model.n_items(), 1);
    assert_eq!(ctrl.search_count_label.text().as_str(), "1 of 3");
    assert!(!ctrl.empty_clear_btn.is_visible());

    ctrl.selection_model.select_item(0, true);
    assert_eq!(ctrl.selected_ids.borrow().as_slice(), &["a"]);
    assert_eq!(ctrl.selection_count_label.text().as_str(), "1 selected");

    // Newly added row hidden by active search filter must NOT steal selection.
    ctrl.model.borrow_mut().upsert_item(make_item(
        "d",
        "hidden.zip",
        4000,
        PersistedStatus::Paused,
        300,
    ));
    ctrl.rebuild_or_update_table();
    ctrl.select_id_if_visible("d");
    assert_eq!(ctrl.selected_ids.borrow().as_slice(), &["a"]);

    // No-match search shows empty state with Clear Search button.
    ctrl.search_entry.set_text("nonexistent-query-xyz");
    assert_eq!(ctrl.selection_model.n_items(), 0);
    assert_eq!(
        ctrl.table_stack.visible_child_name().as_deref(),
        Some("empty")
    );
    assert!(ctrl.empty_clear_btn.is_visible());
    ctrl.empty_clear_btn.emit_clicked();
    assert_eq!(ctrl.search_entry.text().as_str(), "");
    assert_eq!(ctrl.selection_model.n_items(), 4);
    assert_eq!(
        ctrl.table_stack.visible_child_name().as_deref(),
        Some("table")
    );

    // 6) Verify anchored divider drag clamping, resize width lock, and v2 persistence.
    let anchor = ctrl.layout_prefs.borrow().metric_widths;
    assert!(ctrl.apply_anchored_divider_drag(anchor, 0, -54.0));
    let expected_size = (DEFAULT_METRIC_COLUMN_WIDTHS[0] + 54.0).round() as i32;
    assert_eq!(
        ctrl.columns[SortColumn::Size.index()].fixed_width(),
        expected_size
    );
    ctrl.apply_column_widths(1440);
    let resized_sum: i32 = ctrl.columns.iter().map(ColumnViewColumn::fixed_width).sum();
    assert_eq!(
        resized_sum, 1440,
        "viewport resize must redistribute exact width into File Name"
    );
    schedule_layout_save(
        endpoint.config_dir.clone(),
        ctrl.layout_prefs.clone(),
        ctrl.layout_save_source.clone(),
    );
    if let Some(src) = ctrl.layout_save_source.borrow_mut().take() {
        src.remove();
        let snapshot = *ctrl.layout_prefs.borrow();
        save_ui_layout(&endpoint.config_dir, &snapshot)?;
    }
    let reloaded = load_ui_layout(&endpoint.config_dir);
    assert_eq!(reloaded.version, UI_LAYOUT_VERSION);
    assert!((reloaded.metric_widths[0] - 150.0).abs() < 1.0);
    assert_eq!(reloaded.sort_column, SortColumn::Bandwidth);
    assert_eq!(reloaded.sort_direction, SortDirection::Desc);
    let raw_json =
        std::fs::read_to_string(endpoint.config_dir.join(lindm_client::UI_LAYOUT_FILENAME))?;
    assert!(!raw_json.contains("column_widths"));

    // 7) Progress window realized & unrealized close lifecycle.
    ctrl.open_or_focus_progress_window("b");
    let prog_win = ctrl
        .progress_windows
        .borrow()
        .get("b")
        .map(|s| s.window.clone())
        .ok_or_else(|| anyhow::anyhow!("expected progress window for b"))?;
    assert!(prog_win.is_resizable(), "progress window must be resizable");
    gtk4::prelude::WidgetExt::realize(&prog_win);
    ctrl.close_progress_window("b");
    assert!(!ctrl.progress_windows.borrow().contains_key("b"));

    ctrl.open_or_focus_progress_window("a");
    let unrealized_win = ctrl
        .progress_windows
        .borrow()
        .get("a")
        .map(|s| s.window.clone())
        .ok_or_else(|| anyhow::anyhow!("expected progress window for a"))?;
    gtk4::prelude::WidgetExt::unrealize(&unrealized_win);
    ctrl.close_progress_window("a");
    let ctx = glib::MainContext::default();
    while ctx.pending() {
        ctx.iteration(false);
    }
    assert!(!unrealized_win.is_visible());
    ctrl.window.destroy();
    Ok(())
}

#[doc(hidden)]
pub fn exercise_column_view_live_neighbor_drag_geometry(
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
    let ctrl = UiController::new(&app, endpoint, rt);

    let make_item = |id: &str, name: &str| DownloadItem {
        id: id.to_string(),
        url: format!("https://example.com/{name}"),
        referer: None,
        filename: name.to_string(),
        dest_path: PathBuf::from(format!("/tmp/{name}")),
        temp_path: None,
        category: None,
        resumable: true,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_100,
        status: PersistedStatus::Downloading,
        downloaded_bytes: 512 * 1024,
        total_bytes: Some(1024 * 1024),
        speed_bps: 65_536,
        active_workers: 2,
        segments: Vec::new(),
        last_error: None,
        file_missing: false,
    };

    ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(vec![
        make_item("a", "ubuntu-24.04-desktop-amd64.iso"),
        make_item("b", "rust-1.85.0-x86_64-unknown-linux-gnu.tar.xz"),
    ]));
    ctrl.window.present();

    let pump_until = |timeout_ms: u64, pred: &dyn Fn() -> bool| {
        let ctx = glib::MainContext::default();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(timeout_ms) {
            while ctx.pending() {
                ctx.iteration(false);
            }
            if pred() {
                break;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        while ctx.pending() {
            ctx.iteration(false);
        }
    };

    let read_header_bounds = |c: &UiController| -> anyhow::Result<(f32, Vec<(f32, f32)>)> {
        let header = c
            .column_view
            .first_child()
            .ok_or_else(|| anyhow::anyhow!("ColumnView missing header child"))?;
        let header_w = header.width() as f32;
        let mut bounds = Vec::with_capacity(TABLE_COLUMN_COUNT);
        let mut child = header.first_child();
        while let Some(w) = child {
            if let Some(rect) = w.compute_bounds(&header) {
                bounds.push((rect.x(), rect.width()));
            }
            child = w.next_sibling();
        }
        Ok((header_w, bounds))
    };

    pump_until(500, &|| {
        let sw = ctrl.table_scroller.width();
        sw > 0
            && ctrl
                .column_view
                .first_child()
                .is_some_and(|h| h.width() == sw)
            && ctrl
                .columns
                .iter()
                .map(ColumnViewColumn::fixed_width)
                .sum::<i32>()
                == sw
    });
    // One extra frame-clock settle pass for ColumnView header children.
    std::thread::sleep(Duration::from_millis(40));
    pump_until(120, &|| {
        read_header_bounds(&ctrl)
            .is_ok_and(|(hw, bs)| hw > 0.0 && bs.len() == TABLE_COLUMN_COUNT && bs[5].1 > 0.0)
    });

    let assert_header_invariants =
        |c: &UiController, label: &str| -> anyhow::Result<(f32, Vec<(f32, f32)>)> {
            let (hw, bs) = read_header_bounds(c)?;
            let scroller_w = c.table_scroller.width() as f32;
            anyhow::ensure!(
                (hw - scroller_w).abs() <= 1.0,
                "{label}: header.width()={hw} != table_scroller.width()={scroller_w}"
            );
            anyhow::ensure!(
                bs.len() == TABLE_COLUMN_COUNT,
                "{label}: expected {TABLE_COLUMN_COUNT} header cells, got {}",
                bs.len()
            );
            let sum: f32 = bs.iter().map(|(_, w)| *w).sum();
            anyhow::ensure!(
                (sum - hw).abs() <= 1.0,
                "{label}: sum(header widths)={sum} != header.width()={hw} ({bs:?})"
            );
            let last_right = bs[5].0 + bs[5].1;
            anyhow::ensure!(
                (last_right - hw).abs() <= 1.0,
                "{label}: Last Try right edge {last_right} != header.width() {hw}"
            );
            let hadj_upper = c.table_scroller.hadjustment().upper();
            anyhow::ensure!(
                hadj_upper <= f64::from(hw) + 1.0,
                "{label}: horizontal overflow hadj.upper={hadj_upper} > header.width()={hw}"
            );
            Ok((hw, bs))
        };

    let (hw0, initial_bounds) = assert_header_invariants(&ctrl, "initial 980px")?;
    let chrome_dx = MAIN_WINDOW_DEFAULT_WIDTH - hw0.round() as i32;
    assert!(
        (0..=32).contains(&chrome_dx),
        "unexpected window chrome width inset {chrome_dx}px for 980px default width"
    );

    // Hit test verifies all 5 divider boundaries and rejects clicks in column centers (native sorting).
    let header_mid_y = ctrl.header_height() * 0.5;
    for (div_idx, &(col_x, col_w)) in initial_bounds.iter().enumerate().take(METRIC_COLUMN_COUNT) {
        let div_x = f64::from(col_x + col_w);
        assert_eq!(
            ctrl.divider_hit_at(div_x, header_mid_y),
            Some(div_idx),
            "expected divider {div_idx} hit at x={div_x}"
        );
    }
    assert_eq!(
        ctrl.divider_hit_at(f64::from(initial_bounds[0].1 * 0.5), header_mid_y),
        None,
        "click in middle of File Name header must pass through to native sort"
    );
    assert_eq!(
        ctrl.divider_hit_at(f64::from(initial_bounds[0].1), ctrl.header_height() + 12.0),
        None,
        "pointer below header must not trigger divider hit"
    );

    let settle = |c: &UiController| {
        let expected: [i32; TABLE_COLUMN_COUNT] =
            std::array::from_fn(|i| c.columns[i].fixed_width());
        pump_until(250, &|| {
            read_header_bounds(c).is_ok_and(|(_, bs)| {
                bs.len() == TABLE_COLUMN_COUNT
                    && bs
                        .iter()
                        .zip(expected.iter())
                        .all(|((_, w), &exp)| (w.round() as i32 - exp).abs() <= 1)
            })
        });
    };

    // 1) Divider 0 (File Name | Size): drag LEFT -40px -> File Name shrinks -40, Size grows +40.
    let anchor0 = ctrl.layout_prefs.borrow().metric_widths;
    assert!(ctrl.apply_anchored_divider_drag(anchor0, 0, -40.0));
    settle(&ctrl);
    let (_, b_left) = assert_header_invariants(&ctrl, "divider 0 left -40px")?;
    assert!(((b_left[0].1 - initial_bounds[0].1) + 40.0).abs() <= 1.0);
    assert!(((b_left[1].1 - initial_bounds[1].1) - 40.0).abs() <= 1.0);
    for col in 2..TABLE_COLUMN_COUNT {
        assert!((b_left[col].1 - initial_bounds[col].1).abs() <= 1.0);
    }

    // 2) Divider 0 (File Name | Size): drag RIGHT +20px from anchor0 -> File Name grows +20, Size shrinks -20.
    assert!(ctrl.apply_anchored_divider_drag(anchor0, 0, 20.0));
    settle(&ctrl);
    let (_, b_right) = assert_header_invariants(&ctrl, "divider 0 right +20px")?;
    assert!(((b_right[0].1 - initial_bounds[0].1) - 20.0).abs() <= 1.0);
    assert!(((b_right[1].1 - initial_bounds[1].1) + 20.0).abs() <= 1.0);

    // Reset back to defaults before testing metric dividers 1..=4.
    ctrl.reset_all_column_widths();
    settle(&ctrl);
    let (_, b_reset) = assert_header_invariants(&ctrl, "after reset")?;

    // 3) Divider 1 (Size | Status): drag RIGHT +20px leaves File Name unchanged.
    let anchor1 = ctrl.layout_prefs.borrow().metric_widths;
    assert!(ctrl.apply_anchored_divider_drag(anchor1, 1, 20.0));
    settle(&ctrl);
    let (_, b_div1) = assert_header_invariants(&ctrl, "divider 1 right +20px")?;
    assert!(
        (b_div1[0].1 - b_reset[0].1).abs() <= 1.0,
        "Size | Status drag must leave File Name unchanged"
    );
    assert!(((b_div1[1].1 - b_reset[1].1) - 20.0).abs() <= 1.0);
    assert!(((b_div1[2].1 - b_reset[2].1) + 20.0).abs() <= 1.0);

    // 4) Divider 2 (Status | Bandwidth): drag RIGHT +15px leaves File Name unchanged.
    let anchor2 = ctrl.layout_prefs.borrow().metric_widths;
    assert!(ctrl.apply_anchored_divider_drag(anchor2, 2, 15.0));
    settle(&ctrl);
    let (_, b_div2) = assert_header_invariants(&ctrl, "divider 2 right +15px")?;
    assert!((b_div2[0].1 - b_div1[0].1).abs() <= 1.0);
    assert!(((b_div2[2].1 - b_div1[2].1) - 15.0).abs() <= 1.0);
    assert!(((b_div2[3].1 - b_div1[3].1) + 15.0).abs() <= 1.0);

    // 5) Divider 3 (Bandwidth | Remaining Time): drag RIGHT +15px leaves File Name unchanged.
    let anchor3 = ctrl.layout_prefs.borrow().metric_widths;
    assert!(ctrl.apply_anchored_divider_drag(anchor3, 3, 15.0));
    settle(&ctrl);
    let (_, b_div3) = assert_header_invariants(&ctrl, "divider 3 right +15px")?;
    assert!((b_div3[0].1 - b_div2[0].1).abs() <= 1.0);
    assert!(((b_div3[3].1 - b_div2[3].1) - 15.0).abs() <= 1.0);
    assert!(((b_div3[4].1 - b_div2[4].1) + 15.0).abs() <= 1.0);

    // 6) Divider 4 (Remaining Time | Last Try): drag LEFT -15px grows Last Try and shrinks Remaining Time.
    ctrl.reset_all_column_widths();
    settle(&ctrl);
    let (_, b_before4) = assert_header_invariants(&ctrl, "before divider 4")?;
    let anchor4 = ctrl.layout_prefs.borrow().metric_widths;
    assert!(ctrl.apply_anchored_divider_drag(anchor4, 4, -15.0));
    settle(&ctrl);
    let (_, b_div4) = assert_header_invariants(&ctrl, "divider 4 left -15px")?;
    assert!((b_div4[0].1 - b_before4[0].1).abs() <= 1.0);
    assert!(((b_div4[4].1 - b_before4[4].1) + 15.0).abs() <= 1.0);
    assert!(((b_div4[5].1 - b_before4[5].1) - 15.0).abs() <= 1.0);

    // 6b) Cascading drag in live GTK4 ColumnView: drag Size | Status right +200px shrinks down to 48px cleanly.
    ctrl.reset_all_column_widths();
    settle(&ctrl);
    let anchor_cascade = ctrl.layout_prefs.borrow().metric_widths;
    assert!(ctrl.apply_anchored_divider_drag(anchor_cascade, 1, 200.0));
    settle(&ctrl);
    let (_, b_cascade) = assert_header_invariants(&ctrl, "divider 1 cascade right +200px")?;
    assert!(
        b_cascade[1].1 >= 290.0,
        "Size should widen past old 160px cap via cascade, got {}",
        b_cascade[1].1
    );
    assert!(
        (b_cascade[3].1 - 48.0).abs() <= 1.0,
        "Bandwidth should shrink smoothly to 48px in GTK4 ColumnView, got {}",
        b_cascade[3].1
    );
    ctrl.reset_all_column_widths();
    settle(&ctrl);

    // 7) Resize parity: 980 -> 780 -> 1920 -> 980 with zero overflow and exact width sum.
    let (win_min_req, _) = ctrl.window.preferred_size();
    let monitor_max_w = gdk::Display::default()
        .and_then(|d| d.monitors().item(0))
        .and_then(|m| m.downcast::<gdk::Monitor>().ok())
        .map_or(1920, |m| m.geometry().width());
    let mut observed_widths = Vec::new();
    for target_w in [980, 780, 1920, 980] {
        let clamped_win_w = target_w.clamp(win_min_req.width(), monitor_max_w);
        let expected_inner = (clamped_win_w - chrome_dx).max(1);
        ctrl.window.set_default_size(target_w, 560);
        ctrl.window.queue_resize();
        pump_until(500, &|| {
            let sw = ctrl.table_scroller.width();
            (sw - expected_inner).abs() <= 2
                && ctrl
                    .column_view
                    .first_child()
                    .is_some_and(|h| h.width() == sw)
                && ctrl
                    .columns
                    .iter()
                    .map(ColumnViewColumn::fixed_width)
                    .sum::<i32>()
                    == sw
        });
        std::thread::sleep(Duration::from_millis(30));
        pump_until(100, &|| true);
        let (hw, _) = assert_header_invariants(&ctrl, &format!("resize {target_w}px"))?;
        assert!(
            (hw.round() as i32 - expected_inner).abs() <= 2,
            "window resize to {target_w}px did not allocate expected inner width {expected_inner}px (got {hw}, win_min={}, monitor_max={monitor_max_w})",
            win_min_req.width()
        );
        observed_widths.push(hw.round() as i32);
    }
    assert!(
        observed_widths[1] < observed_widths[0],
        "780px resize must shrink below 980px: {observed_widths:?}"
    );
    assert!(
        observed_widths[2] > observed_widths[0],
        "1920px resize must expand above 980px: {observed_widths:?}"
    );
    assert_eq!(
        observed_widths[3], observed_widths[0],
        "resizing back 1920 -> 980 must restore exact 980px inner width: {observed_widths:?}"
    );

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
            assert_eq!(ctrl.window.width_request(), 780);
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
    fn column_view_space_ignores_header_and_keyboard_opens_context_menu() -> anyhow::Result<()> {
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
                ctrl.column_view.upcast_ref::<gtk4::Widget>(),
                &mut descendants,
            );
            let header_title = descendants
                .iter()
                .find(|w| {
                    w.css_name() == "button" && w.parent().is_some_and(|p| p.css_name() == "header")
                })
                .ok_or_else(|| anyhow::anyhow!("expected column header title widget"))?;
            assert!(
                !is_focus_inside_table_row(header_title, &ctrl.column_view),
                "column header button must not be treated as a table row"
            );
            if let Some(row_widget) = descendants.iter().find(|w| w.css_name() == "row") {
                assert!(
                    is_focus_inside_table_row(row_widget, &ctrl.column_view),
                    "table row widget must be recognized as inside a table row"
                );
            }

            // Verify keyboard context menu opens for selected row.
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

            // Editable (Paused): footer has Cancel + Save (not OK), and Enter on url_entry activates save.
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
            // Without a connected daemon client, activate runs save handler and shows inline error.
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

            // Read-only (Completed): footer has Close (no OK, no Save).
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
    fn batch3_linux_dialogs_and_disconnected_states() -> anyhow::Result<()> {
        crate::run_on_gtk_thread(|| {
            let app = Application::builder()
                .flags(ApplicationFlags::NON_UNIQUE)
                .build();
            let endpoint = DaemonEndpoint {
                port: 1,
                config_dir: PathBuf::from("/tmp/lindm-test-batch3"),
                daemon_bin: None,
            };
            let rt = Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?,
            );
            let ctrl = UiController::new(&app, endpoint, rt);

            // P1-15: Connecting -> Disconnected empty state & error styling.
            assert_eq!(ctrl.empty_label.text().as_str(), "Connecting to LinDM...");
            ctrl.set_connection_disconnected("connection refused");
            assert!(ctrl.empty_label.text().contains("Cannot reach LinDM"));
            assert!(ctrl.status_label.has_css_class("lindm-status-error"));

            // P0-7 & P1-11: Progress window has Cancel Download + Close, inline confirm, ScrolledWindow.
            let active = sample_download_item("dl-prog-b3");
            ctrl.model.borrow_mut().upsert_item(active);
            ctrl.open_or_focus_progress_window("dl-prog-b3");
            let prog_win = ctrl
                .progress_windows
                .borrow()
                .get("dl-prog-b3")
                .map(|s| s.window.clone())
                .ok_or_else(|| anyhow::anyhow!("expected progress window"))?;
            let mut prog_widgets = Vec::new();
            collect_descendants(prog_win.upcast_ref::<gtk4::Widget>(), &mut prog_widgets);
            let prog_labels: Vec<String> = prog_widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Button>())
                .filter_map(|b| b.label().map(|s| s.to_string()))
                .collect();
            assert!(prog_labels.iter().any(|l| l == "Cancel Download"));
            assert!(prog_labels.iter().any(|l| l == "Close"));
            assert!(prog_labels.iter().any(|l| l == "Confirm Cancel"));
            assert!(prog_widgets.iter().any(|w| w.is::<ScrolledWindow>()));
            ctrl.close_progress_window("dl-prog-b3");

            // P1-9: Properties keeps Copy button even on editable (Paused) downloads.
            let mut paused = sample_download_item("dl-prop-b3");
            paused.status = PersistedStatus::Paused;
            ctrl.model.borrow_mut().upsert_item(paused);
            ctrl.open_properties_dialog("dl-prop-b3");
            let prop_dlg = ctrl
                .properties_dialog
                .borrow()
                .clone()
                .ok_or_else(|| anyhow::anyhow!("expected properties dialog"))?;
            let mut prop_widgets = Vec::new();
            collect_descendants(prop_dlg.upcast_ref::<gtk4::Widget>(), &mut prop_widgets);
            assert!(prop_widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Button>())
                .any(|b| b.label().as_deref() == Some("Copy")));

            // P0-10: Tray ShowAddUrl does not stack a second modal when Properties is already open.
            ctrl.handle_tray_command(TrayCommand::ShowAddUrl);
            assert!(
                ctrl.add_url_dialog.borrow().is_none(),
                "Tray ShowAddUrl must not stack a second modal while another modal is open"
            );
            prop_dlg.destroy();
            *ctrl.properties_dialog.borrow_mut() = None;

            // P1-10: Delete dialog wraps warn_lbl to 46 chars WordChar, warns for active/paused,
            // and uses suggested-action for RemoveFromList.
            ctrl.rebuild_or_update_table();
            ctrl.selection_model.select_item(0, true);
            ctrl.open_delete_confirm_dialog(RemoveMode::RemoveFromList);
            let del_dlg = ctrl
                .delete_dialog
                .borrow()
                .clone()
                .ok_or_else(|| anyhow::anyhow!("expected delete dialog"))?;
            let mut del_widgets = Vec::new();
            collect_descendants(del_dlg.upcast_ref::<gtk4::Widget>(), &mut del_widgets);
            let warn_lbl = del_widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Label>())
                .find(|l| l.has_css_class("lindm-status-error"))
                .ok_or_else(|| anyhow::anyhow!("expected delete warn label"))?;
            assert_eq!(warn_lbl.max_width_chars(), 46);
            assert_eq!(warn_lbl.wrap_mode(), gtk4::pango::WrapMode::WordChar);
            assert!(warn_lbl.is_visible());
            let confirm_btn = del_widgets
                .iter()
                .filter_map(|w| w.downcast_ref::<Button>())
                .find(|b| b.label().as_deref() == Some(RemoveMode::RemoveFromList.confirm_label()))
                .ok_or_else(|| anyhow::anyhow!("expected delete confirm button"))?;
            assert!(confirm_btn.has_css_class("suggested-action"));
            assert!(!confirm_btn.has_css_class("destructive-action"));

            del_dlg.destroy();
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

            // Simulate client becoming available before the initial WebSocket DownloadsLoaded snapshot arrives.
            let fake_client = DaemonClient::with_token(endpoint, "a".repeat(64))?;
            *ctrl.client.borrow_mut() = Some(fake_client);
            ctrl.update_search_and_empty_state();
            assert_eq!(
                ctrl.empty_label.text().as_str(),
                "Connecting to LinDM...",
                "must not flash 'No downloads yet' before initial DownloadsLoaded arrives"
            );

            // Once DownloadsLoaded arrives with an empty list, empty state transitions cleanly.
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

            // 1) Connecting state: dot is connecting, empty CTA hidden, speed hidden.
            assert!(ctrl.status_dot.has_css_class("lindm-dot-connecting"));
            assert!(!ctrl.empty_add_btn.is_visible());
            assert!(!ctrl.speed_label.is_visible());

            // 2) Disconnected state: dot is error, error style preserved, empty CTA hidden.
            ctrl.set_connection_disconnected("connection refused");
            assert!(ctrl.status_dot.has_css_class("lindm-dot-error"));
            assert!(ctrl.status_label.has_css_class("lindm-status-error"));
            assert!(ctrl.status_label.text().contains("Disconnected"));
            assert!(!ctrl.empty_add_btn.is_visible());

            // 3) Connected + initialized + zero downloads + empty search -> empty CTA visible.
            ctrl.set_connection_connected();
            assert!(ctrl.status_dot.has_css_class("lindm-dot-ready"));
            assert_eq!(ctrl.status_label.text().as_str(), "Ready");
            assert!(!ctrl.empty_add_btn.is_visible(), "still uninitialized");

            ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(Vec::new()));
            assert!(
                ctrl.empty_add_btn.is_visible(),
                "empty CTA must be visible when connected, initialized, 0 downloads, empty search"
            );
            assert_ne!(
                ctrl.empty_add_btn.label().as_deref(),
                ctrl.add_btn.label().as_deref(),
                "empty CTA label must stay distinct from toolbar + Add URL"
            );
            assert!(
                !ctrl.empty_add_btn.has_css_class("suggested-action"),
                "empty CTA must not compete with toolbar suggested-action primary button"
            );

            // Clicking empty CTA activates the existing Add URL modal cleanly.
            ctrl.empty_add_btn.emit_clicked();
            assert!(
                ctrl.add_url_dialog.borrow().is_some(),
                "clicking empty-state CTA must open the Add URL dialog"
            );
            if let Some(dlg) = ctrl.add_url_dialog.borrow_mut().take() {
                dlg.destroy();
            }

            // Active search with 0 downloads hides empty CTA and shows filtered empty state.
            ctrl.search_entry.set_text("needle");
            ctrl.apply_search_filter();
            assert!(!ctrl.empty_add_btn.is_visible());
            assert!(ctrl.empty_clear_btn.is_visible());
            ctrl.search_entry.set_text("");
            ctrl.apply_search_filter();
            assert!(ctrl.empty_add_btn.is_visible());

            // 4) Transient toast overrides Ready without losing error/connection semantics.
            ctrl.set_transient_status("URL copied to clipboard");
            assert_eq!(ctrl.status_label.text().as_str(), "URL copied to clipboard");
            ctrl.clear_status();
            assert_eq!(ctrl.status_label.text().as_str(), "Ready");

            // 5) Load mixed download states, realize table, check inline progress + aggregate speed.
            let mut active = sample_download_item("dl-active");
            active.status = PersistedStatus::Downloading;
            active.downloaded_bytes = 512;
            active.total_bytes = Some(1024);
            active.speed_bps = 1_048_576;

            let mut paused = sample_download_item("dl-paused");
            paused.status = PersistedStatus::Paused;
            paused.downloaded_bytes = 256;
            paused.total_bytes = Some(1024);
            paused.speed_bps = 0;

            let mut verifying = sample_download_item("dl-verify");
            verifying.status = PersistedStatus::Downloading;
            verifying.downloaded_bytes = 1024;
            verifying.total_bytes = Some(1024);
            verifying.speed_bps = 0;

            let mut completed = sample_download_item("dl-done");
            completed.status = PersistedStatus::Completed;
            completed.downloaded_bytes = 1024;
            completed.total_bytes = Some(1024);
            completed.speed_bps = 0;

            let mut failed = sample_download_item("dl-fail");
            failed.status = PersistedStatus::Failed;
            failed.speed_bps = 0;

            let mut queued = sample_download_item("dl-queued");
            queued.status = PersistedStatus::Queued;
            queued.speed_bps = 0;

            let mut unknown = sample_download_item("dl-unknown");
            unknown.status = PersistedStatus::Downloading;
            unknown.total_bytes = None;
            unknown.speed_bps = 524_288;

            ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(vec![
                active, paused, verifying, completed, failed, queued, unknown,
            ]));
            ctrl.handle_daemon_event(DaemonEvent::Progress(lindm_client::ProgressFrame {
                download_id: "dl-verify".to_string(),
                status: "verifying".to_string(),
                downloaded_bytes: 1024,
                total_bytes: Some(1024),
                total_speed_bps: 0,
                eta_seconds: None,
                segments: Vec::new(),
                last_error: None,
                file_missing: false,
            }));

            ctrl.window.present();
            let ctx = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_millis(250);
            while Instant::now() < deadline {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                if ctrl.bound_rows.borrow().len() >= 7 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }

            // Aggregate speed reflects active downloading rows (1 MiB/s + 512 KiB/s = 1.5 MiB/s).
            assert!(ctrl.speed_label.is_visible());
            assert!(ctrl.speed_label.text().starts_with("↓ "));

            // Check bound inline progress bar visibility and recycling rules.
            {
                let bound = ctrl.bound_rows.borrow();
                let active_bar = &bound
                    .get("dl-active")
                    .and_then(|r| r.status.as_ref())
                    .ok_or_else(|| anyhow::anyhow!("missing bound dl-active status cell"))?
                    .bar;
                assert!(active_bar.is_visible());
                assert!((active_bar.fraction() - 0.5).abs() < 0.01);
                assert!(!active_bar.has_css_class("lindm-inline-paused"));

                let paused_bar = &bound
                    .get("dl-paused")
                    .and_then(|r| r.status.as_ref())
                    .ok_or_else(|| anyhow::anyhow!("missing bound dl-paused status cell"))?
                    .bar;
                assert!(paused_bar.is_visible());
                assert!((paused_bar.fraction() - 0.25).abs() < 0.01);
                assert!(paused_bar.has_css_class("lindm-inline-paused"));

                for id in ["dl-verify", "dl-done", "dl-fail", "dl-queued", "dl-unknown"] {
                    let bar = &bound
                        .get(id)
                        .and_then(|r| r.status.as_ref())
                        .ok_or_else(|| anyhow::anyhow!("missing bound {id} status cell"))?
                        .bar;
                    assert!(
                        !bar.is_visible(),
                        "row {id} must not display an inline progress bar"
                    );
                }
            }

            // Narrow Status column to 56px via cascading drag: bar hides cleanly and no horizontal overflow.
            let anchor = ctrl.layout_prefs.borrow().metric_widths;
            assert!(ctrl.apply_anchored_divider_drag(anchor, 1, 200.0));
            let deadline2 = Instant::now() + Duration::from_millis(250);
            while Instant::now() < deadline2 {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            assert!(
                ctrl.columns[SortColumn::Status.index()].fixed_width() <= 58,
                "Status column must shrink to ~56px, got {}",
                ctrl.columns[SortColumn::Status.index()].fixed_width()
            );
            assert!(!ctrl.status_bar_allowed.get());
            {
                let bound = ctrl.bound_rows.borrow();
                let active_bar = &bound
                    .get("dl-active")
                    .and_then(|r| r.status.as_ref())
                    .ok_or_else(|| anyhow::anyhow!("missing bound dl-active after shrink"))?
                    .bar;
                assert!(
                    !active_bar.is_visible(),
                    "inline progress bar must hide when Status column is < 64px"
                );
            }
            if let Some(header) = ctrl.column_view.first_child() {
                let hadj_upper = ctrl.table_scroller.hadjustment().upper();
                assert!(
                    hadj_upper <= f64::from(header.width()) + 1.0,
                    "horizontal overflow after 56px Status shrink: hadj.upper={hadj_upper}, header={}",
                    header.width()
                );
            }

            // Filtered empty with existing rows must hide empty CTA and show Clear Search.
            ctrl.search_entry.set_text("no-such-download");
            ctrl.apply_search_filter();
            assert!(!ctrl.empty_add_btn.is_visible());
            assert!(ctrl.empty_clear_btn.is_visible());

            ctrl.window.destroy();
            Ok(())
        })
    }
}
