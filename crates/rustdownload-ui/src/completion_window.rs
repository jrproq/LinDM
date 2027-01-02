use std::path::PathBuf;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::{
    div, prelude::FluentBuilder as _, px, rems, Context, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, Styled as _,
    WeakEntity, Window, WindowControlArea,
};
use rustdownload_client::format_bytes;
use rustdownload_core::DownloadItem;

use crate::bridge::{open_destination_folder, open_downloaded_file};
use crate::notifications::resolved_folder_display;
use crate::theme::tabular_nums;
use crate::titlebar::render_window_controls;
use crate::{AppCore, EscapeAction, ZoomIn, ZoomOut, ZoomReset};

pub struct CompletionWindowView {
    focus_handle: FocusHandle,
    core: WeakEntity<AppCore>,
    filename: String,
    size_label: String,
    folder_display: String,
    dest_path: PathBuf,
    error_notice: Option<String>,
    should_move: bool,
}

impl CompletionWindowView {
    pub fn new(
        item: DownloadItem,
        core: WeakEntity<AppCore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        let total = item.total_bytes.unwrap_or(item.downloaded_bytes);
        let size_label = format_bytes(total);
        let folder_display = resolved_folder_display(&item.dest_path);
        let title = format!("Download Complete - {}", item.filename);
        window.set_window_title(&title);

        Self {
            focus_handle,
            core,
            filename: item.filename,
            size_label,
            folder_display,
            dest_path: item.dest_path,
            error_notice: None,
            should_move: false,
        }
    }

    fn render_custom_titlebar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Text-only non-maximizable titlebar: drag region + Minimize and Close only.
        h_flex()
            .id("completion-titlebar")
            .h(rems(2.5))
            .flex_shrink_0()
            .w_full()
            .items_center()
            .justify_between()
            .pl_3()
            .pr_0()
            .bg(cx.theme().title_bar)
            .border_b_1()
            .border_color(cx.theme().title_bar_border)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, _| {
                    this.should_move = !window.default_prevented();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.should_move = false;
                }),
            )
            .on_mouse_move(
                cx.listener(|this, ev: &gpui_kit::MouseMoveEvent, window, _| {
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.should_move = false;
                        return;
                    }
                    if this.should_move {
                        this.should_move = false;
                        window.start_window_move();
                    }
                }),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child("Download Complete"),
                    ),
            )
            .child(render_window_controls(false, window, cx))
    }
}

impl Focusable for CompletionWindowView {
    fn focus_handle(&self, _cx: &gpui_kit::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CompletionWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let subtitle = format!("Finished · {}", self.size_label);

        v_flex()
            .key_context("RustdownloadApp")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &EscapeAction, window, _| {
                window.remove_window();
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| {
                let _ = this.core.update(cx, |core, cx| core.zoom_step(true, cx));
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| {
                let _ = this.core.update(cx, |core, cx| core.zoom_step(false, cx));
            }))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| {
                let _ = this.core.update(cx, |core, cx| core.zoom_reset(cx));
            }))
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_custom_titlebar(window, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px_5()
                    .py_4()
                    .gap_3()
                    .justify_center()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .size(rems(2.25))
                                    .rounded(cx.theme().radius)
                                    .bg(cx.theme().colors.list)
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .child(
                                        Icon::new(LucideIcon::CircleCheck)
                                            .small()
                                            .text_color(cx.theme().success),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .id("cw-filename")
                                            .w_full()
                                            .truncate()
                                            .text_base()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(self.filename.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_features(tabular_nums())
                                            .text_color(cx.theme().muted_foreground)
                                            .child(subtitle),
                                    ),
                            ),
                    )
                    .child(div().w_full().h(px(1.0)).bg(cx.theme().border))
                    .child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Saved to"),
                            )
                            .child(
                                div()
                                    .id("cw-folder-path")
                                    .w_full()
                                    .truncate()
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .child(self.folder_display.clone()),
                            ),
                    )
                    .when_some(self.error_notice.clone(), |col, err| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().danger)
                                .truncate()
                                .child(err),
                        )
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_5()
                    .py_3()
                    .bg(cx.theme().title_bar)
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("cw-close")
                            .ghost()
                            .small()
                            .label("Close")
                            .on_click(|_, window, _| {
                                window.remove_window();
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("cw-open-folder")
                                    .outline()
                                    .small()
                                    .icon(Icon::new(LucideIcon::FolderOpen).xsmall())
                                    .label("Open Folder")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        match open_destination_folder(&this.dest_path) {
                                            Ok(()) => window.remove_window(),
                                            Err(err) => {
                                                this.error_notice = Some(err);
                                                cx.notify();
                                            }
                                        }
                                    })),
                            )
                            .child(
                                Button::new("cw-open-file")
                                    .primary()
                                    .small()
                                    .icon(Icon::new(LucideIcon::ExternalLink).xsmall())
                                    .label("Open File")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        match open_downloaded_file(&this.dest_path) {
                                            Ok(()) => window.remove_window(),
                                            Err(err) => {
                                                this.error_notice = Some(err);
                                                cx.notify();
                                            }
                                        }
                                    })),
                            ),
                    ),
            )
    }
}
