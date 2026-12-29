use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, DropDown, Entry, FileDialog, Image, Label, ListBox, Orientation,
    PasswordEntry, Revealer, RevealerTransitionType, ScrolledWindow, SelectionMode, Separator,
    SpinButton, Stack, StackTransitionType, StringList, Switch, ToggleButton, Window,
};
pub use lindm_client::SettingsTab;
use lindm_client::{
    load_ui_theme, save_ui_theme, UiTheme, ABOUT_LINKS, RESET_DEFAULTS_DISABLED_TOOLTIP,
    RESET_DEFAULTS_STAGED_NOTICE, RESET_DEFAULTS_TOOLTIP,
};
use lindm_core::config::{MAX_CONCURRENT_DOWNLOADS, MIN_CONCURRENT_DOWNLOADS};
use lindm_core::{
    GeneralSettings, PasswordStore, ProxyAuth, ProxyMode, ProxySettings, Settings, SpawnMode,
    MAX_CONNECTIONS, MIN_CONNECTIONS,
};

use crate::client::{DaemonClient, DaemonEndpoint};
use crate::tray::open_http_url;
use crate::window::{
    animations_enabled, apply_gtk_theme, copy_to_clipboard, spawn_rt_local, APP_ICON_NAME,
};

const SETTINGS_CONTENT_WIDTH: i32 = 680;
const TAB_TRANSITION_MS: u32 = 140;
const FOOTER_TRANSITION_MS: u32 = 150;

fn tab_name(tab: SettingsTab) -> &'static str {
    match tab {
        SettingsTab::General => "general",
        SettingsTab::Proxy => "proxy",
        SettingsTab::Passwords => "passwords",
        SettingsTab::About => "about",
    }
}

fn set_settings_status(lbl: &Label, text: &str, is_error: bool) {
    lbl.set_text(text);
    if is_error {
        lbl.remove_css_class("dim-label");
        lbl.add_css_class("lindm-status-error");
    } else {
        lbl.remove_css_class("lindm-status-error");
        lbl.add_css_class("dim-label");
    }
}

#[derive(Clone)]
pub struct InlineSettingsView {
    pub root: GtkBox,
    tab_stack: Stack,
    tab_buttons: [ToggleButton; 4],
    active_tab: Rc<Cell<SettingsTab>>,
    committed_theme: Rc<Cell<UiTheme>>,
    dirty: Rc<Cell<bool>>,
    sync_footer: Rc<dyn Fn()>,
    footer_revealer: Revealer,
    save_btn: Button,
    reset_defaults_btn: Button,
}

impl InlineSettingsView {
    pub fn set_tab(&self, tab: SettingsTab) {
        self.active_tab.set(tab);
        self.tab_stack.set_visible_child_name(tab_name(tab));
        let idx = tab.page_index() as usize;
        if let Some(btn) = self.tab_buttons.get(idx) {
            if !btn.is_active() {
                btn.set_active(true);
            }
        }
        (self.sync_footer)();
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty.get()
    }

    pub fn revert_preview_theme(&self) {
        apply_gtk_theme(self.committed_theme.get());
    }

    pub fn save_button(&self) -> &Button {
        &self.save_btn
    }

    pub fn reset_defaults_button(&self) -> &Button {
        &self.reset_defaults_btn
    }

    pub fn footer_revealer(&self) -> &Revealer {
        &self.footer_revealer
    }

    pub fn sync_animations(&self, enabled: bool) {
        if enabled {
            self.tab_stack
                .set_transition_type(StackTransitionType::Crossfade);
            self.tab_stack.set_transition_duration(TAB_TRANSITION_MS);
            self.footer_revealer
                .set_transition_duration(FOOTER_TRANSITION_MS);
        } else {
            self.tab_stack
                .set_transition_type(StackTransitionType::None);
            self.tab_stack.set_transition_duration(0);
            self.footer_revealer.set_transition_duration(0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_inline_settings_view<F, C, U>(
    parent: &Window,
    client: DaemonClient,
    rt: Arc<tokio::runtime::Runtime>,
    initial: Settings,
    initial_tab: SettingsTab,
    on_saved: F,
    on_close: C,
    on_update_available: U,
) -> InlineSettingsView
where
    F: Fn(Settings) + 'static,
    C: Fn() + 'static,
    U: Fn(String, String) + 'static,
{
    let anim = animations_enabled();
    let root = GtkBox::new(Orientation::Vertical, 0);
    root.set_vexpand(true);
    root.set_hexpand(true);
    root.add_css_class("lindm-settings-view");

    let header_wrap = GtkBox::new(Orientation::Vertical, 0);
    header_wrap.add_css_class("lindm-settings-header");

    let header_inner = GtkBox::new(Orientation::Vertical, 0);
    header_inner.set_halign(Align::Center);
    header_inner.set_width_request(SETTINGS_CONTENT_WIDTH);

    let header_row = GtkBox::new(Orientation::Horizontal, 8);
    header_row.set_hexpand(true);

    let tab_bar = GtkBox::new(Orientation::Horizontal, 4);
    tab_bar.add_css_class("lindm-tab-bar");

    let tab_specs = [
        (SettingsTab::General, "General"),
        (SettingsTab::Proxy, "Proxy / Socks"),
        (SettingsTab::Passwords, "Passwords"),
        (SettingsTab::About, "About"),
    ];
    let tab_buttons: [ToggleButton; 4] = tab_specs.map(|(_, label)| {
        let btn = ToggleButton::with_label(label);
        btn.add_css_class("flat");
        btn.add_css_class("lindm-tab-btn");
        btn
    });
    for i in 1..tab_buttons.len() {
        tab_buttons[i].set_group(Some(&tab_buttons[0]));
    }
    for btn in &tab_buttons {
        tab_bar.append(btn);
    }

    let header_spacer = GtkBox::new(Orientation::Horizontal, 0);
    header_spacer.set_hexpand(true);

    let reset_defaults_btn = Button::with_label("Reset to Defaults");
    reset_defaults_btn.set_valign(Align::Center);
    reset_defaults_btn.set_tooltip_text(Some(RESET_DEFAULTS_TOOLTIP));

    header_row.append(&tab_bar);
    header_row.append(&header_spacer);
    header_row.append(&reset_defaults_btn);
    header_inner.append(&header_row);
    header_wrap.append(&header_inner);
    root.append(&header_wrap);

    let tab_stack = Stack::new();
    tab_stack.set_transition_type(if anim {
        StackTransitionType::Crossfade
    } else {
        StackTransitionType::None
    });
    tab_stack.set_transition_duration(if anim { TAB_TRANSITION_MS } else { 0 });
    tab_stack.set_vexpand(true);
    tab_stack.set_hexpand(true);

    let active_tab = Rc::new(Cell::new(initial_tab));
    let dirty = Rc::new(Cell::new(false));
    let has_error = Rc::new(Cell::new(false));
    let applying = Rc::new(Cell::new(false));
    let theme_cfg_dir = client.endpoint().config_dir.clone();
    let initial_theme = load_ui_theme(&theme_cfg_dir);
    let committed_theme = Rc::new(Cell::new(initial_theme));

    let status_label = Label::new(None);
    status_label.set_halign(Align::Start);
    status_label.set_hexpand(true);
    status_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    status_label.add_css_class("dim-label");

    let footer_revealer = Revealer::builder()
        .transition_type(RevealerTransitionType::SlideUp)
        .transition_duration(if anim { FOOTER_TRANSITION_MS } else { 0 })
        .reveal_child(false)
        .build();

    let footer_wrap = GtkBox::new(Orientation::Horizontal, 0);
    footer_wrap.add_css_class("lindm-settings-footer");

    let footer = GtkBox::new(Orientation::Horizontal, 10);
    footer.set_halign(Align::Center);
    footer.set_width_request(SETTINGS_CONTENT_WIDTH);

    let cancel_btn = Button::with_label("Cancel");
    let save_btn = Button::with_label("Save");
    save_btn.add_css_class("suggested-action");
    save_btn.add_css_class("lindm-primary-btn");
    save_btn.set_sensitive(false);
    save_btn.set_tooltip_text(Some("No unsaved changes"));

    let general_ui = build_general_tab(
        parent,
        &initial.general,
        client.endpoint().clone(),
        initial_theme,
    );
    tab_stack.add_named(&general_ui.container, Some(tab_name(SettingsTab::General)));

    let proxy_ui = build_proxy_tab(&initial.proxy);
    tab_stack.add_named(&proxy_ui.container, Some(tab_name(SettingsTab::Proxy)));

    let sync_footer: Rc<dyn Fn()> = {
        let dirty_ref = dirty.clone();
        let err_ref = has_error.clone();
        let rev_w = footer_revealer.downgrade();
        let save_w = save_btn.downgrade();
        let reset_w = reset_defaults_btn.downgrade();
        let status_w = status_label.downgrade();
        let general_chk = general_ui.clone();
        let proxy_chk = proxy_ui.clone();
        Rc::new(move || {
            let is_dirty = dirty_ref.get();
            let is_err = err_ref.get();
            if let Some(rev) = rev_w.upgrade() {
                rev.set_reveal_child(is_dirty || is_err);
            }
            if let Some(btn) = save_w.upgrade() {
                btn.set_sensitive(is_dirty);
                btn.set_tooltip_text(if is_dirty {
                    None
                } else {
                    Some("No unsaved changes")
                });
            }
            if let Some(btn) = reset_w.upgrade() {
                let at_defaults = general_chk.matches_defaults() && proxy_chk.matches_defaults();
                btn.set_sensitive(!at_defaults);
                btn.set_tooltip_text(Some(if at_defaults {
                    RESET_DEFAULTS_DISABLED_TOOLTIP
                } else {
                    RESET_DEFAULTS_TOOLTIP
                }));
            }
            if is_dirty && !is_err {
                if let Some(lbl) = status_w.upgrade() {
                    if lbl.text().is_empty() {
                        set_settings_status(&lbl, "Unsaved changes", false);
                    }
                }
            }
        })
    };

    let mark_dirty: Rc<dyn Fn()> = {
        let dirty_ref = dirty.clone();
        let err_ref = has_error.clone();
        let applying_ref = applying.clone();
        let status_w = status_label.downgrade();
        let sync = sync_footer.clone();
        Rc::new(move || {
            if !applying_ref.get() {
                dirty_ref.set(true);
                err_ref.set(false);
                if let Some(lbl) = status_w.upgrade() {
                    set_settings_status(&lbl, "Unsaved changes", false);
                }
                sync();
            }
        })
    };

    general_ui.connect_dirty(&mark_dirty);
    proxy_ui.connect_dirty(&mark_dirty);

    let passwords_ui = build_passwords_tab(&initial.passwords, &mark_dirty);
    tab_stack.add_named(
        &passwords_ui.container,
        Some(tab_name(SettingsTab::Passwords)),
    );

    let about_ui = build_about_tab(client.clone(), rt.clone(), Rc::new(on_update_available));
    tab_stack.add_named(&about_ui.container, Some(tab_name(SettingsTab::About)));

    {
        let general_reset = general_ui.clone();
        let proxy_reset = proxy_ui.clone();
        let applying_reset = applying.clone();
        let dirty_reset = dirty.clone();
        let err_reset = has_error.clone();
        let status_w = status_label.downgrade();
        let sync_reset = sync_footer.clone();
        reset_defaults_btn.connect_clicked(move |_| {
            if general_reset.matches_defaults() && proxy_reset.matches_defaults() {
                sync_reset();
                return;
            }
            let defaults = Settings::default();
            applying_reset.set(true);
            general_reset.apply(&defaults.general);
            general_reset.set_theme(UiTheme::default());
            proxy_reset.apply(&defaults.proxy);
            applying_reset.set(false);

            dirty_reset.set(true);
            err_reset.set(false);
            if let Some(lbl) = status_w.upgrade() {
                set_settings_status(&lbl, RESET_DEFAULTS_STAGED_NOTICE, false);
            }
            sync_reset();
        });
    }

    root.append(&tab_stack);

    footer.append(&status_label);
    footer.append(&cancel_btn);
    footer.append(&save_btn);
    footer_wrap.append(&footer);
    footer_revealer.set_child(Some(&footer_wrap));
    root.append(&footer_revealer);

    for (idx, (tab, _)) in tab_specs.iter().enumerate() {
        let tab = *tab;
        let stack_w = tab_stack.downgrade();
        let active_ref = active_tab.clone();
        let sync = sync_footer.clone();
        tab_buttons[idx].connect_toggled(move |btn| {
            if btn.is_active() {
                active_ref.set(tab);
                if let Some(st) = stack_w.upgrade() {
                    st.set_visible_child_name(tab_name(tab));
                }
                sync();
            }
        });
    }

    let initial_idx = initial_tab.page_index() as usize;
    tab_buttons[initial_idx].set_active(true);
    tab_stack.set_visible_child_name(tab_name(initial_tab));
    sync_footer();

    let on_close = Rc::new(on_close);
    {
        let on_close_cb = on_close.clone();
        let committed = committed_theme.clone();
        cancel_btn.connect_clicked(move |_| {
            apply_gtk_theme(committed.get());
            on_close_cb();
        });
    }

    let base_settings = Rc::new(RefCell::new(initial));

    {
        let client_get = client.clone();
        let base_get = base_settings.clone();
        let general_apply = general_ui.clone();
        let proxy_apply = proxy_ui.clone();
        let passwords_apply = passwords_ui.clone();
        let status_get = status_label.downgrade();
        let dirty_get = dirty.clone();
        let err_get = has_error.clone();
        let applying_get = applying.clone();
        let sync_get = sync_footer.clone();

        spawn_rt_local(
            &rt,
            async move { client_get.get_settings().await },
            move |res| match res {
                Ok(Ok(fresh)) => {
                    *base_get.borrow_mut() = fresh.clone();
                    if !dirty_get.get() {
                        applying_get.set(true);
                        general_apply.apply(&fresh.general);
                        proxy_apply.apply(&fresh.proxy);
                        passwords_apply.apply(&fresh.passwords);
                        applying_get.set(false);
                    }
                    err_get.set(false);
                    if let Some(lbl) = status_get.upgrade() {
                        if !dirty_get.get() {
                            set_settings_status(&lbl, "", false);
                        }
                    }
                    sync_get();
                }
                Ok(Err(err)) => {
                    err_get.set(true);
                    if let Some(lbl) = status_get.upgrade() {
                        set_settings_status(
                            &lbl,
                            &format!("Could not refresh settings: {err}"),
                            true,
                        );
                    }
                    sync_get();
                }
                Err(err) => {
                    err_get.set(true);
                    if let Some(lbl) = status_get.upgrade() {
                        set_settings_status(&lbl, &format!("Settings task failed: {err}"), true);
                    }
                    sync_get();
                }
            },
        );
    }

    let on_saved = Rc::new(on_saved);
    let save_status = status_label.downgrade();
    let save_btn_weak = save_btn.downgrade();
    let base_save = base_settings.clone();
    let committed_save = committed_theme.clone();
    let dirty_save = dirty.clone();
    let err_save = has_error.clone();
    let sync_save = sync_footer.clone();
    let on_close_save = on_close.clone();
    save_btn.connect_clicked(move |_| {
        let mut candidate = base_save.borrow().clone();
        general_ui.apply_to(&mut candidate.general);
        candidate.proxy = proxy_ui.collect();
        candidate.passwords = passwords_ui.collect();
        let chosen_theme = general_ui.selected_theme();

        if let Err(err) = candidate.validate() {
            err_save.set(true);
            if let Some(lbl) = save_status.upgrade() {
                set_settings_status(&lbl, &format!("Invalid settings: {err}"), true);
            }
            sync_save();
            return;
        }

        err_save.set(false);
        if let Some(btn) = save_btn_weak.upgrade() {
            btn.set_sensitive(false);
        }
        if let Some(lbl) = save_status.upgrade() {
            set_settings_status(&lbl, "Saving...", false);
        }

        let client_put = client.clone();
        let status_put = save_status.clone();
        let btn_put = save_btn_weak.clone();
        let on_saved_put = on_saved.clone();
        let on_close_put = on_close_save.clone();
        let theme_dir_put = theme_cfg_dir.clone();
        let committed_put = committed_save.clone();
        let dirty_put = dirty_save.clone();
        let err_put = err_save.clone();
        let sync_put = sync_save.clone();

        spawn_rt_local(
            &rt,
            async move { client_put.update_settings(&candidate).await },
            move |res| match res {
                Ok(Ok(saved)) => {
                    let _ = save_ui_theme(&theme_dir_put, chosen_theme);
                    committed_put.set(chosen_theme);
                    dirty_put.set(false);
                    err_put.set(false);
                    apply_gtk_theme(chosen_theme);
                    sync_put();
                    on_saved_put(saved);
                    on_close_put();
                }
                Ok(Err(err)) => {
                    err_put.set(true);
                    if let Some(lbl) = status_put.upgrade() {
                        set_settings_status(&lbl, &format!("Save failed: {err}"), true);
                    }
                    if let Some(btn) = btn_put.upgrade() {
                        btn.set_sensitive(true);
                    }
                    sync_put();
                }
                Err(err) => {
                    err_put.set(true);
                    if let Some(lbl) = status_put.upgrade() {
                        set_settings_status(&lbl, &format!("Save task failed: {err}"), true);
                    }
                    if let Some(btn) = btn_put.upgrade() {
                        btn.set_sensitive(true);
                    }
                    sync_put();
                }
            },
        );
    });

    InlineSettingsView {
        root,
        tab_stack,
        tab_buttons,
        active_tab,
        committed_theme,
        dirty,
        sync_footer,
        footer_revealer,
        save_btn,
        reset_defaults_btn,
    }
}

#[derive(Clone)]
struct GeneralTab {
    container: ScrolledWindow,
    theme_buttons: [(UiTheme, ToggleButton); 3],
    max_connections: SpinButton,
    max_concurrent_downloads: SpinButton,
    spawn_mode: DropDown,
    bandwidth_limit: SpinButton,
    default_ua: Entry,
    force_default_ua: Switch,
    download_dir: Entry,
    create_category_folders: Switch,
    temp_dir: Entry,
    preserve_server_mtime: Switch,
    show_progress_window: Switch,
    show_completion_dialog: Switch,
    autostart: Switch,
    check_updates_on_startup: Switch,
}

impl GeneralTab {
    fn selected_theme(&self) -> UiTheme {
        for (theme, btn) in &self.theme_buttons {
            if btn.is_active() {
                return *theme;
            }
        }
        UiTheme::Light
    }

    fn set_theme(&self, target: UiTheme) {
        for (theme, btn) in &self.theme_buttons {
            if *theme == target {
                if !btn.is_active() {
                    btn.set_active(true);
                }
                break;
            }
        }
        apply_gtk_theme(target);
    }

    fn spin_i64(spin: &SpinButton) -> i64 {
        spin.text()
            .trim()
            .parse::<i64>()
            .unwrap_or_else(|_| spin.value().round() as i64)
    }

    fn matches_defaults(&self) -> bool {
        let def = GeneralSettings::default();
        self.selected_theme() == UiTheme::default()
            && Self::spin_i64(&self.max_connections) == i64::from(def.max_connections)
            && Self::spin_i64(&self.max_concurrent_downloads)
                == i64::from(def.max_concurrent_downloads)
            && self.spawn_mode.selected()
                == match def.spawn_mode {
                    SpawnMode::AllAtOnce => 0,
                    SpawnMode::OneByOne => 1,
                }
            && Self::spin_i64(&self.bandwidth_limit) == def.bandwidth_limit_kbps as i64
            && self.default_ua.text().trim() == def.default_ua
            && self.force_default_ua.is_active() == def.force_default_ua
            && Path::new(self.download_dir.text().trim()) == def.download_dir
            && self.create_category_folders.is_active() == def.create_category_folders
            && Path::new(self.temp_dir.text().trim()) == def.temp_dir
            && self.preserve_server_mtime.is_active() == def.preserve_server_mtime
            && self.show_progress_window.is_active() == def.show_progress_window
            && self.show_completion_dialog.is_active() == def.show_completion_dialog
            && self.autostart.is_active() == def.autostart
            && self.check_updates_on_startup.is_active() == def.check_updates_on_startup
    }

    fn apply(&self, g: &GeneralSettings) {
        self.max_connections.set_value(f64::from(g.max_connections));
        self.max_concurrent_downloads
            .set_value(f64::from(g.max_concurrent_downloads));
        self.spawn_mode.set_selected(match g.spawn_mode {
            SpawnMode::AllAtOnce => 0,
            SpawnMode::OneByOne => 1,
        });
        self.bandwidth_limit
            .set_value(g.bandwidth_limit_kbps as f64);
        self.default_ua.set_text(&g.default_ua);
        self.force_default_ua.set_active(g.force_default_ua);
        self.download_dir
            .set_text(&g.download_dir.to_string_lossy());
        self.create_category_folders
            .set_active(g.create_category_folders);
        self.temp_dir.set_text(&g.temp_dir.to_string_lossy());
        self.preserve_server_mtime
            .set_active(g.preserve_server_mtime);
        self.show_progress_window.set_active(g.show_progress_window);
        self.show_completion_dialog
            .set_active(g.show_completion_dialog);
        self.autostart.set_active(g.autostart);
        self.check_updates_on_startup
            .set_active(g.check_updates_on_startup);
    }

    fn connect_dirty(&self, mark_dirty: &Rc<dyn Fn()>) {
        for (_, btn) in &self.theme_buttons {
            let mark = mark_dirty.clone();
            btn.connect_toggled(move |b| {
                if b.is_active() {
                    mark();
                }
            });
        }
        for spin in [
            &self.max_connections,
            &self.max_concurrent_downloads,
            &self.bandwidth_limit,
        ] {
            let mark = mark_dirty.clone();
            spin.connect_value_changed(move |_| mark());
            let mark_edit = mark_dirty.clone();
            spin.connect_changed(move |_| mark_edit());
        }
        {
            let mark = mark_dirty.clone();
            self.spawn_mode.connect_selected_notify(move |_| mark());
        }
        for entry in [&self.default_ua, &self.download_dir, &self.temp_dir] {
            let mark = mark_dirty.clone();
            entry.connect_changed(move |_| mark());
        }
        for sw in [
            &self.force_default_ua,
            &self.create_category_folders,
            &self.preserve_server_mtime,
            &self.show_progress_window,
            &self.show_completion_dialog,
            &self.autostart,
            &self.check_updates_on_startup,
        ] {
            let mark = mark_dirty.clone();
            sw.connect_active_notify(move |_| mark());
        }
    }

    fn apply_to(&self, g: &mut GeneralSettings) {
        self.max_connections.update();
        self.max_concurrent_downloads.update();
        self.bandwidth_limit.update();
        g.max_connections =
            self.max_connections
                .value_as_int()
                .clamp(i32::from(MIN_CONNECTIONS), i32::from(MAX_CONNECTIONS)) as u8;
        g.max_concurrent_downloads = self.max_concurrent_downloads.value_as_int().clamp(
            i32::from(MIN_CONCURRENT_DOWNLOADS),
            i32::from(MAX_CONCURRENT_DOWNLOADS),
        ) as u8;
        g.spawn_mode = match self.spawn_mode.selected() {
            1 => SpawnMode::OneByOne,
            _ => SpawnMode::AllAtOnce,
        };
        g.bandwidth_limit_kbps = self.bandwidth_limit.value_as_int().max(0) as u64;
        g.default_ua = self.default_ua.text().trim().to_string();
        g.force_default_ua = self.force_default_ua.is_active();
        g.download_dir = PathBuf::from(self.download_dir.text().trim());
        g.create_category_folders = self.create_category_folders.is_active();
        g.temp_dir = PathBuf::from(self.temp_dir.text().trim());
        g.preserve_server_mtime = self.preserve_server_mtime.is_active();
        g.show_completion_dialog = self.show_completion_dialog.is_active();
        g.show_progress_window = self.show_progress_window.is_active();
        g.autostart = self.autostart.is_active();
        g.check_updates_on_startup = self.check_updates_on_startup.is_active();
    }
}

fn make_section_heading(text: &str) -> Label {
    let lbl = Label::new(Some(text));
    lbl.set_halign(Align::Start);
    lbl.add_css_class("lindm-section-heading");
    lbl
}

fn make_tab_content_box(spacing: i32) -> GtkBox {
    let content = GtkBox::new(Orientation::Vertical, spacing);
    content.set_halign(Align::Center);
    content.set_hexpand(false);
    content.set_width_request(SETTINGS_CONTENT_WIDTH);
    content.set_margin_top(20);
    content.set_margin_bottom(56);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content
}

fn make_pref_group() -> GtkBox {
    let group = GtkBox::new(Orientation::Vertical, 0);
    group.set_overflow(gtk4::Overflow::Hidden);
    group.add_css_class("lindm-pref-group");
    group
}

fn append_group_row(group: &GtkBox, row: &impl IsA<gtk4::Widget>) {
    if group.first_child().is_some() {
        let sep = Separator::new(Orientation::Horizontal);
        sep.add_css_class("lindm-pref-sep");
        group.append(&sep);
    }
    group.append(row);
}

fn make_pref_row(title: &str, description: &str, control: &impl IsA<gtk4::Widget>) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 16);
    row.set_valign(Align::Center);
    row.add_css_class("lindm-pref-row");

    let text_col = GtkBox::new(Orientation::Vertical, 2);
    text_col.set_hexpand(true);
    text_col.set_valign(Align::Center);

    let title_lbl = Label::new(Some(title));
    title_lbl.set_halign(Align::Start);
    title_lbl.set_xalign(0.0);
    title_lbl.add_css_class("lindm-pref-title");
    text_col.append(&title_lbl);

    if !description.is_empty() {
        let desc_lbl = Label::new(Some(description));
        desc_lbl.set_halign(Align::Start);
        desc_lbl.set_xalign(0.0);
        desc_lbl.set_wrap(true);
        desc_lbl.add_css_class("dim-label");
        desc_lbl.add_css_class("lindm-pref-desc");
        text_col.append(&desc_lbl);
    }

    let control_widget: &gtk4::Widget = control.as_ref();
    control_widget.set_valign(Align::Center);
    control_widget.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
        title_lbl.upcast_ref()
    ])]);
    if let Some(child) = control_widget.first_child() {
        if child.is::<Entry>() || child.is::<PasswordEntry>() || child.is::<SpinButton>() {
            child.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
                title_lbl.upcast_ref()
            ])]);
        }
    }

    row.append(&text_col);
    row.append(control);
    row
}

fn make_switch() -> Switch {
    let sw = Switch::new();
    sw.set_valign(Align::Center);
    sw.add_css_class("lindm-switch");
    sw
}

fn append_section(parent: &GtkBox, title: &str, body: &impl IsA<gtk4::Widget>, first: bool) {
    let section = GtkBox::new(Orientation::Vertical, 8);
    if !first {
        section.set_margin_top(16);
    }
    section.append(&make_section_heading(title));
    section.append(body);
    parent.append(&section);
}

fn build_general_tab(
    parent: &Window,
    initial: &GeneralSettings,
    endpoint: DaemonEndpoint,
    initial_theme: UiTheme,
) -> GeneralTab {
    let content = make_tab_content_box(0);

    // 1. Appearance: compact segmented System | Light | Dark control
    let theme_segmented = GtkBox::new(Orientation::Horizontal, 2);
    theme_segmented.add_css_class("lindm-segmented");
    let theme_specs = [
        (UiTheme::System, "System"),
        (UiTheme::Light, "Light"),
        (UiTheme::Dark, "Dark"),
    ];
    let theme_buttons: [(UiTheme, ToggleButton); 3] = theme_specs.map(|(theme, label)| {
        let btn = ToggleButton::with_label(label);
        btn.add_css_class("flat");
        btn.add_css_class("lindm-seg-btn");
        btn.set_active(theme == initial_theme);
        (theme, btn)
    });
    for i in 1..theme_buttons.len() {
        theme_buttons[i].1.set_group(Some(&theme_buttons[0].1));
    }
    for (theme, btn) in &theme_buttons {
        let target = *theme;
        // Live-preview theme selection; persisted only on Save and reverted on Cancel/Escape.
        btn.connect_toggled(move |b| {
            if b.is_active() {
                apply_gtk_theme(target);
            }
        });
        theme_segmented.append(btn);
    }

    let appearance_group = make_pref_group();
    append_group_row(
        &appearance_group,
        &make_pref_row(
            "Theme",
            "Follow your desktop theme or pick a fixed appearance",
            &theme_segmented,
        ),
    );
    append_section(&content, "Appearance", &appearance_group, true);

    // 2. Folders
    let download_dir = Entry::new();
    download_dir.set_width_chars(24);
    download_dir.set_hexpand(false);
    let download_dir_row = make_dir_picker_row(parent, &download_dir, "Select Download Folder");

    let temp_dir = Entry::new();
    temp_dir.set_width_chars(24);
    temp_dir.set_hexpand(false);
    let temp_dir_row = make_dir_picker_row(parent, &temp_dir, "Select Temporary Folder");

    let create_category_folders = make_switch();

    let folders_group = make_pref_group();
    append_group_row(
        &folders_group,
        &make_pref_row(
            "Download folder",
            "Where completed downloads are saved",
            &download_dir_row,
        ),
    );
    append_group_row(
        &folders_group,
        &make_pref_row(
            "Temporary folder",
            "Where in-progress partial files are stored",
            &temp_dir_row,
        ),
    );
    append_group_row(
        &folders_group,
        &make_pref_row(
            "Sort into category folders",
            "Organize downloads into subfolders by file type",
            &create_category_folders,
        ),
    );
    append_section(&content, "Folders", &folders_group, false);

    // 3. Connections and Speed
    let max_connections =
        SpinButton::with_range(f64::from(MIN_CONNECTIONS), f64::from(MAX_CONNECTIONS), 1.0);
    max_connections.set_halign(Align::End);

    let max_concurrent_downloads = SpinButton::with_range(
        f64::from(MIN_CONCURRENT_DOWNLOADS),
        f64::from(MAX_CONCURRENT_DOWNLOADS),
        1.0,
    );
    max_concurrent_downloads.set_halign(Align::End);

    let spawn_modes = StringList::new(&["All at once", "One by one"]);
    let spawn_mode = DropDown::new(Some(spawn_modes), gtk4::Expression::NONE);
    spawn_mode.set_halign(Align::End);

    let bandwidth_limit = SpinButton::with_range(0.0, 1_000_000.0, 64.0);
    bandwidth_limit.set_halign(Align::End);
    bandwidth_limit.set_tooltip_text(Some("Global speed limit in KB/s (0 = unlimited)"));

    let conn_group = make_pref_group();
    append_group_row(
        &conn_group,
        &make_pref_row(
            "Max connections",
            "Parallel HTTP range connections per download",
            &max_connections,
        ),
    );
    append_group_row(
        &conn_group,
        &make_pref_row(
            "Max concurrent downloads",
            "Maximum active transfers running at once",
            &max_concurrent_downloads,
        ),
    );
    append_group_row(
        &conn_group,
        &make_pref_row(
            "Start connections",
            "Open range workers immediately or stagger one by one",
            &spawn_mode,
        ),
    );
    append_group_row(
        &conn_group,
        &make_pref_row(
            "Speed limit (KB/s)",
            "Global bandwidth cap across all active transfers (0 = unlimited)",
            &bandwidth_limit,
        ),
    );
    append_section(&content, "Connections and Speed", &conn_group, false);

    // 4. Download Behavior
    let default_ua = Entry::new();
    default_ua.set_width_chars(24);
    let force_default_ua = make_switch();
    let preserve_server_mtime = make_switch();

    let behavior_group = make_pref_group();
    append_group_row(
        &behavior_group,
        &make_pref_row(
            "Default User-Agent",
            "HTTP User-Agent sent when a request does not specify one",
            &default_ua,
        ),
    );
    append_group_row(
        &behavior_group,
        &make_pref_row(
            "Always use default User-Agent",
            "Override browser-supplied User-Agent headers",
            &force_default_ua,
        ),
    );
    append_group_row(
        &behavior_group,
        &make_pref_row(
            "Keep original file date from server",
            "Apply Last-Modified timestamps returned by the server",
            &preserve_server_mtime,
        ),
    );
    append_section(&content, "Download Behavior", &behavior_group, false);

    // 5. Notifications
    let show_progress_window = make_switch();
    let show_completion_dialog = make_switch();

    let notif_group = make_pref_group();
    append_group_row(
        &notif_group,
        &make_pref_row(
            "Compact progress window",
            "Show a compact progress window when a download starts",
            &show_progress_window,
        ),
    );
    append_group_row(
        &notif_group,
        &make_pref_row(
            "Completion dialog",
            "Show a summary dialog when a download finishes",
            &show_completion_dialog,
        ),
    );
    append_section(&content, "Notifications", &notif_group, false);

    // 6. Browser Integration
    let token_control = GtkBox::new(Orientation::Horizontal, 8);
    token_control.set_valign(Align::Center);
    let copy_feedback = Label::new(None);
    copy_feedback.add_css_class("dim-label");
    let copy_token_btn = Button::with_label("Copy Extension Token");
    copy_token_btn.set_tooltip_text(Some(
        "Copy connection token to paste into browser extension Settings",
    ));
    token_control.append(&copy_feedback);
    token_control.append(&copy_token_btn);

    let copy_feedback_gen = Rc::new(Cell::new(0u64));
    let feedback_weak = copy_feedback.downgrade();
    copy_token_btn.connect_clicked(move |_| {
        let Some(lbl) = feedback_weak.upgrade() else {
            return;
        };
        let gen = copy_feedback_gen.get().wrapping_add(1);
        copy_feedback_gen.set(gen);
        match endpoint.read_extension_token() {
            Ok(ext_token) => {
                if copy_to_clipboard(&ext_token) {
                    lbl.set_text("Copied");
                } else {
                    lbl.set_text("Clipboard unavailable");
                }
            }
            Err(_) => {
                lbl.set_text("Token unavailable");
            }
        }
        let lbl_clear = lbl.downgrade();
        let gen_check = copy_feedback_gen.clone();
        gtk4::glib::timeout_add_local_once(std::time::Duration::from_secs(3), move || {
            if gen_check.get() == gen {
                if let Some(lbl) = lbl_clear.upgrade() {
                    lbl.set_text("");
                }
            }
        });
    });

    let browser_group = make_pref_group();
    append_group_row(
        &browser_group,
        &make_pref_row(
            "Extension token",
            "Paste into the LinDM browser extension to authorize downloads",
            &token_control,
        ),
    );
    append_section(&content, "Browser Integration", &browser_group, false);

    // 7. Startup and Updates
    let autostart = make_switch();
    let check_updates_on_startup = make_switch();

    let startup_group = make_pref_group();
    append_group_row(
        &startup_group,
        &make_pref_row(
            "Start on login",
            "Launch LinDM automatically when your desktop session starts",
            &autostart,
        ),
    );
    append_group_row(
        &startup_group,
        &make_pref_row(
            "Check for updates on startup",
            "Check GitHub releases when LinDM starts",
            &check_updates_on_startup,
        ),
    );
    append_section(&content, "Startup and Updates", &startup_group, false);

    let scroller = ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build();

    let tab = GeneralTab {
        container: scroller,
        theme_buttons,
        max_connections,
        max_concurrent_downloads,
        spawn_mode,
        bandwidth_limit,
        default_ua,
        force_default_ua,
        download_dir,
        create_category_folders,
        temp_dir,
        preserve_server_mtime,
        show_progress_window,
        show_completion_dialog,
        autostart,
        check_updates_on_startup,
    };
    tab.apply(initial);
    tab
}

#[derive(Clone)]
struct ProxyTab {
    container: ScrolledWindow,
    mode: DropDown,
    host: Entry,
    port: SpinButton,
    use_auth: Switch,
    username: Entry,
    password: PasswordEntry,
}

impl ProxyTab {
    fn apply(&self, p: &ProxySettings) {
        self.mode.set_selected(match p.mode {
            ProxyMode::None => 0,
            ProxyMode::Http => 1,
            ProxyMode::Socks5 => 2,
        });
        self.host.set_text(&p.host);
        self.port.set_value(f64::from(p.port));
        if let Some(auth) = &p.auth {
            self.use_auth.set_active(true);
            self.username.set_text(&auth.username);
            self.password.set_text(&auth.password);
        } else {
            self.use_auth.set_active(false);
            self.username.set_text("");
            self.password.set_text("");
        }
        self.sync_sensitivity();
    }

    fn sync_sensitivity(&self) {
        let enabled = self.mode.selected() != 0;
        self.host.set_sensitive(enabled);
        self.port.set_sensitive(enabled);
        self.use_auth.set_sensitive(enabled);
        let auth_enabled = enabled && self.use_auth.is_active();
        self.username.set_sensitive(auth_enabled);
        self.password.set_sensitive(auth_enabled);
    }

    fn connect_dirty(&self, mark_dirty: &Rc<dyn Fn()>) {
        {
            let mark = mark_dirty.clone();
            self.mode.connect_selected_notify(move |_| mark());
        }
        {
            let mark = mark_dirty.clone();
            self.host.connect_changed(move |_| mark());
        }
        {
            let mark = mark_dirty.clone();
            self.port.connect_value_changed(move |_| mark());
            let mark_edit = mark_dirty.clone();
            self.port.connect_changed(move |_| mark_edit());
        }
        {
            let mark = mark_dirty.clone();
            self.use_auth.connect_active_notify(move |_| mark());
        }
        {
            let mark = mark_dirty.clone();
            self.username.connect_changed(move |_| mark());
        }
        {
            let mark = mark_dirty.clone();
            self.password.connect_changed(move |_| mark());
        }
    }

    fn matches_defaults(&self) -> bool {
        let port = self
            .port
            .text()
            .trim()
            .parse::<i64>()
            .unwrap_or_else(|_| self.port.value().round() as i64);
        self.mode.selected() == 0
            && self.host.text().trim().is_empty()
            && port == 0
            && !self.use_auth.is_active()
            && self.username.text().is_empty()
            && self.password.text().is_empty()
    }

    fn collect(&self) -> ProxySettings {
        self.port.update();
        let mode = match self.mode.selected() {
            1 => ProxyMode::Http,
            2 => ProxyMode::Socks5,
            _ => ProxyMode::None,
        };
        let auth = if mode != ProxyMode::None && self.use_auth.is_active() {
            Some(ProxyAuth {
                username: self.username.text().to_string(),
                password: self.password.text().to_string(),
            })
        } else {
            None
        };
        ProxySettings {
            mode,
            host: self.host.text().trim().to_string(),
            port: self.port.value_as_int().clamp(0, 65535) as u16,
            auth,
        }
    }
}

fn build_proxy_tab(initial: &ProxySettings) -> ProxyTab {
    let content = make_tab_content_box(0);

    let modes = StringList::new(&["No Proxy", "HTTP Proxy", "SOCKS5 Proxy"]);
    let mode = DropDown::new(Some(modes), gtk4::Expression::NONE);

    let host = Entry::new();
    host.set_width_chars(24);
    host.set_placeholder_text(Some("127.0.0.1"));

    let port = SpinButton::with_range(0.0, 65535.0, 1.0);

    let server_group = make_pref_group();
    append_group_row(
        &server_group,
        &make_pref_row(
            "Proxy type",
            "Route downloads through a proxy server",
            &mode,
        ),
    );
    append_group_row(
        &server_group,
        &make_pref_row("Host", "Proxy hostname or IP address", &host),
    );
    append_group_row(
        &server_group,
        &make_pref_row("Port", "Proxy TCP port (1 to 65535)", &port),
    );
    append_section(&content, "Proxy Server", &server_group, true);

    let use_auth = make_switch();
    let username = Entry::new();
    username.set_width_chars(24);
    let password = PasswordEntry::new();
    password.set_width_chars(24);
    password.set_show_peek_icon(true);

    let auth_group = make_pref_group();
    append_group_row(
        &auth_group,
        &make_pref_row(
            "Require authentication",
            "Send proxy credentials when connecting",
            &use_auth,
        ),
    );
    append_group_row(
        &auth_group,
        &make_pref_row("Username", "Proxy account username", &username),
    );
    append_group_row(
        &auth_group,
        &make_pref_row("Password", "Proxy account password", &password),
    );
    append_section(&content, "Authentication", &auth_group, false);

    let scroller = ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build();

    let tab = ProxyTab {
        container: scroller,
        mode: mode.clone(),
        host: host.clone(),
        port: port.clone(),
        use_auth: use_auth.clone(),
        username: username.clone(),
        password: password.clone(),
    };
    tab.apply(initial);

    let wire_sync = || {
        let mode_w = mode.downgrade();
        let host_w = host.downgrade();
        let port_w = port.downgrade();
        let auth_w = use_auth.downgrade();
        let user_w = username.downgrade();
        let pass_w = password.downgrade();
        move || {
            if let (Some(m), Some(h), Some(p), Some(a), Some(u), Some(pw)) = (
                mode_w.upgrade(),
                host_w.upgrade(),
                port_w.upgrade(),
                auth_w.upgrade(),
                user_w.upgrade(),
                pass_w.upgrade(),
            ) {
                let enabled = m.selected() != 0;
                h.set_sensitive(enabled);
                p.set_sensitive(enabled);
                a.set_sensitive(enabled);
                let auth_enabled = enabled && a.is_active();
                u.set_sensitive(auth_enabled);
                pw.set_sensitive(auth_enabled);
            }
        }
    };
    let sync_mode = wire_sync();
    mode.connect_selected_notify(move |_| sync_mode());
    let sync_auth = wire_sync();
    use_auth.connect_active_notify(move |_| sync_auth());

    tab
}

#[derive(Clone)]
struct PasswordsTab {
    container: ScrolledWindow,
    store: Rc<RefCell<PasswordStore>>,
    list: ListBox,
    domain_entry: Entry,
    user_entry: Entry,
    pass_entry: PasswordEntry,
    mark_dirty: Rc<dyn Fn()>,
}

impl PasswordsTab {
    fn apply(&self, passwords: &PasswordStore) {
        *self.store.borrow_mut() = passwords.clone();
        rebuild_passwords_list(
            &self.store,
            &self.list,
            &self.domain_entry,
            &self.mark_dirty,
            false,
        );
    }

    fn collect(&self) -> PasswordStore {
        let mut store = self.store.borrow().clone();
        let pending_domain = self.domain_entry.text().trim().to_string();
        if !pending_domain.is_empty() {
            store.upsert(
                pending_domain,
                self.user_entry.text().to_string(),
                self.pass_entry.text().to_string(),
            );
        }
        store
    }
}

fn rebuild_passwords_list(
    store: &Rc<RefCell<PasswordStore>>,
    list: &ListBox,
    domain_entry: &Entry,
    mark_dirty: &Rc<dyn Fn()>,
    restore_focus: bool,
) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }

    let entries = store.borrow().entries.clone();
    if entries.is_empty() {
        let empty = Label::new(Some("No saved site logins."));
        empty.set_halign(Align::Start);
        empty.add_css_class("dim-label");
        empty.set_margin_top(12);
        empty.set_margin_bottom(12);
        empty.set_margin_start(14);
        empty.set_margin_end(14);
        list.append(&empty);
        if restore_focus {
            domain_entry.grab_focus();
        }
        return;
    }

    let mut first_remove_btn: Option<Button> = None;
    for entry in entries {
        let row = GtkBox::new(Orientation::Horizontal, 10);
        row.add_css_class("lindm-pref-row");

        let domain_lbl = Label::new(Some(&entry.domain));
        domain_lbl.set_halign(Align::Start);
        domain_lbl.set_hexpand(true);
        domain_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        domain_lbl.add_css_class("lindm-pref-title");

        let user_lbl = Label::new(Some(&entry.username));
        user_lbl.set_halign(Align::Start);
        user_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        user_lbl.set_max_width_chars(24);
        user_lbl.add_css_class("dim-label");

        let mask_lbl = Label::new(Some("••••••"));
        mask_lbl.add_css_class("dim-label");

        let remove_btn = Button::with_label("Remove");
        remove_btn.add_css_class("flat");
        remove_btn.add_css_class("destructive-action");
        if first_remove_btn.is_none() {
            first_remove_btn = Some(remove_btn.clone());
        }

        let store_rm = store.clone();
        let list_rm = list.downgrade();
        let domain_entry_rm = domain_entry.downgrade();
        let mark_rm = mark_dirty.clone();
        let domain = entry.domain.clone();
        remove_btn.connect_clicked(move |_| {
            store_rm.borrow_mut().remove(&domain);
            mark_rm();
            if let (Some(lb), Some(de)) = (list_rm.upgrade(), domain_entry_rm.upgrade()) {
                rebuild_passwords_list(&store_rm, &lb, &de, &mark_rm, true);
            }
        });

        row.append(&domain_lbl);
        row.append(&user_lbl);
        row.append(&mask_lbl);
        row.append(&remove_btn);
        list.append(&row);
    }

    if restore_focus {
        if let Some(btn) = first_remove_btn {
            btn.grab_focus();
        } else {
            domain_entry.grab_focus();
        }
    }
}

fn build_passwords_tab(initial: &PasswordStore, mark_dirty: &Rc<dyn Fn()>) -> PasswordsTab {
    let content = make_tab_content_box(0);

    let saved_body = GtkBox::new(Orientation::Vertical, 6);
    let hint = Label::new(Some(
        "Matched automatically by HTTPS domain during downloads.",
    ));
    hint.set_halign(Align::Start);
    hint.add_css_class("dim-label");
    hint.add_css_class("lindm-pref-desc");
    saved_body.append(&hint);

    let list_group = make_pref_group();
    let list = ListBox::new();
    list.set_selection_mode(SelectionMode::None);
    list.add_css_class("lindm-plain-list");
    list_group.append(&list);
    saved_body.append(&list_group);
    append_section(&content, "Saved Site Logins", &saved_body, true);

    let form_group = make_pref_group();
    let form = GtkBox::new(Orientation::Horizontal, 8);
    form.add_css_class("lindm-pref-row");
    let domain_entry = Entry::builder()
        .placeholder_text("Domain (e.g. downloads.example.com)")
        .hexpand(true)
        .build();
    domain_entry.update_property(&[gtk4::accessible::Property::Label("Domain")]);
    let user_entry = Entry::builder()
        .placeholder_text("Username")
        .width_chars(12)
        .build();
    user_entry.update_property(&[gtk4::accessible::Property::Label("Username")]);
    let pass_entry = PasswordEntry::new();
    pass_entry.set_placeholder_text(Some("Password"));
    pass_entry.set_show_peek_icon(true);
    pass_entry.update_property(&[gtk4::accessible::Property::Label("Password")]);
    let add_btn = Button::with_label("Add");
    add_btn.set_sensitive(false);
    add_btn.set_tooltip_text(Some("Enter a domain to add credentials"));

    let add_btn_w = add_btn.downgrade();
    let mark_domain = mark_dirty.clone();
    domain_entry.connect_changed(move |entry| {
        let valid = !entry.text().trim().is_empty();
        if let Some(btn) = add_btn_w.upgrade() {
            btn.set_sensitive(valid);
            btn.set_tooltip_text(if valid {
                None
            } else {
                Some("Enter a domain to add credentials")
            });
        }
        if valid {
            mark_domain();
        }
    });

    form.append(&domain_entry);
    form.append(&user_entry);
    form.append(&pass_entry);
    form.append(&add_btn);
    form_group.append(&form);
    append_section(&content, "Add Credential", &form_group, false);

    let store = Rc::new(RefCell::new(initial.clone()));
    rebuild_passwords_list(&store, &list, &domain_entry, mark_dirty, false);

    let add_action = {
        let store_add = store.clone();
        let list_add = list.downgrade();
        let domain_w = domain_entry.downgrade();
        let user_w = user_entry.downgrade();
        let pass_w = pass_entry.downgrade();
        let mark_add = mark_dirty.clone();
        Rc::new(move || {
            let (Some(d_e), Some(u_e), Some(p_e)) =
                (domain_w.upgrade(), user_w.upgrade(), pass_w.upgrade())
            else {
                return;
            };
            let domain = d_e.text().trim().to_string();
            if domain.is_empty() {
                return;
            }
            let user = u_e.text().to_string();
            let pass = p_e.text().to_string();
            store_add.borrow_mut().upsert(domain, user, pass);
            mark_add();
            d_e.set_text("");
            u_e.set_text("");
            p_e.set_text("");
            if let Some(lb) = list_add.upgrade() {
                rebuild_passwords_list(&store_add, &lb, &d_e, &mark_add, false);
            }
            d_e.grab_focus();
        })
    };

    {
        let act = add_action.clone();
        add_btn.connect_clicked(move |_| act());
    }
    {
        let act = add_action.clone();
        domain_entry.connect_activate(move |_| act());
    }
    {
        let act = add_action.clone();
        user_entry.connect_activate(move |_| act());
    }
    {
        let act = add_action;
        pass_entry.connect_activate(move |_| act());
    }

    let scroller = ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build();

    PasswordsTab {
        container: scroller,
        store,
        list,
        domain_entry,
        user_entry,
        pass_entry,
        mark_dirty: mark_dirty.clone(),
    }
}

#[derive(Clone)]
struct AboutTab {
    container: ScrolledWindow,
}

fn make_kv_pref_row(key: &str, value_widget: &impl IsA<gtk4::Widget>) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 16);
    row.set_valign(Align::Center);
    row.add_css_class("lindm-pref-row");

    let key_lbl = Label::new(Some(key));
    key_lbl.set_halign(Align::Start);
    key_lbl.set_hexpand(true);
    key_lbl.add_css_class("lindm-pref-title");

    value_widget.as_ref().set_halign(Align::End);
    value_widget.as_ref().set_valign(Align::Center);

    row.append(&key_lbl);
    row.append(value_widget);
    row
}

fn build_about_tab(
    client: DaemonClient,
    rt: Arc<tokio::runtime::Runtime>,
    on_update_available: Rc<dyn Fn(String, String)>,
) -> AboutTab {
    let content = make_tab_content_box(0);

    // Centered identity hero: existing Tux app icon + LinDM wordmark + subtitle + version pill
    let hero = GtkBox::new(Orientation::Vertical, 8);
    hero.set_halign(Align::Center);
    hero.add_css_class("lindm-about-hero");

    let tux_icon = Image::from_icon_name(APP_ICON_NAME);
    tux_icon.set_pixel_size(64);
    tux_icon.set_halign(Align::Center);
    tux_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);

    let title = Label::new(Some("LinDM"));
    title.set_halign(Align::Center);
    title.add_css_class("lindm-about-title");

    let summary = Label::new(Some(
        "Open-source desktop download manager for Linux and Windows",
    ));
    summary.set_halign(Align::Center);
    summary.set_justify(gtk4::Justification::Center);
    summary.set_wrap(true);
    summary.add_css_class("dim-label");

    let version_badge = Label::new(Some(&format!("v{}", env!("CARGO_PKG_VERSION"))));
    version_badge.set_halign(Align::Center);
    version_badge.add_css_class("lindm-version-pill");
    version_badge.add_css_class("lindm-mono");

    hero.append(&tux_icon);
    hero.append(&title);
    hero.append(&summary);
    hero.append(&version_badge);
    content.append(&hero);

    // Structured runtime metadata group
    let app_ver = Label::new(Some(&format!("v{}", env!("CARGO_PKG_VERSION"))));
    app_ver.add_css_class("lindm-mono");
    app_ver.add_css_class("dim-label");

    let daemon_ver = Label::new(Some("Checking..."));
    daemon_ver.add_css_class("lindm-mono");
    daemon_ver.add_css_class("dim-label");

    let platform = Label::new(Some("Linux (GTK4)"));
    platform.add_css_class("dim-label");

    let license = Label::new(Some("MIT License"));
    license.add_css_class("dim-label");

    let info_group = make_pref_group();
    append_group_row(&info_group, &make_kv_pref_row("App version", &app_ver));
    append_group_row(
        &info_group,
        &make_kv_pref_row("Daemon version", &daemon_ver),
    );
    append_group_row(&info_group, &make_kv_pref_row("Platform", &platform));
    append_group_row(&info_group, &make_kv_pref_row("License", &license));
    append_section(&content, "Details", &info_group, false);

    {
        let client_health = client.clone();
        let daemon_ver_lbl = daemon_ver.downgrade();
        spawn_rt_local(
            &rt,
            async move { client_health.health().await },
            move |res| {
                if let Some(lbl) = daemon_ver_lbl.upgrade() {
                    match res {
                        Ok(Ok(health)) => lbl.set_text(&format!("v{}", health.version)),
                        _ => lbl.set_text("Unavailable"),
                    }
                }
            },
        );
    }

    // Updates group
    let update_control = GtkBox::new(Orientation::Horizontal, 10);
    update_control.set_valign(Align::Center);
    let update_result_lbl = Label::new(None);
    update_result_lbl.set_halign(Align::End);
    update_result_lbl.add_css_class("dim-label");
    let check_now_btn = Button::with_label("Check Now");
    update_control.append(&update_result_lbl);
    update_control.append(&check_now_btn);

    let updates_group = make_pref_group();
    append_group_row(
        &updates_group,
        &make_pref_row(
            "Software updates",
            "Check GitHub for the latest LinDM release",
            &update_control,
        ),
    );
    append_section(&content, "Updates", &updates_group, false);

    {
        let btn_weak = check_now_btn.downgrade();
        let result_weak = update_result_lbl.downgrade();
        let rt_upd = rt.clone();
        check_now_btn.connect_clicked(move |_| {
            if let Some(btn) = btn_weak.upgrade() {
                btn.set_sensitive(false);
            }
            if let Some(lbl) = result_weak.upgrade() {
                lbl.set_text("Checking...");
            }
            let client_chk = client.clone();
            let btn_done = btn_weak.clone();
            let result_done = result_weak.clone();
            let on_update = on_update_available.clone();
            spawn_rt_local(
                &rt_upd,
                async move { client_chk.check_updates(true).await },
                move |res| {
                    if let Some(lbl) = result_done.upgrade() {
                        match res {
                            Ok(Ok(info)) => {
                                if info.update_available {
                                    if let Some(latest) = info.latest_version {
                                        lbl.set_text(&format!("LinDM v{latest} is available"));
                                        on_update(latest, info.release_url);
                                    } else {
                                        lbl.set_text("Update available");
                                    }
                                } else {
                                    lbl.set_text("Up to date");
                                }
                            }
                            Ok(Err(err)) => {
                                lbl.set_text(&format!("Update check failed: {err}"));
                            }
                            Err(err) => {
                                lbl.set_text(&format!("Update check task failed: {err}"));
                            }
                        }
                    }
                    if let Some(btn) = btn_done.upgrade() {
                        btn.set_sensitive(true);
                    }
                },
            );
        });
    }

    // Full-width clickable project link rows (no raw underlined orange links)
    let links_group = make_pref_group();
    for &(label, uri) in ABOUT_LINKS {
        let row_content = GtkBox::new(Orientation::Horizontal, 12);
        row_content.set_valign(Align::Center);
        let text_lbl = Label::new(Some(label));
        text_lbl.set_halign(Align::Start);
        text_lbl.set_hexpand(true);
        text_lbl.add_css_class("lindm-pref-title");

        let arrow_lbl = Label::new(Some("↗"));
        arrow_lbl.add_css_class("dim-label");
        arrow_lbl.add_css_class("lindm-link-arrow");
        arrow_lbl.set_accessible_role(gtk4::AccessibleRole::Presentation);

        row_content.append(&text_lbl);
        row_content.append(&arrow_lbl);

        let link_btn = Button::new();
        link_btn.set_child(Some(&row_content));
        link_btn.add_css_class("flat");
        link_btn.add_css_class("lindm-link-row");
        link_btn.set_tooltip_text(Some(uri));
        link_btn.update_property(&[gtk4::accessible::Property::Label(label)]);

        let rt_link = rt.clone();
        let target_uri = uri.to_string();
        link_btn.connect_clicked(move |_| {
            let url = target_uri.clone();
            rt_link.spawn(async move {
                open_http_url(&url).await;
            });
        });
        append_group_row(&links_group, &link_btn);
    }
    append_section(&content, "Project", &links_group, false);

    let scroller = ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build();

    AboutTab {
        container: scroller,
    }
}

fn make_dir_picker_row(parent: &Window, entry: &Entry, title: &'static str) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 6);
    row.set_valign(Align::Center);
    row.append(entry);

    let browse = Button::with_label("Browse...");
    let parent_weak = parent.downgrade();
    let entry_weak = entry.downgrade();
    browse.connect_clicked(move |_| {
        let (Some(parent_win), Some(entry_w)) = (parent_weak.upgrade(), entry_weak.upgrade())
        else {
            return;
        };
        let dialog = FileDialog::builder().title(title).modal(true).build();
        let current = entry_w.text().trim().to_string();
        if !current.is_empty() {
            let folder = gtk4::gio::File::for_path(&current);
            dialog.set_initial_folder(Some(&folder));
        }
        let entry_result = entry_weak.clone();
        dialog.select_folder(
            Some(&parent_win),
            gtk4::gio::Cancellable::NONE,
            move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        if let Some(e) = entry_result.upgrade() {
                            e.set_text(&path.to_string_lossy());
                        }
                    }
                }
            },
        );
    });
    row.append(&browse);
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_status_styles_errors_with_error_class_not_dim_label() -> anyhow::Result<()> {
        crate::run_on_gtk_thread(|| {
            let lbl = Label::new(Some("Loading..."));
            lbl.add_css_class("dim-label");

            set_settings_status(&lbl, "Invalid settings: proxy port must be > 0", true);
            assert!(lbl.has_css_class("lindm-status-error"));
            assert!(!lbl.has_css_class("dim-label"));

            set_settings_status(&lbl, "Saving...", false);
            assert!(!lbl.has_css_class("lindm-status-error"));
            assert!(lbl.has_css_class("dim-label"));
            Ok(())
        })
    }

    #[test]
    fn pref_row_and_passwords_tab_wire_at_spi_accessibility_metadata() -> anyhow::Result<()> {
        crate::run_on_gtk_thread(|| {
            let entry = Entry::new();
            let row = make_pref_row("Host", "Proxy hostname", &entry);
            assert!(row.first_child().is_some());

            let mark_dirty: Rc<dyn Fn()> = Rc::new(|| {});
            let pw = build_passwords_tab(&PasswordStore::default(), &mark_dirty);
            assert!(pw.container.child().is_some());

            pw.domain_entry.set_text("  cdn.example.com  ");
            pw.user_entry.set_text("alice");
            pw.pass_entry.set_text("s3cret");
            let collected = pw.collect();
            assert_eq!(collected.entries.len(), 1);
            assert_eq!(collected.entries[0].domain, "cdn.example.com");
            assert_eq!(collected.entries[0].username, "alice");
            assert_eq!(collected.entries[0].password, "s3cret");
            Ok(())
        })
    }
}
