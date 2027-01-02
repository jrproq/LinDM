use std::cell::Cell;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use gpui_kit::{
    div, prelude::FluentBuilder as _, px, rems, AnyElement, Context, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use rustdownload_client::{format_bytes, UiTheme, ABOUT_LINKS};
use rustdownload_core::{ProxyMode, Settings, SpawnMode, UI_SCALE_AUTO};

use crate::bridge::UpdateCheckState;
use crate::dialogs::format_pairing_code_display;
use crate::settings_dialogs;
use crate::theme::{active_nav_bg, muted_icon_color, tabular_nums};
use crate::titlebar::render_brand_mark;
use crate::AppShell;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    General,
    Connections,
    Proxy,
    Browser,
    Notifications,
    About,
}

impl SettingsSection {
    pub const ALL: [Self; 6] = [
        Self::General,
        Self::Connections,
        Self::Proxy,
        Self::Browser,
        Self::Notifications,
        Self::About,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::General => 0,
            Self::Connections => 1,
            Self::Proxy => 2,
            Self::Browser => 3,
            Self::Notifications => 4,
            Self::About => 5,
        }
    }

    pub const fn from_index(ix: usize) -> Self {
        match ix {
            0 => Self::General,
            1 => Self::Connections,
            2 => Self::Proxy,
            3 => Self::Browser,
            4 => Self::Notifications,
            _ => Self::About,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Connections => "Connections",
            Self::Proxy => "Proxy",
            Self::Browser => "Browser",
            Self::Notifications => "Notifications",
            Self::About => "About",
        }
    }

    pub const fn icon(self) -> LucideIcon {
        match self {
            Self::General => LucideIcon::SlidersHorizontal,
            Self::Connections => LucideIcon::Activity,
            Self::Proxy => LucideIcon::Globe,
            Self::Browser => LucideIcon::Compass,
            Self::Notifications => LucideIcon::Bell,
            Self::About => LucideIcon::Info,
        }
    }
}

pub struct SettingsViewState {
    pub scroll_handle: ScrollHandle,
    pinned_section: Cell<Option<SettingsSection>>,
    pending_programmatic_scroll: Cell<bool>,
    last_settled_offset_y: Cell<Option<f32>>,
}

impl Default for SettingsViewState {
    fn default() -> Self {
        Self {
            scroll_handle: ScrollHandle::new(),
            pinned_section: Cell::new(None),
            pending_programmatic_scroll: Cell::new(false),
            last_settled_offset_y: Cell::new(None),
        }
    }
}

pub fn resolve_active_section(
    offset_y: f32,
    max_y: f32,
    viewport_top: f32,
    viewport_height: f32,
    section_tops: &[f32],
) -> SettingsSection {
    let scrolled = -offset_y;
    if !max_y.is_finite() || max_y <= 1.0 || scrolled <= 8.0 {
        return SettingsSection::General;
    }
    if scrolled >= (max_y - 24.0) {
        return SettingsSection::About;
    }
    if section_tops.is_empty() {
        return SettingsSection::General;
    }
    let progress = (scrolled / max_y).clamp(0.0, 1.0);
    let reading_span = (viewport_height - 64.0).max(0.0);
    let anchor = viewport_top + scrolled + 32.0 + progress * reading_span;

    let mut active_ix = 0usize;
    for (ix, &top) in section_tops.iter().enumerate() {
        if top <= anchor {
            active_ix = ix;
        } else {
            break;
        }
    }
    SettingsSection::from_index(active_ix)
}

impl SettingsViewState {
    pub fn scroll_to(&mut self, section: SettingsSection) {
        self.pinned_section.set(Some(section));
        self.pending_programmatic_scroll.set(true);
        self.last_settled_offset_y.set(None);
        self.scroll_handle.scroll_to_top_of_item(section.index());
    }

    pub fn on_manual_scroll(&mut self) {
        self.pinned_section.set(None);
        self.pending_programmatic_scroll.set(false);
        self.last_settled_offset_y.set(None);
    }

    pub fn reset_position(&mut self) {
        self.pinned_section.set(Some(SettingsSection::General));
        self.pending_programmatic_scroll.set(true);
        self.last_settled_offset_y.set(None);
        self.scroll_handle.scroll_to_top_of_item(0);
    }

    pub fn active_section(&self) -> SettingsSection {
        let current_y = f32::from(self.scroll_handle.offset().y);
        if self.pinned_section.get().is_some() {
            if self.pending_programmatic_scroll.get() {
                self.pending_programmatic_scroll.set(false);
                self.last_settled_offset_y.set(Some(current_y));
            } else if let Some(prev_y) = self.last_settled_offset_y.get() {
                // Dragging the scrollbar thumb changes offset without firing wheel `on_scroll`.
                if (current_y - prev_y).abs() > 2.0 {
                    self.pinned_section.set(None);
                    self.last_settled_offset_y.set(None);
                }
            }
        }
        if let Some(pinned) = self.pinned_section.get() {
            return pinned;
        }

        let max_y = f32::from(self.scroll_handle.max_offset().y);
        let bounds = self.scroll_handle.bounds();
        let viewport_top = f32::from(bounds.top());
        let viewport_height = f32::from(bounds.size.height);
        let mut section_tops = Vec::with_capacity(SettingsSection::ALL.len());
        for ix in 0..SettingsSection::ALL.len() {
            if let Some(item_bounds) = self.scroll_handle.bounds_for_item(ix) {
                section_tops.push(f32::from(item_bounds.top()));
            }
        }
        if section_tops.len() == SettingsSection::ALL.len() {
            resolve_active_section(
                current_y,
                max_y,
                viewport_top,
                viewport_height,
                &section_tops,
            )
        } else if max_y > 8.0 && (-current_y) >= (max_y - 24.0) {
            SettingsSection::About
        } else {
            SettingsSection::from_index(self.scroll_handle.top_item())
        }
    }
}

pub fn render_settings_view(
    shell: &AppShell,
    _window: &mut Window,
    cx: &Context<AppShell>,
) -> impl IntoElement {
    let settings = shell.settings_cow(cx);
    let active_section = shell.settings_ui.active_section();

    h_flex()
        .items_stretch()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .bg(cx.theme().background)
        .child(render_section_rail(active_section, cx))
        .child(
            div()
                .relative()
                .flex_1()
                .h_full()
                .min_w_0()
                .min_h_0()
                .child(
                    v_flex()
                        .id("settings-scroll-feed")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&shell.settings_ui.scroll_handle)
                        .on_scroll(cx.listener(|this, _, _, cx| {
                            this.settings_ui.on_manual_scroll();
                            cx.notify();
                        }))
                        // Center each direct section block inside the pane while keeping all 6
                        // sections as direct children so ScrollHandle scroll-spy stays accurate.
                        .items_center()
                        .px_8()
                        .py_6()
                        .gap_6()
                        .child(render_general_section(shell, settings.as_ref(), cx))
                        .child(render_connections_section(settings.as_ref(), cx))
                        .child(render_proxy_section(settings.as_ref(), cx))
                        .child(render_browser_section(shell, cx))
                        .child(render_notifications_section(settings.as_ref(), cx))
                        .child(render_about_section(shell, cx)),
                )
                .vertical_scrollbar(&shell.settings_ui.scroll_handle),
        )
}

fn render_section_rail(
    active_section: SettingsSection,
    cx: &Context<AppShell>,
) -> impl IntoElement {
    let selected_bg = active_nav_bg(cx);
    let hover_bg = cx.theme().sidebar_accent;
    let fg = cx.theme().foreground;

    v_flex()
        .w(rems(13.75))
        .h_full()
        .flex_shrink_0()
        .justify_between()
        .bg(cx.theme().sidebar)
        .border_r_1()
        .border_color(cx.theme().sidebar_border)
        .child(
            v_flex()
                .p_3()
                .gap_1()
                .child(
                    div()
                        .px_2p5()
                        .pb_1p5()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().muted_foreground)
                        .child("SETTINGS"),
                )
                .children(SettingsSection::ALL.into_iter().map(|section| {
                    let selected = section == active_section;
                    let icon_color = if selected {
                        cx.theme().primary
                    } else {
                        muted_icon_color(cx)
                    };
                    let label_color = if selected {
                        cx.theme().foreground
                    } else {
                        cx.theme().muted_foreground
                    };
                    let row_hover = if selected { selected_bg } else { hover_bg };

                    div()
                        .id(SharedString::from(format!(
                            "settings-rail:{}",
                            section.label()
                        )))
                        .test_support()
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .w_full()
                        .h(rems(2.1))
                        .px_2p5()
                        .rounded(cx.theme().radius)
                        .when(selected, |el| el.bg(selected_bg))
                        .hover(move |style| style.bg(row_hover).text_color(fg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.settings_ui.scroll_to(section);
                            cx.notify();
                        }))
                        .child(Icon::new(section.icon()).small().text_color(icon_color))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(if selected {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(label_color)
                                .child(section.label()),
                        )
                })),
        )
        .child(
            div()
                .px_3()
                .pt_3()
                .pb_5()
                .border_t_1()
                .border_color(cx.theme().sidebar_border)
                .child(
                    Button::new("settings-reset-defaults")
                        .outline()
                        .small()
                        .w_full()
                        .icon(Icon::new(LucideIcon::RotateCcw).xsmall())
                        .label("Reset to Defaults")
                        .on_click(cx.listener(|this, _, window, cx| {
                            settings_dialogs::open_reset_defaults_dialog(this, window, cx);
                        })),
                ),
        )
}

fn section_block(
    id: &'static str,
    title: &'static str,
    rows: Vec<AnyElement>,
    cx: &Context<AppShell>,
) -> impl IntoElement {
    let border_color = cx.theme().border;
    let mut group = v_flex()
        .w_full()
        .rounded(cx.theme().radius_lg)
        .overflow_hidden()
        .bg(cx.theme().colors.list)
        .border_1()
        .border_color(border_color);

    for (ix, row) in rows.into_iter().enumerate() {
        if ix > 0 {
            group = group.child(div().w_full().h(px(1.0)).bg(border_color));
        }
        group = group.child(row);
    }

    v_flex()
        .id(id)
        .w_full()
        .max_w(rems(51.5))
        .gap_2()
        .child(
            div()
                .px_0p5()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().foreground)
                .child(title),
        )
        .child(group)
}

fn setting_row(
    title: &'static str,
    description: impl Into<SharedString>,
    detail: Option<SharedString>,
    control: AnyElement,
    cx: &Context<AppShell>,
) -> AnyElement {
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_4()
        .px_4()
        .py_3()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .child(title),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(description.into()),
                )
                .when_some(detail, |col, text| {
                    col.child(
                        div()
                            .pt_0p5()
                            .text_xs()
                            .font_features(tabular_nums())
                            .text_color(cx.theme().foreground)
                            .truncate()
                            .child(text),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .child(control),
        )
        .into_any_element()
}

fn on_off_toggle(
    id: &'static str,
    enabled: bool,
    on_toggle: impl Fn(&mut AppShell, bool, &mut Context<AppShell>) + 'static,
    cx: &Context<AppShell>,
) -> AnyElement {
    let label = if enabled { "On" } else { "Off" };
    let border_color = if enabled {
        cx.theme().primary
    } else {
        cx.theme().border
    };
    let text_color = if enabled {
        cx.theme().foreground
    } else {
        cx.theme().muted_foreground
    };

    Button::new(id)
        .outline()
        .small()
        .min_w(rems(3.25))
        .label(label)
        .border_color(border_color)
        .text_color(text_color)
        .on_click(cx.listener(move |this, _, _, cx| {
            on_toggle(this, !enabled, cx);
        }))
        .into_any_element()
}

fn render_appearance_segmented(current: UiTheme, cx: &Context<AppShell>) -> AnyElement {
    let options = [
        (UiTheme::Dark, "Dark", "appearance-dark"),
        (UiTheme::Light, "Light", "appearance-light"),
        (UiTheme::System, "System", "appearance-system"),
    ];

    h_flex()
        .items_center()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .p_0p5()
        .gap_0p5()
        .children(options.into_iter().map(|(pref, label, id)| {
            let selected = pref == current;
            let btn = if selected {
                Button::new(id)
                    .outline()
                    .xsmall()
                    .px_2p5()
                    .border_color(cx.theme().primary)
                    .text_color(cx.theme().foreground)
            } else {
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .px_2p5()
                    .text_color(cx.theme().muted_foreground)
            };
            btn.label(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_ui_theme(pref, window, cx);
                }))
        }))
        .into_any_element()
}

fn render_ui_scale_segmented(current_percent: u16, cx: &Context<AppShell>) -> AnyElement {
    let options = [
        (UI_SCALE_AUTO, "Auto", "ui-scale-auto"),
        (90, "90%", "ui-scale-90"),
        (100, "100%", "ui-scale-100"),
        (110, "110%", "ui-scale-110"),
        (125, "125%", "ui-scale-125"),
        (140, "140%", "ui-scale-140"),
    ];

    h_flex()
        .items_center()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .p_0p5()
        .gap_0p5()
        .children(options.into_iter().map(|(percent, label, id)| {
            let selected = percent == current_percent;
            let btn = if selected {
                Button::new(id)
                    .outline()
                    .xsmall()
                    .px_2()
                    .border_color(cx.theme().primary)
                    .text_color(cx.theme().foreground)
            } else {
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .px_2()
                    .text_color(cx.theme().muted_foreground)
            };
            btn.label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_ui_scale_percent(percent, cx);
                }))
        }))
        .into_any_element()
}

fn render_general_section(
    shell: &AppShell,
    settings: &Settings,
    cx: &Context<AppShell>,
) -> impl IntoElement {
    #[cfg(target_os = "macos")]
    const SCALE_DESC: &str = "Adjust interface text and control size (Cmd +/-, Cmd+0).";
    #[cfg(not(target_os = "macos"))]
    const SCALE_DESC: &str = "Adjust interface text and control size (Ctrl +/-, Ctrl+0).";

    let scale_percent = shell.ui_scale_percent(cx);
    let auto_percent = shell.auto_ui_scale_percent(cx);
    let scale_detail = if scale_percent == UI_SCALE_AUTO {
        Some(SharedString::from(format!("Auto ({auto_percent}%)")))
    } else if ![90, 100, 110, 125, 140].contains(&scale_percent) {
        Some(SharedString::from(format!("{scale_percent}%")))
    } else {
        None
    };

    let download_dir_str = settings.general.download_dir.display().to_string();
    let temp_dir_str = settings.general.temp_dir.display().to_string();
    let category_summary = settings.general.category_folders.summary();
    let sort_enabled = settings.general.create_category_folders;
    let preserve_mtime = settings.general.preserve_server_mtime;
    let autostart = settings.general.autostart;
    let close_to_tray = settings.general.close_to_tray;

    let rows = vec![
        setting_row(
            "Appearance",
            "Choose a light, dark, or system-matched theme.",
            None,
            render_appearance_segmented(shell.ui_theme(cx), cx),
            cx,
        ),
        setting_row(
            "Interface scale",
            SCALE_DESC,
            scale_detail,
            render_ui_scale_segmented(scale_percent, cx),
            cx,
        ),
        setting_row(
            "Download folder",
            "Default destination where finished files are saved.",
            Some(SharedString::from(download_dir_str)),
            Button::new("choose-download-dir")
                .outline()
                .small()
                .label("Choose")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.choose_settings_folder(true, window, cx);
                }))
                .into_any_element(),
            cx,
        ),
        setting_row(
            "Sort into category folders",
            "Place downloads into folders by file type automatically.",
            Some(SharedString::from(category_summary)),
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("configure-category-folders")
                        .outline()
                        .small()
                        .label("Configure")
                        .on_click(cx.listener(|this, _, window, cx| {
                            settings_dialogs::open_category_folders_dialog(this, window, cx);
                        })),
                )
                .child(on_off_toggle(
                    "toggle-category-folders",
                    sort_enabled,
                    |this, next, cx| {
                        this.mutate_and_save_settings(
                            |s| s.general.create_category_folders = next,
                            cx,
                        );
                    },
                    cx,
                ))
                .into_any_element(),
            cx,
        ),
        setting_row(
            "Temporary parts folder",
            "Directory used for partial downloads before completion.",
            Some(SharedString::from(temp_dir_str)),
            Button::new("choose-temp-dir")
                .outline()
                .small()
                .label("Choose")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.choose_settings_folder(false, window, cx);
                }))
                .into_any_element(),
            cx,
        ),
        setting_row(
            "Preserve server modified time",
            "Set the file modification timestamp from the server Last-Modified header.",
            None,
            on_off_toggle(
                "toggle-preserve-mtime",
                preserve_mtime,
                |this, next, cx| {
                    this.mutate_and_save_settings(|s| s.general.preserve_server_mtime = next, cx);
                },
                cx,
            ),
            cx,
        ),
        setting_row(
            "Launch on startup",
            "Start the background download service when you sign in.",
            None,
            on_off_toggle(
                "toggle-autostart",
                autostart,
                |this, next, cx| {
                    this.mutate_and_save_settings(|s| s.general.autostart = next, cx);
                },
                cx,
            ),
            cx,
        ),
        setting_row(
            "Close to system tray",
            "Keep downloads running in the background when the main window closes.",
            None,
            on_off_toggle(
                "toggle-close-to-tray",
                close_to_tray,
                |this, next, cx| {
                    this.mutate_and_save_settings(|s| s.general.close_to_tray = next, cx);
                },
                cx,
            ),
            cx,
        ),
    ];

    section_block("settings-section-general", "General", rows, cx)
}

fn render_connections_section(settings: &Settings, cx: &Context<AppShell>) -> impl IntoElement {
    let spawn_label = match settings.general.spawn_mode {
        SpawnMode::AllAtOnce => "All at once",
        SpawnMode::OneByOne => "One by one",
    };
    let conn_summary = format!(
        "{} connections · {}",
        settings.general.max_connections, spawn_label
    );

    let speed_str = if settings.general.bandwidth_limit_kbps == 0 {
        "Unlimited".to_string()
    } else {
        format!(
            "{}/s",
            format_bytes(settings.general.bandwidth_limit_kbps.saturating_mul(1024))
        )
    };
    let queue_summary = format!(
        "{speed_str} · {} concurrent",
        settings.general.max_concurrent_downloads
    );

    let ua_summary = if settings.general.force_default_ua {
        format!("{} · Forced for all downloads", settings.general.default_ua)
    } else {
        settings.general.default_ua.clone()
    };

    let rows = vec![
        setting_row(
            "Connections per file",
            "Parallel HTTP range connections opened for each download.",
            Some(SharedString::from(conn_summary)),
            Button::new("edit-connections")
                .outline()
                .small()
                .label("Edit")
                .on_click(cx.listener(|this, _, window, cx| {
                    settings_dialogs::open_connections_dialog(this, window, cx);
                }))
                .into_any_element(),
            cx,
        ),
        setting_row(
            "Speed and queue",
            "Global bandwidth cap and maximum active downloads at once.",
            Some(SharedString::from(queue_summary)),
            Button::new("edit-speed-queue")
                .outline()
                .small()
                .label("Edit")
                .on_click(cx.listener(|this, _, window, cx| {
                    settings_dialogs::open_speed_queue_dialog(this, window, cx);
                }))
                .into_any_element(),
            cx,
        ),
        setting_row(
            "Default User-Agent",
            "HTTP User-Agent header sent when probing and fetching files.",
            Some(SharedString::from(ua_summary)),
            Button::new("edit-user-agent")
                .outline()
                .small()
                .label("Edit")
                .on_click(cx.listener(|this, _, window, cx| {
                    settings_dialogs::open_user_agent_dialog(this, window, cx);
                }))
                .into_any_element(),
            cx,
        ),
    ];

    section_block("settings-section-connections", "Connections", rows, cx)
}

fn render_proxy_section(settings: &Settings, cx: &Context<AppShell>) -> impl IntoElement {
    let proxy = &settings.proxy;
    let summary = match proxy.mode {
        ProxyMode::None => "Direct connection (no proxy)".to_string(),
        ProxyMode::Http => {
            let auth_tag = if proxy.auth.is_some() {
                " · Authenticated"
            } else {
                ""
            };
            format!("HTTP {}:{} {auth_tag}", proxy.host, proxy.port)
                .trim()
                .to_string()
        }
        ProxyMode::Socks5 => {
            let auth_tag = if proxy.auth.is_some() {
                " · Authenticated"
            } else {
                ""
            };
            format!("SOCKS5 {}:{} {auth_tag}", proxy.host, proxy.port)
                .trim()
                .to_string()
        }
    };

    let rows = vec![setting_row(
        "Proxy server",
        "Route all downloads through an HTTP or SOCKS5 proxy.",
        Some(SharedString::from(summary)),
        Button::new("edit-proxy")
            .outline()
            .small()
            .label("Edit")
            .on_click(cx.listener(|this, _, window, cx| {
                settings_dialogs::open_proxy_dialog(this, window, cx);
            }))
            .into_any_element(),
        cx,
    )];

    section_block("settings-section-proxy", "Proxy", rows, cx)
}

fn render_browser_section(shell: &AppShell, cx: &Context<AppShell>) -> impl IntoElement {
    let state = shell.bridge_state(cx);
    let endpoint = state.endpoint.clone();
    let connected = state.extension_connected;
    let pending = state.active_pairing().cloned();
    let (badge_text, badge_border, badge_fg, status_label) = if connected {
        (
            "Connected",
            cx.theme().success,
            cx.theme().success,
            format!(
                "Browser extension connected · Local daemon at {}",
                endpoint.base_url()
            ),
        )
    } else if pending.is_some() {
        (
            "Pending approval",
            cx.theme().warning,
            cx.theme().warning,
            format!(
                "Waiting for your approval · Local daemon at {}",
                endpoint.base_url()
            ),
        )
    } else {
        (
            "Not connected",
            cx.theme().border,
            cx.theme().muted_foreground,
            format!(
                "No browser extension connected · Click Connect in the extension popup ({})",
                endpoint.base_url()
            ),
        )
    };
    let host_detail = format!(
        "Native host ID: com.rustdownload.host · Config dir: {}",
        endpoint.config_dir.display()
    );

    let mut rows = Vec::with_capacity(3);
    if let Some(req) = pending {
        let formatted_code = format_pairing_code_display(&req.code);
        let detail = if req.origin.is_empty() {
            format!("{} · Code {}", req.client_name, formatted_code)
        } else {
            format!(
                "{} · Code {} · {}",
                req.client_name, formatted_code, req.origin
            )
        };
        let approve_id = req.request_id.clone();
        let deny_id = req.request_id.clone();
        rows.push(
            h_flex()
                .id("settings-pending-pairing")
                .test_support()
                .w_full()
                .items_center()
                .justify_between()
                .gap_4()
                .px_4()
                .py_3()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child("Pending pairing request"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(
                                "Confirm the 6-digit code matches your browser extension popup.",
                            ),
                        )
                        .child(
                            div()
                                .pt_0p5()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .font_features(tabular_nums())
                                .text_color(cx.theme().primary)
                                .truncate()
                                .child(detail),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("settings-pairing-deny")
                                .outline()
                                .small()
                                .label("Deny")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.deny_pairing(deny_id.clone(), cx);
                                })),
                        )
                        .child(
                            Button::new("settings-pairing-approve")
                                .primary()
                                .small()
                                .label("Approve")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.approve_pairing(approve_id.clone(), cx);
                                })),
                        ),
                )
                .into_any_element(),
        );
    }

    rows.push(setting_row(
        "Browser extension",
        "Intercept browser downloads through the Firefox and Chromium companion extension.",
        Some(SharedString::from(status_label)),
        div()
            .id("browser-pairing-badge")
            .test_support()
            .px_2p5()
            .py_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(badge_border)
            .text_xs()
            .text_color(badge_fg)
            .child(badge_text)
            .into_any_element(),
        cx,
    ));

    rows.push(setting_row(
        "Pairing token and daemon identity",
        "Copy the extension token for manual setup, or reset pairing to rotate the token and disconnect browsers.",
        Some(SharedString::from(host_detail)),
        h_flex()
            .items_center()
            .gap_2()
            .child(
                Button::new("settings-copy-ext-token")
                    .outline()
                    .small()
                    .icon(Icon::new(LucideIcon::Copy).xsmall())
                    .label("Copy token")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.copy_extension_token(cx);
                    })),
            )
            .child(
                Button::new("settings-reset-pairing")
                    .outline()
                    .small()
                    .label("Reset pairing")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reset_extension_pairing(cx);
                    })),
            )
            .into_any_element(),
        cx,
    ));

    section_block("settings-section-browser", "Browser", rows, cx)
}

fn render_notifications_section(settings: &Settings, cx: &Context<AppShell>) -> impl IntoElement {
    let show_progress = settings.general.show_progress_window;
    let show_complete = settings.general.show_completion_dialog;
    let check_updates = settings.general.check_updates_on_startup;

    let rows = vec![
        setting_row(
            "Show progress window on start",
            "Open the compact progress window automatically when a download begins.",
            None,
            on_off_toggle(
                "toggle-show-progress",
                show_progress,
                |this, next, cx| {
                    this.mutate_and_save_settings(|s| s.general.show_progress_window = next, cx);
                },
                cx,
            ),
            cx,
        ),
        setting_row(
            "Show completion dialog",
            "Notify when a download finishes with quick open actions.",
            None,
            on_off_toggle(
                "toggle-show-completion",
                show_complete,
                |this, next, cx| {
                    this.mutate_and_save_settings(|s| s.general.show_completion_dialog = next, cx);
                },
                cx,
            ),
            cx,
        ),
        setting_row(
            "Check for updates on startup",
            "Check GitHub releases in the background when the app opens.",
            None,
            on_off_toggle(
                "toggle-check-updates",
                check_updates,
                |this, next, cx| {
                    this.mutate_and_save_settings(
                        |s| s.general.check_updates_on_startup = next,
                        cx,
                    );
                },
                cx,
            ),
            cx,
        ),
    ];

    section_block("settings-section-notifications", "Notifications", rows, cx)
}

fn render_about_section(shell: &AppShell, cx: &Context<AppShell>) -> impl IntoElement {
    let version = env!("CARGO_PKG_VERSION");
    let (daemon_addr, update_status) = {
        let state = shell.bridge_state(cx);
        (state.endpoint.base_url(), state.update_status.clone())
    };

    let header_row = h_flex()
        .w_full()
        .items_center()
        .gap_4()
        .px_4()
        .py_4()
        .child(render_brand_mark(rems(3.5), cx))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child("rustdownload"),
                )
                .child(
                    div()
                        .text_xs()
                        .font_features(tabular_nums())
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("Version {version} · Daemon {daemon_addr}")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            "Multi-segment desktop download manager built in Rust with a local background daemon.",
                        ),
                ),
        )
        .into_any_element();

    let is_checking = matches!(update_status, UpdateCheckState::Checking);
    let (update_text, update_tone_color, release_link) = match &update_status {
        UpdateCheckState::Idle => (
            "Check GitHub Releases via the local daemon.".to_string(),
            cx.theme().muted_foreground,
            None,
        ),
        UpdateCheckState::Checking => (
            "Checking for updates...".to_string(),
            cx.theme().muted_foreground,
            None,
        ),
        UpdateCheckState::UpToDate { current_version } => (
            format!("Up to date (v{current_version})"),
            cx.theme().success,
            None,
        ),
        UpdateCheckState::Available {
            latest_version,
            release_url,
        } => (
            format!("Update available: v{latest_version}"),
            cx.theme().primary,
            Some(release_url.clone()),
        ),
        UpdateCheckState::Error(msg) => (msg.clone(), cx.theme().danger, None),
    };

    let updates_row = h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_4()
        .px_4()
        .py_3()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .child("Updates"),
                )
                .child(
                    div()
                        .id("about-update-status")
                        .text_xs()
                        .font_features(tabular_nums())
                        .text_color(update_tone_color)
                        .truncate()
                        .child(update_text),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .when_some(release_link, |row, href| {
                    row.child(
                        Button::new("about-download-update")
                            .primary()
                            .small()
                            .icon(Icon::new(LucideIcon::ExternalLink).xsmall())
                            .label("Download")
                            .on_click(move |_, _, cx| {
                                cx.open_url(&href);
                            }),
                    )
                })
                .child(
                    Button::new("about-check-updates")
                        .outline()
                        .small()
                        .disabled(is_checking)
                        .label(if is_checking {
                            "Checking..."
                        } else {
                            "Check Now"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.check_for_updates(cx);
                        })),
                ),
        )
        .into_any_element();

    let links_row = h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap_2()
        .px_4()
        .py_3()
        .children(ABOUT_LINKS.iter().map(|(label, url)| {
            let href = (*url).to_string();
            Button::new(SharedString::from(format!("about-link:{label}")))
                .outline()
                .xsmall()
                .icon(Icon::new(LucideIcon::ExternalLink).xsmall())
                .label(*label)
                .on_click(move |_, _, cx| {
                    cx.open_url(&href);
                })
        }))
        .into_any_element();

    section_block(
        "settings-section-about",
        "About",
        vec![header_row, updates_row, links_row],
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_scrollspy_tracks_all_six_sections_smoothly_to_about() {
        // Realistic section vertical tops for a 634px tall Settings viewport.
        let tops = [24.0_f32, 620.0, 880.0, 1020.0, 1210.0, 1450.0];
        let max_y = 1120.0_f32;
        let viewport_top = 0.0_f32;
        let viewport_height = 634.0_f32;

        assert_eq!(
            resolve_active_section(0.0, max_y, viewport_top, viewport_height, &tops),
            SettingsSection::General
        );
        assert_eq!(
            resolve_active_section(-480.0, max_y, viewport_top, viewport_height, &tops),
            SettingsSection::Connections
        );
        assert_eq!(
            resolve_active_section(-580.0, max_y, viewport_top, viewport_height, &tops),
            SettingsSection::Proxy
        );
        assert_eq!(
            resolve_active_section(-760.0, max_y, viewport_top, viewport_height, &tops),
            SettingsSection::Browser
        );
        assert_eq!(
            resolve_active_section(-860.0, max_y, viewport_top, viewport_height, &tops),
            SettingsSection::Notifications
        );
        assert_eq!(
            resolve_active_section(-1105.0, max_y, viewport_top, viewport_height, &tops),
            SettingsSection::About
        );
        assert_eq!(
            resolve_active_section(-1120.0, max_y, viewport_top, viewport_height, &tops),
            SettingsSection::About
        );

        // Sweeping monotonically from top to bottom visits every section in non-decreasing order.
        let mut prev_ix = 0usize;
        let mut visited = [false; 6];
        for step in 0..=28 {
            let offset_y = -(step as f32) * 40.0;
            let section =
                resolve_active_section(offset_y, max_y, viewport_top, viewport_height, &tops);
            assert!(section.index() >= prev_ix);
            visited[section.index()] = true;
            prev_ix = section.index();
        }
        assert!(visited.into_iter().all(|v| v));
        assert_eq!(prev_ix, SettingsSection::About.index());
    }
}
