use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gtk4::gdk;
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, CheckButton, DropDown, Entry, FileDialog, Grid, Label,
    LinkButton, ListBox, Notebook, Orientation, PasswordEntry, ScrolledWindow, SelectionMode,
    SpinButton, StringList, Window,
};
use lindm_core::config::{MAX_CONCURRENT_DOWNLOADS, MIN_CONCURRENT_DOWNLOADS};
use lindm_core::{
    GeneralSettings, PasswordStore, ProxyAuth, ProxyMode, ProxySettings, Settings, SpawnMode,
    MAX_CONNECTIONS, MIN_CONNECTIONS,
};

use crate::client::{DaemonClient, DaemonEndpoint};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Proxy,
    Passwords,
    About,
}

impl SettingsTab {
    pub fn page_index(self) -> u32 {
        match self {
            Self::General => 0,
            Self::Proxy => 1,
            Self::Passwords => 2,
            Self::About => 3,
        }
    }
}

pub fn open_settings_dialog<F>(
    parent: &Window,
    client: DaemonClient,
    rt: Arc<tokio::runtime::Runtime>,
    initial: Settings,
    initial_tab: SettingsTab,
    on_saved: F,
) -> (Window, Notebook)
where
    F: Fn(Settings) + 'static,
{
    let dialog = Window::builder()
        .title("lindm Settings")
        .transient_for(parent)
        .modal(true)
        .default_width(560)
        .default_height(460)
        .resizable(true)
        .build();

    let root = GtkBox::new(Orientation::Vertical, 10);
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    root.set_margin_start(12);
    root.set_margin_end(12);

    let notebook = Notebook::new();
    notebook.set_vexpand(true);

    let general_ui = build_general_tab(&dialog, &initial.general, client.endpoint().clone());
    notebook.append_page(&general_ui.container, Some(&Label::new(Some("General"))));

    let proxy_ui = build_proxy_tab(&initial.proxy);
    notebook.append_page(&proxy_ui.container, Some(&Label::new(Some("Proxy/Socks"))));

    let passwords_ui = build_passwords_tab(&initial.passwords);
    notebook.append_page(
        &passwords_ui.container,
        Some(&Label::new(Some("Passwords"))),
    );

    let about_ui = build_about_tab(&initial.general, client.clone(), rt.clone());
    notebook.append_page(&about_ui.container, Some(&Label::new(Some("About"))));
    notebook.set_current_page(Some(initial_tab.page_index()));

    root.append(&notebook);

    let status_label = Label::new(Some("Loading current settings…"));
    status_label.set_halign(Align::Start);
    status_label.set_wrap(true);
    status_label.add_css_class("dim-label");

    let footer = GtkBox::new(Orientation::Horizontal, 8);
    status_label.set_hexpand(true);
    let cancel_btn = Button::with_label("Cancel");
    let save_btn = Button::with_label("Save");
    save_btn.add_css_class("suggested-action");

    footer.append(&status_label);
    footer.append(&cancel_btn);
    footer.append(&save_btn);
    root.append(&footer);

    dialog.set_child(Some(&root));

    let cancel_dialog = dialog.clone();
    cancel_btn.connect_clicked(move |_| cancel_dialog.close());

    {
        let client_get = client.clone();
        let rt_get = rt.clone();
        let general_apply = general_ui.clone();
        let proxy_apply = proxy_ui.clone();
        let passwords_apply = passwords_ui.clone();
        let about_apply = about_ui.clone();
        let status_get = status_label.clone();

        gtk4::glib::MainContext::default().spawn_local(async move {
            let res = rt_get
                .spawn(async move { client_get.get_settings().await })
                .await;
            match res {
                Ok(Ok(fresh)) => {
                    general_apply.apply(&fresh.general);
                    proxy_apply.apply(&fresh.proxy);
                    passwords_apply.apply(&fresh.passwords);
                    about_apply.apply(&fresh.general);
                    status_get.set_text("");
                }
                Ok(Err(err)) => {
                    status_get.set_text(&format!("Could not refresh settings: {err}"));
                }
                Err(err) => {
                    status_get.set_text(&format!("Settings task failed: {err}"));
                }
            }
        });
    }

    let on_saved = Rc::new(on_saved);
    let save_dialog = dialog.clone();
    let save_status = status_label.clone();
    let save_btn_clone = save_btn.clone();
    let about_collect = about_ui.clone();
    save_btn.connect_clicked(move |_| {
        let mut general = general_ui.collect();
        general.check_updates_on_startup = about_collect.check_updates_on_startup.is_active();
        let candidate = Settings {
            general,
            proxy: proxy_ui.collect(),
            passwords: passwords_ui.collect(),
        };

        if let Err(err) = candidate.validate() {
            save_status.set_text(&format!("Invalid settings: {err}"));
            return;
        }

        save_btn_clone.set_sensitive(false);
        save_status.set_text("Saving…");

        let client_put = client.clone();
        let rt_put = rt.clone();
        let dialog_put = save_dialog.clone();
        let status_put = save_status.clone();
        let btn_put = save_btn_clone.clone();
        let on_saved_put = on_saved.clone();

        gtk4::glib::MainContext::default().spawn_local(async move {
            let res = rt_put
                .spawn(async move { client_put.update_settings(&candidate).await })
                .await;
            match res {
                Ok(Ok(saved)) => {
                    on_saved_put(saved);
                    dialog_put.close();
                }
                Ok(Err(err)) => {
                    status_put.set_text(&format!("Save failed: {err}"));
                    btn_put.set_sensitive(true);
                }
                Err(err) => {
                    status_put.set_text(&format!("Save task failed: {err}"));
                    btn_put.set_sensitive(true);
                }
            }
        });
    });

    crate::window::attach_escape_close(&dialog);
    dialog.present();
    (dialog, notebook)
}

#[derive(Clone, Default)]
struct UpdateMetaCache {
    last_update_check_ts: Option<i64>,
    last_update_etag: Option<String>,
    last_known_latest_version: Option<String>,
    last_known_release_url: Option<String>,
    dismissed_update_version: Option<String>,
}

#[derive(Clone)]
struct GeneralTab {
    container: ScrolledWindow,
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
    close_to_tray: Rc<Cell<bool>>,
    update_meta: Rc<RefCell<UpdateMetaCache>>,
}

impl GeneralTab {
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
        self.close_to_tray.set(g.close_to_tray);
        *self.update_meta.borrow_mut() = UpdateMetaCache {
            last_update_check_ts: g.last_update_check_ts,
            last_update_etag: g.last_update_etag.clone(),
            last_known_latest_version: g.last_known_latest_version.clone(),
            last_known_release_url: g.last_known_release_url.clone(),
            dismissed_update_version: g.dismissed_update_version.clone(),
        };
    }

    fn collect(&self) -> GeneralSettings {
        let spawn_mode = match self.spawn_mode.selected() {
            1 => SpawnMode::OneByOne,
            _ => SpawnMode::AllAtOnce,
        };
        let meta = self.update_meta.borrow().clone();
        GeneralSettings {
            max_connections: self
                .max_connections
                .value_as_int()
                .clamp(i32::from(MIN_CONNECTIONS), i32::from(MAX_CONNECTIONS))
                as u8,
            max_concurrent_downloads: self.max_concurrent_downloads.value_as_int().clamp(
                i32::from(MIN_CONCURRENT_DOWNLOADS),
                i32::from(MAX_CONCURRENT_DOWNLOADS),
            ) as u8,
            spawn_mode,
            bandwidth_limit_kbps: self.bandwidth_limit.value_as_int().max(0) as u64,
            default_ua: self.default_ua.text().trim().to_string(),
            force_default_ua: self.force_default_ua.is_active(),
            download_dir: PathBuf::from(self.download_dir.text().trim()),
            create_category_folders: self.create_category_folders.is_active(),
            temp_dir: PathBuf::from(self.temp_dir.text().trim()),
            preserve_server_mtime: self.preserve_server_mtime.is_active(),
            show_completion_dialog: self.show_completion_dialog.is_active(),
            show_progress_window: self.show_progress_window.is_active(),
            autostart: self.autostart.is_active(),
            close_to_tray: self.close_to_tray.get(),
            check_updates_on_startup: true,
            last_update_check_ts: meta.last_update_check_ts,
            last_update_etag: meta.last_update_etag,
            last_known_latest_version: meta.last_known_latest_version,
            last_known_release_url: meta.last_known_release_url,
            dismissed_update_version: meta.dismissed_update_version,
        }
    }
}

fn build_general_tab(
    parent: &Window,
    initial: &GeneralSettings,
    endpoint: DaemonEndpoint,
) -> GeneralTab {
    let grid = make_form_grid();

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
    bandwidth_limit.set_tooltip_text(Some("Per-download speed limit in KB/s (0 = unlimited)"));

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

    let token_row = GtkBox::new(Orientation::Horizontal, 8);
    let copy_token_btn = Button::with_label("Copy Extension Token");
    copy_token_btn.set_tooltip_text(Some(
        "Copy connection token to paste into browser extension Settings",
    ));
    let copy_feedback = Label::new(None);
    copy_feedback.add_css_class("dim-label");
    token_row.append(&copy_token_btn);
    token_row.append(&copy_feedback);

    let feedback_clone = copy_feedback.clone();
    copy_token_btn.connect_clicked(move |_| match endpoint.read_extension_token() {
        Ok(ext_token) => {
            if let Some(display) = gdk::Display::default() {
                display.clipboard().set_text(&ext_token);
                feedback_clone.set_text("Copied to clipboard");
            } else {
                feedback_clone.set_text("Clipboard unavailable");
            }
        }
        Err(_) => {
            feedback_clone.set_text("Extension token unavailable");
        }
    });

    attach_row(&grid, 0, "Max connections:", &max_connections);
    attach_row(
        &grid,
        1,
        "Max concurrent downloads:",
        &max_concurrent_downloads,
    );
    attach_row(&grid, 2, "Start connections:", &spawn_mode);
    attach_row(&grid, 3, "Speed limit (KB/s):", &bandwidth_limit);
    attach_row(&grid, 4, "Default User-Agent:", &default_ua);
    grid.attach(&force_default_ua, 1, 5, 1, 1);
    attach_row(&grid, 6, "Download folder:", &download_dir_row);
    grid.attach(&create_category_folders, 1, 7, 1, 1);
    attach_row(&grid, 8, "Temporary folder:", &temp_dir_row);
    grid.attach(&preserve_server_mtime, 1, 9, 1, 1);
    grid.attach(&show_progress_window, 1, 10, 1, 1);
    grid.attach(&show_completion_dialog, 1, 11, 1, 1);
    grid.attach(&autostart, 1, 12, 1, 1);
    attach_row(&grid, 13, "Browser extension:", &token_row);

    let scroller = ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&grid)
        .build();

    let tab = GeneralTab {
        container: scroller,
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
        close_to_tray: Rc::new(Cell::new(initial.close_to_tray)),
        update_meta: Rc::new(RefCell::new(UpdateMetaCache::default())),
    };
    tab.apply(initial);
    tab
}

#[derive(Clone)]
struct ProxyTab {
    container: GtkBox,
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

    fn collect(&self) -> ProxySettings {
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
    let grid = make_form_grid();

    let modes = StringList::new(&["No Proxy", "HTTP Proxy", "SOCKS5 Proxy"]);
    let mode = DropDown::new(Some(modes), gtk4::Expression::NONE);
    mode.set_halign(Align::Start);

    let host = Entry::new();
    host.set_hexpand(true);
    host.set_placeholder_text(Some("127.0.0.1"));

    let port = SpinButton::with_range(0.0, 65535.0, 1.0);
    port.set_halign(Align::Start);

    let use_auth = CheckButton::with_label("Proxy requires authentication");

    let username = Entry::new();
    username.set_hexpand(true);

    let password = PasswordEntry::new();
    password.set_hexpand(true);
    password.set_show_peek_icon(true);

    attach_row(&grid, 0, "Proxy type:", &mode);
    attach_row(&grid, 1, "Host:", &host);
    attach_row(&grid, 2, "Port:", &port);
    grid.attach(&use_auth, 1, 3, 1, 1);
    attach_row(&grid, 4, "Username:", &username);
    attach_row(&grid, 5, "Password:", &password);

    let container = GtkBox::new(Orientation::Vertical, 8);
    container.append(&grid);

    let tab = ProxyTab {
        container,
        mode: mode.clone(),
        host,
        port,
        use_auth: use_auth.clone(),
        username,
        password,
    };
    tab.apply(initial);

    let tab_mode = tab.clone();
    mode.connect_selected_notify(move |_| tab_mode.sync_sensitivity());
    let tab_auth = tab.clone();
    use_auth.connect_toggled(move |_| tab_auth.sync_sensitivity());

    tab
}

#[derive(Clone)]
struct PasswordsTab {
    container: GtkBox,
    store: Rc<RefCell<PasswordStore>>,
    list: ListBox,
}

impl PasswordsTab {
    fn apply(&self, passwords: &PasswordStore) {
        *self.store.borrow_mut() = passwords.clone();
        self.rebuild_list();
    }

    fn collect(&self) -> PasswordStore {
        self.store.borrow().clone()
    }

    fn rebuild_list(&self) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }

        let entries = self.store.borrow().entries.clone();
        if entries.is_empty() {
            let empty = Label::new(Some("No saved site logins."));
            empty.add_css_class("dim-label");
            empty.set_margin_top(16);
            empty.set_margin_bottom(16);
            self.list.append(&empty);
            return;
        }

        for entry in entries {
            let row = GtkBox::new(Orientation::Horizontal, 8);
            row.set_margin_top(4);
            row.set_margin_bottom(4);
            row.set_margin_start(8);
            row.set_margin_end(8);

            let domain_lbl = Label::new(Some(&entry.domain));
            domain_lbl.set_halign(Align::Start);
            domain_lbl.set_hexpand(true);
            domain_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);

            let user_lbl = Label::new(Some(&entry.username));
            user_lbl.set_halign(Align::Start);
            user_lbl.add_css_class("dim-label");

            let mask_lbl = Label::new(Some("••••••"));
            mask_lbl.add_css_class("dim-label");

            let remove_btn = Button::with_label("Remove");
            remove_btn.add_css_class("flat");
            remove_btn.add_css_class("destructive-action");

            let tab_clone = self.clone();
            let domain = entry.domain.clone();
            remove_btn.connect_clicked(move |_| {
                tab_clone.store.borrow_mut().remove(&domain);
                tab_clone.rebuild_list();
            });

            row.append(&domain_lbl);
            row.append(&user_lbl);
            row.append(&mask_lbl);
            row.append(&remove_btn);
            self.list.append(&row);
        }
    }
}

fn build_passwords_tab(initial: &PasswordStore) -> PasswordsTab {
    let container = GtkBox::new(Orientation::Vertical, 10);
    container.set_margin_top(12);
    container.set_margin_bottom(12);
    container.set_margin_start(12);
    container.set_margin_end(12);

    let hint = Label::new(Some("Saved site logins (matched automatically by domain):"));
    hint.set_halign(Align::Start);
    hint.add_css_class("dim-label");
    container.append(&hint);

    let list = ListBox::new();
    list.set_selection_mode(SelectionMode::None);
    list.add_css_class("boxed-list");

    let scroller = ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&list)
        .build();
    container.append(&scroller);

    let form = GtkBox::new(Orientation::Horizontal, 6);
    let domain_entry = Entry::builder()
        .placeholder_text("Domain (e.g. downloads.example.com)")
        .hexpand(true)
        .build();
    let user_entry = Entry::builder()
        .placeholder_text("Username")
        .width_chars(12)
        .build();
    let pass_entry = PasswordEntry::new();
    pass_entry.set_placeholder_text(Some("Password"));
    pass_entry.set_show_peek_icon(true);
    let add_btn = Button::with_label("Add");

    form.append(&domain_entry);
    form.append(&user_entry);
    form.append(&pass_entry);
    form.append(&add_btn);
    container.append(&form);

    let tab = PasswordsTab {
        container,
        store: Rc::new(RefCell::new(initial.clone())),
        list,
    };
    tab.rebuild_list();

    let tab_add = tab.clone();
    add_btn.connect_clicked(move |_| {
        let domain = domain_entry.text().trim().to_string();
        if domain.is_empty() {
            return;
        }
        let user = user_entry.text().to_string();
        let pass = pass_entry.text().to_string();
        tab_add.store.borrow_mut().upsert(domain, user, pass);
        domain_entry.set_text("");
        user_entry.set_text("");
        pass_entry.set_text("");
        tab_add.rebuild_list();
    });

    tab
}

#[derive(Clone)]
struct AboutTab {
    container: ScrolledWindow,
    check_updates_on_startup: CheckButton,
}

impl AboutTab {
    fn apply(&self, g: &GeneralSettings) {
        self.check_updates_on_startup
            .set_active(g.check_updates_on_startup);
    }
}

fn build_about_tab(
    initial: &GeneralSettings,
    client: DaemonClient,
    rt: Arc<tokio::runtime::Runtime>,
) -> AboutTab {
    let content = GtkBox::new(Orientation::Vertical, 12);
    content.set_margin_top(14);
    content.set_margin_bottom(14);
    content.set_margin_start(14);
    content.set_margin_end(14);

    let title = Label::new(Some("LinDM"));
    title.set_halign(Align::Start);
    title.add_css_class("lindm-prop-title");
    content.append(&title);

    let summary = Label::new(Some(
        "Open-source desktop download manager for Linux and Windows",
    ));
    summary.set_halign(Align::Start);
    summary.set_wrap(true);
    summary.add_css_class("dim-label");
    content.append(&summary);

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
    content.append(&info_grid);

    {
        let client_health = client.clone();
        let rt_health = rt.clone();
        let daemon_ver_lbl = daemon_ver.clone();
        gtk4::glib::MainContext::default().spawn_local(async move {
            let res = rt_health
                .spawn(async move { client_health.health().await })
                .await;
            match res {
                Ok(Ok(health)) => daemon_ver_lbl.set_text(&format!("v{}", health.version)),
                _ => daemon_ver_lbl.set_text("Unavailable"),
            }
        });
    }

    let updates_heading = Label::new(Some("Updates"));
    updates_heading.set_halign(Align::Start);
    updates_heading.add_css_class("lindm-kv-key");
    updates_heading.set_margin_top(6);
    content.append(&updates_heading);

    let check_updates_on_startup = CheckButton::with_label("Check for updates on startup");
    check_updates_on_startup.set_active(initial.check_updates_on_startup);
    content.append(&check_updates_on_startup);

    let update_row = GtkBox::new(Orientation::Horizontal, 8);
    let check_now_btn = Button::with_label("Check Now");
    let update_result_lbl = Label::new(None);
    update_result_lbl.set_halign(Align::Start);
    update_result_lbl.set_hexpand(true);
    update_result_lbl.set_wrap(true);
    update_result_lbl.add_css_class("dim-label");
    update_row.append(&check_now_btn);
    update_row.append(&update_result_lbl);
    content.append(&update_row);

    {
        let btn_clone = check_now_btn.clone();
        let result_clone = update_result_lbl.clone();
        check_now_btn.connect_clicked(move |_| {
            btn_clone.set_sensitive(false);
            result_clone.set_text("Checking for updates...");
            let client_chk = client.clone();
            let rt_chk = rt.clone();
            let btn_done = btn_clone.clone();
            let result_done = result_clone.clone();
            gtk4::glib::MainContext::default().spawn_local(async move {
                let res = rt_chk
                    .spawn(async move { client_chk.check_updates(true).await })
                    .await;
                match res {
                    Ok(Ok(info)) => {
                        if info.update_available {
                            if let Some(latest) = info.latest_version {
                                result_done.set_text(&format!("LinDM v{latest} is available"));
                            } else {
                                result_done.set_text("Update available");
                            }
                        } else {
                            result_done.set_text("Up to date");
                        }
                    }
                    Ok(Err(err)) => {
                        result_done.set_text(&format!("Update check failed: {err}"));
                    }
                    Err(err) => {
                        result_done.set_text(&format!("Update check task failed: {err}"));
                    }
                }
                btn_done.set_sensitive(true);
            });
        });
    }

    let links_heading = Label::new(Some("Links"));
    links_heading.set_halign(Align::Start);
    links_heading.add_css_class("lindm-kv-key");
    links_heading.set_margin_top(6);
    content.append(&links_heading);

    let links_box = GtkBox::new(Orientation::Vertical, 2);
    for (label, uri) in [
        ("GitHub Repository", "https://github.com/jrproq/LinDM"),
        ("Releases", "https://github.com/jrproq/LinDM/releases"),
        ("Report an Issue", "https://github.com/jrproq/LinDM/issues"),
        (
            "Privacy Policy",
            "https://jrproq.github.io/LinDM/privacy.html",
        ),
    ] {
        let link = LinkButton::with_label(uri, label);
        link.set_halign(Align::Start);
        links_box.append(&link);
    }
    content.append(&links_box);

    let scroller = ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&content)
        .build();

    AboutTab {
        container: scroller,
        check_updates_on_startup,
    }
}

fn make_form_grid() -> Grid {
    let grid = Grid::new();
    grid.set_row_spacing(8);
    grid.set_column_spacing(12);
    grid.set_margin_top(12);
    grid.set_margin_bottom(12);
    grid.set_margin_start(12);
    grid.set_margin_end(12);
    grid
}

fn attach_row(grid: &Grid, row: i32, label_text: &str, widget: &impl IsA<gtk4::Widget>) {
    let label = Label::new(Some(label_text));
    label.set_halign(Align::End);
    grid.attach(&label, 0, row, 1, 1);
    grid.attach(widget, 1, row, 1, 1);
}

fn make_dir_picker_row(parent: &Window, entry: &Entry, title: &'static str) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 6);
    row.set_hexpand(true);
    row.append(entry);

    let browse = Button::with_label("Browse…");
    let parent_clone = parent.clone();
    let entry_clone = entry.clone();
    browse.connect_clicked(move |_| {
        let dialog = FileDialog::builder().title(title).modal(true).build();
        let current = entry_clone.text().trim().to_string();
        if !current.is_empty() {
            let folder = gtk4::gio::File::for_path(&current);
            dialog.set_initial_folder(Some(&folder));
        }
        let entry_result = entry_clone.clone();
        dialog.select_folder(
            Some(&parent_clone),
            gtk4::gio::Cancellable::NONE,
            move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        entry_result.set_text(&path.to_string_lossy());
                    }
                }
            },
        );
    });
    row.append(&browse);
    row
}
