use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::{
    h_flex, ActiveTheme as _, Icon, IconName as KitIcon, Sizable as _, TitleBar,
};
use gpui_kit::{
    div, prelude::FluentBuilder as _, px, rems, AnyElement, App, Context, Entity, Focusable as _,
    FontWeight, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Rems, Role,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, WindowControlArea,
};
use rustdownload_client::format_bytes;

use crate::theme::tabular_nums;
use crate::AppShell;

#[cfg(has_brand_icon)]
const BRAND_ICON_PNG: &[u8] = include_bytes!("../assets/icons/rustdownload-256.png");

#[cfg(has_brand_icon)]
fn brand_icon_image() -> std::sync::Arc<gpui_kit::Image> {
    use std::sync::{Arc, LazyLock};
    static IMAGE: LazyLock<Arc<gpui_kit::Image>> = LazyLock::new(|| {
        Arc::new(gpui_kit::Image::from_bytes(
            gpui_kit::ImageFormat::Png,
            BRAND_ICON_PNG.to_vec(),
        ))
    });
    Arc::clone(&IMAGE)
}

/// Renders the `rustdownload` brand mark from the embedded Lanczos PNG when generated,
/// falling back cleanly to a vector emblem when the master asset is absent.
pub fn render_brand_mark(size_rems: Rems, cx: &App) -> AnyElement {
    #[cfg(has_brand_icon)]
    {
        use gpui_kit::StyledImage as _;
        gpui_kit::img(brand_icon_image())
            .size(size_rems)
            .rounded(cx.theme().radius)
            .object_fit(gpui_kit::ObjectFit::Contain)
            .into_any_element()
    }
    #[cfg(not(has_brand_icon))]
    {
        div()
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .size(size_rems)
            .rounded(cx.theme().radius)
            .bg(cx.theme().primary)
            .text_color(cx.theme().primary_foreground)
            .child(Icon::new(LucideIcon::Download).xsmall())
            .into_any_element()
    }
}

#[derive(Clone, Copy)]
enum WindowAction {
    Minimize,
    MaximizeOrRestore,
    Close,
}

fn render_window_button(
    id: &'static str,
    label: &'static str,
    icon: KitIcon,
    action: WindowAction,
    cx: &App,
) -> impl IntoElement {
    let is_close = matches!(action, WindowAction::Close);
    let hover_bg = if is_close {
        cx.theme().danger
    } else {
        cx.theme().secondary_hover
    };
    let hover_fg = if is_close {
        cx.theme().danger_foreground
    } else {
        cx.theme().foreground
    };
    let active_bg = if is_close {
        cx.theme().danger_active
    } else {
        cx.theme().secondary_active
    };
    let control_area = match action {
        WindowAction::Minimize => WindowControlArea::Min,
        WindowAction::MaximizeOrRestore => WindowControlArea::Max,
        WindowAction::Close => WindowControlArea::Close,
    };

    div()
        .id(id)
        .test_support()
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .items_center()
        .justify_center()
        .w(rems(2.6))
        .h_full()
        .flex_shrink_0()
        .text_color(cx.theme().muted_foreground)
        .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
        .active(move |style| style.bg(active_bg).text_color(hover_fg))
        .when(cfg!(target_os = "windows"), |el| {
            el.window_control_area(control_area)
                .on_mouse_down(MouseButton::Left, |_, window, _| {
                    window.prevent_default();
                })
        })
        .when(!cfg!(target_os = "windows"), |el| {
            el.on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                match action {
                    WindowAction::Minimize => window.minimize_window(),
                    WindowAction::MaximizeOrRestore => window.zoom_window(),
                    WindowAction::Close => window.remove_window(),
                }
            })
        })
        .child(Icon::new(icon).small())
}

pub fn render_window_controls(allow_maximize: bool, window: &Window, cx: &App) -> impl IntoElement {
    let is_maximized = window.is_maximized();
    h_flex()
        .h_full()
        .items_center()
        .flex_shrink_0()
        .child(render_window_button(
            "win-btn-minimize",
            "Minimize",
            KitIcon::WindowMinimize,
            WindowAction::Minimize,
            cx,
        ))
        .when(allow_maximize, |row| {
            row.child(render_window_button(
                "win-btn-maximize",
                if is_maximized { "Restore" } else { "Maximize" },
                if is_maximized {
                    KitIcon::WindowRestore
                } else {
                    KitIcon::WindowMaximize
                },
                WindowAction::MaximizeOrRestore,
                cx,
            ))
        })
        .child(render_window_button(
            "win-btn-close",
            "Close",
            KitIcon::WindowClose,
            WindowAction::Close,
            cx,
        ))
}

pub fn render_titlebar(
    search_input: &Entity<InputState>,
    search_empty: bool,
    aggregate_speed_bps: u64,
    settings_open: bool,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) -> impl IntoElement {
    let speed_label = if aggregate_speed_bps == 0 {
        "0 B/s".to_string()
    } else {
        format!("{}/s", format_bytes(aggregate_speed_bps))
    };

    let speed_color = if aggregate_speed_bps > 0 {
        cx.theme().foreground
    } else {
        cx.theme().muted_foreground
    };

    let shortcut_hint = if cfg!(target_os = "macos") {
        "Cmd+F"
    } else {
        "Ctrl+F"
    };
    let search_state = search_input.read(cx);
    let search_focused = search_state.focus_handle(cx).is_focused(window);
    let show_shortcut_hint = search_empty && search_state.value().is_empty() && !search_focused;
    let hint_radius = (cx.theme().radius - px(3.0)).max(px(2.0));

    TitleBar::new()
        .window_controls(false)
        .h(rems(2.85))
        .px_0()
        .bg(cx.theme().title_bar)
        .border_color(cx.theme().title_bar_border)
        .child(
            h_flex()
                .w_full()
                .h_full()
                .items_center()
                .gap_3()
                // Left: symmetric equal-flex slot for back button (Settings) or brand wordmark
                .child(
                    h_flex()
                        .flex_1()
                        .flex_basis(px(0.))
                        .min_w_0()
                        .h_full()
                        .items_center()
                        .child(if settings_open {
                            h_flex()
                                .items_center()
                                .gap_2()
                                .pl_3()
                                .flex_shrink_0()
                                .child(
                                    Button::new("titlebar-back")
                                        .ghost()
                                        .small()
                                        .icon(Icon::new(LucideIcon::ArrowLeft).small())
                                        .label("rustdownload")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.close_settings(cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("· Settings"),
                                )
                                .into_any_element()
                        } else {
                            div()
                                .id("titlebar-brand")
                                .test_support()
                                .min_w_0()
                                .pl_3()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .child("rustdownload")
                                .into_any_element()
                        }),
                )
                // Center: mathematically centered search input in Downloads mode
                .when(!settings_open, |bar| {
                    bar.child(
                        div()
                            .id("titlebar-search")
                            .test_support()
                            .flex_1()
                            .flex_basis(px(0.))
                            .max_w(rems(24.0))
                            .min_w(rems(10.0))
                            .child(
                                Input::new(search_input)
                                    .small()
                                    .cleanable(true)
                                    .aria_label("Search downloads")
                                    .prefix(
                                        Icon::new(LucideIcon::Search)
                                            .xsmall()
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .when(show_shortcut_hint, |input| {
                                        input.suffix(
                                            div()
                                                .id("titlebar-search-hint")
                                                .test_support()
                                                .flex_shrink_0()
                                                .child(
                                                    Kbd::label(shortcut_hint)
                                                        .bg(cx.theme().muted.opacity(0.65))
                                                        .text_color(
                                                            cx.theme()
                                                                .muted_foreground
                                                                .opacity(0.85),
                                                        )
                                                        .text_size(rems(0.6875))
                                                        .px(rems(0.32))
                                                        .py(rems(0.125))
                                                        .min_w_0()
                                                        .rounded(hint_radius)
                                                        .whitespace_nowrap(),
                                                ),
                                        )
                                    }),
                            ),
                    )
                })
                // Right: symmetric equal-flex slot for live speed, settings, and OS window controls
                // Keep automatic min-content width so non-shrinkable controls never overlap search on narrow windows.
                .child(
                    h_flex()
                        .flex_1()
                        .flex_basis(px(0.))
                        .h_full()
                        .items_center()
                        .justify_end()
                        .child(
                            h_flex()
                                .id("titlebar-right-controls")
                                .test_support()
                                .h_full()
                                .items_center()
                                .gap_2()
                                .flex_shrink_0()
                                .when(!settings_open, |right| {
                                    right
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1()
                                                .px_1p5()
                                                .child(
                                                    Icon::new(LucideIcon::ArrowDown)
                                                        .xsmall()
                                                        .text_color(if aggregate_speed_bps > 0 {
                                                            cx.theme().primary
                                                        } else {
                                                            cx.theme().muted_foreground
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .font_features(tabular_nums())
                                                        .text_color(speed_color)
                                                        .child(speed_label),
                                                ),
                                        )
                                        .child(
                                            Button::new("titlebar-settings")
                                                .ghost()
                                                .small()
                                                .icon(Icon::new(LucideIcon::Settings).small())
                                                .tooltip(if cfg!(target_os = "macos") {
                                                    "Settings (Cmd+P)"
                                                } else {
                                                    "Settings (Ctrl+P)"
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.open_settings(cx);
                                                })),
                                        )
                                })
                                .child(
                                    div()
                                        .h_full()
                                        .pl_1()
                                        .child(render_window_controls(true, window, cx)),
                                ),
                        ),
                ),
        )
}
