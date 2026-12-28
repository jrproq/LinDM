use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, CheckButton, DropDown, Entry, FileDialog, Grid, Label,
    LinkButton, ListBox, Orientation, PasswordEntry, ScrolledWindow, SelectionMode, Separator,
    SizeGroup, SizeGroupMode, SpinButton, Stack, StackTransitionType, StringList, ToggleButton,
    Window,
};
pub use lindm_client::SettingsTab;
use lindm_client::{load_ui_theme, save_ui_theme, UiTheme, ABOUT_LINKS};
use lindm_core::config::{MAX_CONCURRENT_DOWNLOADS, MIN_CONCURRENT_DOWNLOADS};
use lindm_core::{
    GeneralSettings, PasswordStore, ProxyAuth, ProxyMode, ProxySettings, Settings, SpawnMode,
    MAX_CONNECTIONS, MIN_CONNECTIONS,
};

use crate::client::{DaemonClient, DaemonEndpoint};
use crate::window::{apply_gtk_theme, copy_to_clipboard, spawn_rt_local};

const SETTINGS_CONTENT_WIDTH: i32 = 640;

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
    sync_footer: Rc<dyn Fn(SettingsTab)>,
    close_btn: Button,
    save_btn: Button,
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
        (self.sync_footer)(tab);
    }

    pub fn current_tab(&self) -> SettingsTab {
        self.active_tab.get()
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

    pub fn close_button(&self) -> &Button {
        &self.close_btn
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
    let root = GtkBox::new(Orientation::Vertical, 0);
    root.set_vexpand(true);
    root.set_hexpand(true);
    root.add_css_class("lindm-settings-view");

    let header_wrap = GtkBox::new(Orientation::Vertical, 0);
    header_wrap.add_css_class("lindm-settings-header");

    let header_inner = GtkBox::new(Orientation::Vertical, 0);
    header_inner.set_halign(Align::Center);
    header_inner.set_width_request(SETTINGS_CONTENT_WIDTH);

    let tab_bar = GtkBox::new(Orientation::Horizontal, 6);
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
    header_inner.append(&tab_bar);
    header_wrap.append(&header_inner);
    root.append(&header_wrap);

    let tab_stack = Stack::new();
    tab_stack.set_transition_type(StackTransitionType::None);
    tab_stack.set_vexpand(true);
    tab_stack.set_hexpand(true);

    let active_tab = Rc::new(Cell::new(initial_tab));
    let dirty = Rc::new(Cell::new(false));
    let applying = Rc::new(Cell::new(false));
    let theme_cfg_dir = client.endpoint().config_dir.clone();
    let initial_theme = load_ui_theme(&theme_cfg_dir);
    let committed_theme = Rc::new(Cell::new(initial_theme));

    let status_label = Label::new(Some("Loading current settings..."));
    status_label.set_halign(Align::Start);
    status_label.set_hexpand(true);
    status_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    status_label.add_css_class("dim-label");

    let footer_wrap = GtkBox::new(Orientation::Horizontal, 0);
    footer_wrap.add_css_class("lindm-settings-footer");

    let footer = GtkBox::new(Orientation::Horizontal, 8);
    footer.set_halign(Align::Center);
    footer.set_width_request(SETTINGS_CONTENT_WIDTH);

    let close_btn = Button::with_label("Close");
    let cancel_btn = Button::with_label("Cancel");
    let save_btn = Button::with_label("Save");
    save_btn.add_css_class("suggested-action");
    save_btn.add_css_class("lindm-primary-btn");
    save_btn.set_sensitive(false);
    save_btn.set_tooltip_text(Some("No unsaved changes"));

    let sync_footer_for_tab: Rc<dyn Fn(SettingsTab)> = {
        let dirty_ref = dirty.clone();
        let cancel_w = cancel_btn.downgrade();
        let save_w = save_btn.downgrade();
        let close_w = close_btn.downgrade();
        Rc::new(move |tab: SettingsTab| {
            let is_about = tab == SettingsTab::About;
            let show_save_cancel = !is_about || dirty_ref.get();
            if let Some(btn) = cancel_w.upgrade() {
                btn.set_visible(show_save_cancel);
            }
            if let Some(btn) = save_w.upgrade() {
                btn.set_visible(show_save_cancel);
            }
            if let Some(btn) = close_w.upgrade() {
                btn.set_visible(!show_save_cancel);
            }
        })
    };

    let mark_dirty: Rc<dyn Fn()> = {
        let dirty_ref = dirty.clone();
        let applying_ref = applying.clone();
        let save_w = save_btn.downgrade();
        let active_ref = active_tab.clone();
        let sync_footer = sync_footer_for_tab.clone();
        Rc::new(move || {
            if !applying_ref.get() {
                dirty_ref.set(true);
                if let Some(btn) = save_w.upgrade() {
                    btn.set_sensitive(true);
                    btn.set_tooltip_text(None);
                }
                sync_footer(active_ref.get());
            }
        })
    };

    let general_ui = build_general_tab(
        parent,
        &initial.general,
        client.endpoint().clone(),
        initial_theme,
    );
    general_ui.connect_dirty(&mark_dirty);
    tab_stack.add_named(&general_ui.container, Some(tab_name(SettingsTab::General)));

    let proxy_ui = build_proxy_tab(&initial.proxy);
    proxy_ui.connect_dirty(&mark_dirty);
    tab_stack.add_named(&proxy_ui.container, Some(tab_name(SettingsTab::Proxy)));

    let passwords_ui = build_passwords_tab(&initial.passwords, &mark_dirty);
    tab_stack.add_named(
        &passwords_ui.container,
        Some(tab_name(SettingsTab::Passwords)),
    );

    let about_ui = build_about_tab(client.clone(), rt.clone(), Rc::new(on_update_available));
    tab_stack.add_named(&about_ui.container, Some(tab_name(SettingsTab::About)));

    root.append(&tab_stack);

    footer.append(&status_label);
    footer.append(&close_btn);
    footer.append(&cancel_btn);
    footer.append(&save_btn);
    footer_wrap.append(&footer);
    root.append(&footer_wrap);

    for (idx, (tab, _)) in tab_specs.iter().enumerate() {
        let tab = *tab;
        let stack_w = tab_stack.downgrade();
        let active_ref = active_tab.clone();
        let sync_footer = sync_footer_for_tab.clone();
        tab_buttons[idx].connect_toggled(move |btn| {
            if btn.is_active() {
                active_ref.set(tab);
                if let Some(st) = stack_w.upgrade() {
                    st.set_visible_child_name(tab_name(tab));
                }
                sync_footer(tab);
            }
        });
    }

    let initial_idx = initial_tab.page_index() as usize;
    tab_buttons[initial_idx].set_active(true);
    tab_stack.set_visible_child_name(tab_name(initial_tab));
    sync_footer_for_tab(initial_tab);

    let on_close = Rc::new(on_close);
    for btn in [&cancel_btn, &close_btn] {
        let on_close_cb = on_close.clone();
        let committed = committed_theme.clone();
        btn.connect_clicked(move |_| {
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
        let applying_get = applying.clone();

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
                    if let Some(lbl) = status_get.upgrade() {
                        set_settings_status(&lbl, "", false);
                    }
                }
                Ok(Err(err)) => {
                    if let Some(lbl) = status_get.upgrade() {
                        set_settings_status(
                            &lbl,
                            &format!("Could not refresh settings: {err}"),
                            true,
                        );
                    }
                }
                Err(err) => {
                    if let Some(lbl) = status_get.upgrade() {
                        set_settings_status(&lbl, &format!("Settings task failed: {err}"), true);
                    }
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
    let on_close_save = on_close.clone();
    save_btn.connect_clicked(move |_| {
        let mut candidate = base_save.borrow().clone();
        general_ui.apply_to(&mut candidate.general);
        candidate.proxy = proxy_ui.collect();
        candidate.passwords = passwords_ui.collect();
        let chosen_theme = general_ui.selected_theme();

        if let Err(err) = candidate.validate() {
            if let Some(lbl) = save_status.upgrade() {
                set_settings_status(&lbl, &format!("Invalid settings: {err}"), true);
            }
            return;
        }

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

        spawn_rt_local(
            &rt,
            async move { client_put.update_settings(&candidate).await },
            move |res| match res {
                Ok(Ok(saved)) => {
                    let _ = save_ui_theme(&theme_dir_put, chosen_theme);
                    committed_put.set(chosen_theme);
                    dirty_put.set(false);
                    apply_gtk_theme(chosen_theme);
                    on_saved_put(saved);
                    on_close_put();
                }
                Ok(Err(err)) => {
                    if let Some(lbl) = status_put.upgrade() {
                        set_settings_status(&lbl, &format!("Save failed: {err}"), true);
                    }
                    if let Some(btn) = btn_put.upgrade() {
                        btn.set_sensitive(true);
                    }
                }
                Err(err) => {
                    if let Some(lbl) = status_put.upgrade() {
                        set_settings_status(&lbl, &format!("Save task failed: {err}"), true);
                    }
                    if let Some(btn) = btn_put.upgrade() {
                        btn.set_sensitive(true);
                    }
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
        sync_footer: sync_footer_for_tab,
        close_btn,
        save_btn,
    }
}

#[derive(Clone)]
struct GeneralTab {
    container: ScrolledWindow,
    theme_dropdown: DropDown,
    max_connections: SpinButton,
    max_concurrent_downloads: SpinButton,
    spawn_mode: DropDown,
    bandwidth_limit: SpinButton,
    default_ua: Entry,
    force_default_ua: CheckButton,
    download_dir: Entry,
    create_category_folders: CheckButton,
    temp_dir: Entry,
    preserve_server_mtime: CheckButton,
    show_progress_window: CheckButton,
    show_completion_dialog: CheckButton,
    autostart: CheckButton,
    check_updates_on_startup: CheckButton,
}

impl GeneralTab {
    fn selected_theme(&self) -> UiTheme {
        match self.theme_dropdown.selected() {
            1 => UiTheme::Dark,
            2 => UiTheme::System,
            _ => UiTheme::Light,
        }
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
        {
            let mark = mark_dirty.clone();
            self.theme_dropdown.connect_selected_notify(move |_| mark());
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
        for cb in [
            &self.force_default_ua,
            &self.create_category_folders,
            &self.preserve_server_mtime,
            &self.show_progress_window,
            &self.show_completion_dialog,
            &self.autostart,
            &self.check_updates_on_startup,
        ] {
            let mark = mark_dirty.clone();
            cb.connect_toggled(move |_| mark());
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
    content.set_margin_bottom(34);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content
}

fn append_section(parent: &GtkBox, title: &str, body: &impl IsA<gtk4::Widget>, first: bool) {
    if !first {
        let sep = Separator::new(Orientation::Horizontal);
        sep.add_css_class("lindm-hairline");
        sep.set_margin_top(14);
        sep.set_margin_bottom(6);
        parent.append(&sep);
    }
    let section = GtkBox::new(Orientation::Vertical, 10);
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
    let content = make_tab_content_box(10);

    let theme_choices = StringList::new(&["Light", "Dark", "System"]);
    let theme_dropdown = DropDown::new(Some(theme_choices), gtk4::Expression::NONE);
    theme_dropdown.set_halign(Align::Start);
    theme_dropdown.set_selected(match initial_theme {
        UiTheme::Light => 0,
        UiTheme::Dark => 1,
        UiTheme::System => 2,
    });
    // Live-preview theme selection; persisted only on Save and reverted on Cancel/Escape.
    theme_dropdown.connect_selected_notify(move |dd| {
        let next = match dd.selected() {
            1 => UiTheme::Dark,
            2 => UiTheme::System,
            _ => UiTheme::Light,
        };
        apply_gtk_theme(next);
    });

    let max_connections =
        SpinButton::with_range(f64::from(MIN_CONNECTIONS), f64::from(MAX_CONNECTIONS), 1.0);
    max_connections.set_halign(Align::Start);

    let max_concurrent_downloads = SpinButton::with_range(
        f64::from(MIN_CONCURRENT_DOWNLOADS),
        f64::from(MAX_CONCURRENT_DOWNLOADS),
        1.0,
    );
    max_concurrent_downloads.set_halign(Align::Start);

    let spawn_modes = StringList::new(&["All at once", "One by one"]);
    let spawn_mode = DropDown::new(Some(spawn_modes), gtk4::Expression::NONE);
    spawn_mode.set_halign(Align::Start);

    let bandwidth_limit = SpinButton::with_range(0.0, 1_000_000.0, 64.0);
    bandwidth_limit.set_halign(Align::Start);
    bandwidth_limit.set_tooltip_text(Some("Global speed limit in KB/s (0 = unlimited)"));

    let default_ua = Entry::new();
    default_ua.set_hexpand(true);

    let force_default_ua = CheckButton::with_label("Always use default User-Agent");

    let download_dir = Entry::new();
    download_dir.set_hexpand(true);
    let download_dir_row = make_dir_picker_row(parent, &download_dir, "Select Download Folder");

    let create_category_folders =
        CheckButton::with_label("Sort downloads into category subfolders");

    let temp_dir = Entry::new();
    temp_dir.set_hexpand(true);
    let temp_dir_row = make_dir_picker_row(parent, &temp_dir, "Select Temporary Folder");

    let preserve_server_mtime = CheckButton::with_label("Keep original file date from server");
    let show_progress_window =
        CheckButton::with_label("Show compact progress window when download starts");
    let show_completion_dialog = CheckButton::with_label("Show completion dialog when finished");
    let autostart = CheckButton::with_label("Start LinDM automatically on login");
    let check_updates_on_startup = CheckButton::with_label("Check for updates on startup");

    let token_row = GtkBox::new(Orientation::Horizontal, 8);
    let copy_token_btn = Button::with_label("Copy Extension Token");
    copy_token_btn.set_tooltip_text(Some(
        "Copy connection token to paste into browser extension Settings",
    ));
    let copy_feedback = Label::new(None);
    copy_feedback.add_css_class("dim-label");
    token_row.append(&copy_token_btn);
    token_row.append(&copy_feedback);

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
                    lbl.set_text("Copied to clipboard");
                } else {
                    lbl.set_text("Clipboard unavailable");
                }
            }
            Err(_) => {
                lbl.set_text("Extension token unavailable");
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

    let label_group = SizeGroup::new(SizeGroupMode::Horizontal);

    let appearance_grid = make_section_grid();
    attach_row_grouped(
        &appearance_grid,
        0,
        "Theme:",
        &theme_dropdown,
        Some(&label_group),
    );
    append_section(&content, "Appearance", &appearance_grid, true);

    let folders_grid = make_section_grid();
    attach_row_grouped(
        &folders_grid,
        0,
        "Download folder:",
        &download_dir_row,
        Some(&label_group),
    );
    attach_row_grouped(
        &folders_grid,
        1,
        "Temporary folder:",
        &temp_dir_row,
        Some(&label_group),
    );
    append_section(&content, "Folders", &folders_grid, false);

    let conn_grid = make_section_grid();
    attach_row_grouped(
        &conn_grid,
        0,
        "Max connections:",
        &max_connections,
        Some(&label_group),
    );
    attach_row_grouped(
        &conn_grid,
        1,
        "Max concurrent downloads:",
        &max_concurrent_downloads,
        Some(&label_group),
    );
    attach_row_grouped(
        &conn_grid,
        2,
        "Start connections:",
        &spawn_mode,
        Some(&label_group),
    );
    attach_row_grouped(
        &conn_grid,
        3,
        "Speed limit (KB/s):",
        &bandwidth_limit,
        Some(&label_group),
    );
    attach_row_grouped(
        &conn_grid,
        4,
        "Default User-Agent:",
        &default_ua,
        Some(&label_group),
    );
    append_section(&content, "Connections and Speed", &conn_grid, false);

    let behavior_box = GtkBox::new(Orientation::Vertical, 6);
    behavior_box.append(&create_category_folders);
    behavior_box.append(&preserve_server_mtime);
    behavior_box.append(&force_default_ua);
    behavior_box.append(&show_progress_window);
    behavior_box.append(&show_completion_dialog);
    behavior_box.append(&autostart);
    behavior_box.append(&check_updates_on_startup);
    append_section(&content, "Behavior", &behavior_box, false);

    append_section(&content, "Browser Extension", &token_row, false);

    let scroller = ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build();

    let tab = GeneralTab {
        container: scroller,
        theme_dropdown,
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
    use_auth: CheckButton,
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
            self.use_auth.connect_toggled(move |_| mark());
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
    let content = make_tab_content_box(10);
    let label_group = SizeGroup::new(SizeGroupMode::Horizontal);

    let server_grid = make_section_grid();
    let modes = StringList::new(&["No Proxy", "HTTP Proxy", "SOCKS5 Proxy"]);
    let mode = DropDown::new(Some(modes), gtk4::Expression::NONE);
    mode.set_halign(Align::Start);

    let host = Entry::new();
    host.set_hexpand(true);
    host.set_placeholder_text(Some("127.0.0.1"));

    let port = SpinButton::with_range(0.0, 65535.0, 1.0);
    port.set_halign(Align::Start);

    attach_row_grouped(&server_grid, 0, "Proxy type:", &mode, Some(&label_group));
    attach_row_grouped(&server_grid, 1, "Host:", &host, Some(&label_group));
    attach_row_grouped(&server_grid, 2, "Port:", &port, Some(&label_group));
    append_section(&content, "Proxy Server", &server_grid, true);

    let auth_grid = make_section_grid();
    let use_auth = CheckButton::with_label("Proxy requires authentication");

    let username = Entry::new();
    username.set_hexpand(true);

    let password = PasswordEntry::new();
    password.set_hexpand(true);
    password.set_show_peek_icon(true);

    auth_grid.attach(&use_auth, 1, 0, 1, 1);
    attach_row_grouped(&auth_grid, 1, "Username:", &username, Some(&label_group));
    attach_row_grouped(&auth_grid, 2, "Password:", &password, Some(&label_group));
    append_section(&content, "Authentication", &auth_grid, false);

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
    use_auth.connect_toggled(move |_| sync_auth());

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
        empty.set_margin_top(10);
        empty.set_margin_bottom(10);
        list.append(&empty);
        if restore_focus {
            domain_entry.grab_focus();
        }
        return;
    }

    let mut first_remove_btn: Option<Button> = None;
    for entry in entries {
        let row = GtkBox::new(Orientation::Horizontal, 8);
        row.set_margin_top(6);
        row.set_margin_bottom(6);

        let domain_lbl = Label::new(Some(&entry.domain));
        domain_lbl.set_halign(Align::Start);
        domain_lbl.set_hexpand(true);
        domain_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        domain_lbl.add_css_class("lindm-kv-key");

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
    let content = make_tab_content_box(10);

    let saved_body = GtkBox::new(Orientation::Vertical, 6);
    let hint = Label::new(Some("Matched automatically by domain during downloads."));
    hint.set_halign(Align::Start);
    hint.add_css_class("dim-label");
    saved_body.append(&hint);

    let list = ListBox::new();
    list.set_selection_mode(SelectionMode::None);
    list.add_css_class("lindm-plain-list");
    saved_body.append(&list);
    append_section(&content, "Saved Site Logins", &saved_body, true);

    let form = GtkBox::new(Orientation::Horizontal, 6);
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
    add_btn.add_css_class("suggested-action");
    add_btn.add_css_class("lindm-primary-btn");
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
    append_section(&content, "Add Credential", &form, false);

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

fn build_about_tab(
    client: DaemonClient,
    rt: Arc<tokio::runtime::Runtime>,
    on_update_available: Rc<dyn Fn(String, String)>,
) -> AboutTab {
    let content = make_tab_content_box(10);

    let about_box = GtkBox::new(Orientation::Vertical, 8);
    let summary = Label::new(Some(
        "Open-source desktop download manager for Linux and Windows",
    ));
    summary.set_halign(Align::Start);
    summary.set_wrap(true);
    summary.add_css_class("dim-label");
    about_box.append(&summary);

    let info_grid = Grid::new();
    info_grid.set_row_spacing(6);
    info_grid.set_column_spacing(12);

    let app_ver = Label::new(Some(&format!("v{}", env!("CARGO_PKG_VERSION"))));
    app_ver.set_halign(Align::Start);
    app_ver.add_css_class("lindm-mono");

    let daemon_ver = Label::new(Some("Checking..."));
    daemon_ver.set_halign(Align::Start);
    daemon_ver.add_css_class("lindm-mono");

    let platform = Label::new(Some("Linux (GTK4)"));
    platform.set_halign(Align::Start);

    let license = Label::new(Some("MIT License"));
    license.set_halign(Align::Start);

    attach_row(&info_grid, 0, "App version:", &app_ver);
    attach_row(&info_grid, 1, "Daemon version:", &daemon_ver);
    attach_row(&info_grid, 2, "Platform:", &platform);
    attach_row(&info_grid, 3, "License:", &license);
    about_box.append(&info_grid);
    append_section(&content, "LinDM", &about_box, true);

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

    let update_row = GtkBox::new(Orientation::Horizontal, 8);
    let check_now_btn = Button::with_label("Check Now");
    let update_result_lbl = Label::new(None);
    update_result_lbl.set_halign(Align::Start);
    update_result_lbl.set_hexpand(true);
    update_result_lbl.set_wrap(true);
    update_result_lbl.add_css_class("dim-label");
    update_row.append(&check_now_btn);
    update_row.append(&update_result_lbl);
    append_section(&content, "Updates", &update_row, false);

    {
        let btn_weak = check_now_btn.downgrade();
        let result_weak = update_result_lbl.downgrade();
        check_now_btn.connect_clicked(move |_| {
            if let Some(btn) = btn_weak.upgrade() {
                btn.set_sensitive(false);
            }
            if let Some(lbl) = result_weak.upgrade() {
                lbl.set_text("Checking for updates...");
            }
            let client_chk = client.clone();
            let btn_done = btn_weak.clone();
            let result_done = result_weak.clone();
            let on_update = on_update_available.clone();
            spawn_rt_local(
                &rt,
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

    let links_box = GtkBox::new(Orientation::Vertical, 2);
    for &(label, uri) in ABOUT_LINKS {
        let link = LinkButton::with_label(uri, label);
        link.set_halign(Align::Start);
        link.add_css_class("lindm-link");
        links_box.append(&link);
    }
    append_section(&content, "Links", &links_box, false);

    let scroller = ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build();

    AboutTab {
        container: scroller,
    }
}

fn make_section_grid() -> Grid {
    let grid = Grid::new();
    grid.set_row_spacing(8);
    grid.set_column_spacing(12);
    grid
}

fn attach_row(grid: &Grid, row: i32, label_text: &str, widget: &impl IsA<gtk4::Widget>) {
    attach_row_grouped(grid, row, label_text, widget, None);
}

fn attach_row_grouped(
    grid: &Grid,
    row: i32,
    label_text: &str,
    widget: &impl IsA<gtk4::Widget>,
    size_group: Option<&SizeGroup>,
) {
    let label = Label::new(Some(label_text));
    label.set_halign(Align::End);
    if let Some(group) = size_group {
        group.add_widget(&label);
    }
    let widget_ref: &gtk4::Widget = widget.as_ref();
    widget_ref.update_relation(&[gtk4::accessible::Relation::LabelledBy(
        &[label.upcast_ref()],
    )]);
    if let Some(child) = widget_ref.first_child() {
        if child.is::<Entry>() || child.is::<PasswordEntry>() || child.is::<SpinButton>() {
            child.update_relation(&[gtk4::accessible::Relation::LabelledBy(
                &[label.upcast_ref()],
            )]);
        }
    }
    grid.attach(&label, 0, row, 1, 1);
    grid.attach(widget, 1, row, 1, 1);
}

fn make_dir_picker_row(parent: &Window, entry: &Entry, title: &'static str) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 6);
    row.set_hexpand(true);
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
    fn attach_row_and_passwords_tab_wire_at_spi_accessibility_metadata() -> anyhow::Result<()> {
        crate::run_on_gtk_thread(|| {
            let grid = make_section_grid();
            let entry = Entry::new();
            attach_row(&grid, 0, "Host:", &entry);
            assert!(grid.child_at(0, 0).is_some());
            assert!(grid.child_at(1, 0).is_some());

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
