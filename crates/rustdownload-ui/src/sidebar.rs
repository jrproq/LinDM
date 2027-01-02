use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::Button;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::{
    div, prelude::FluentBuilder as _, px, rems, Context, ElementId, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use rustdownload_client::{format_bytes, QueueCounts, QueueFilter};

use crate::bridge::{ConnectionState, FileTypeCounts, FileTypeFilter};
use crate::settings_dialogs;
use crate::theme::{active_nav_bg, muted_icon_color, tabular_nums};
use crate::AppShell;

fn queue_filter_label(filter: QueueFilter) -> &'static str {
    match filter {
        QueueFilter::All => "All",
        QueueFilter::Active => "Active",
        QueueFilter::Paused => "Paused",
        QueueFilter::Completed => "Completed",
        QueueFilter::Failed => "Failed",
    }
}

fn queue_filter_icon(filter: QueueFilter) -> LucideIcon {
    match filter {
        QueueFilter::All => LucideIcon::Layers,
        QueueFilter::Active => LucideIcon::Play,
        QueueFilter::Paused => LucideIcon::Pause,
        QueueFilter::Completed => LucideIcon::CircleCheck,
        QueueFilter::Failed => LucideIcon::CircleAlert,
    }
}

fn file_type_icon(filter: FileTypeFilter) -> LucideIcon {
    match filter {
        FileTypeFilter::Videos => LucideIcon::Film,
        FileTypeFilter::Music => LucideIcon::Music,
        FileTypeFilter::Archives => LucideIcon::Archive,
        FileTypeFilter::Programs => LucideIcon::Terminal,
        FileTypeFilter::Documents => LucideIcon::FileText,
        FileTypeFilter::Other => LucideIcon::File,
    }
}

pub fn render_sidebar(
    shell: &AppShell,
    queue_counts: QueueCounts,
    file_counts: FileTypeCounts,
    cx: &mut Context<AppShell>,
) -> impl IntoElement {
    let active_queue = shell.queue_filter;
    let active_file_type = shell.file_type_filter;
    let state = shell.bridge_state(cx);
    let connection_label = state.connection.short_label();
    let dot_color = match state.connection {
        ConnectionState::Connected => cx.theme().success,
        ConnectionState::Connecting => cx.theme().warning,
        ConnectionState::Offline(_) => cx.theme().danger,
    };
    let (active_count, queued_count) = state.downloading_and_queued_counts();
    let queue_summary = format!("{active_count} active · {queued_count} queued");

    let limit_kbps = state
        .settings
        .as_ref()
        .map(|s| s.general.bandwidth_limit_kbps)
        .unwrap_or(0);
    let limit_label = if limit_kbps == 0 {
        "Limit: Off".to_string()
    } else {
        format!("Limit: {}/s", format_bytes(limit_kbps.saturating_mul(1024)))
    };

    v_flex()
        .w(rems(15.25))
        .h_full()
        .flex_shrink_0()
        .bg(cx.theme().sidebar)
        .border_r_1()
        .border_color(cx.theme().sidebar_border)
        // Pure navigation rail: Queue + File Types
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .px_2p5()
                .pt_3()
                .pb_2()
                .gap_4()
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(section_heading("QUEUE", cx))
                        .children(QueueFilter::ALL.into_iter().map(|filter| {
                            let selected = active_queue == filter;
                            let count = queue_counts.for_filter(filter);
                            nav_row(
                                SharedString::from(format!(
                                    "queue-filter:{}",
                                    queue_filter_label(filter)
                                )),
                                queue_filter_icon(filter),
                                queue_filter_label(filter),
                                count,
                                selected,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.select_queue_filter(filter, cx);
                                },
                            ))
                        })),
                )
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(section_heading("FILE TYPES", cx))
                        .children(FileTypeFilter::ALL.into_iter().map(|filter| {
                            let selected = active_file_type == Some(filter);
                            let count = file_counts.for_filter(filter);
                            nav_row(
                                SharedString::from(format!("file-type:{}", filter.label())),
                                file_type_icon(filter),
                                filter.label(),
                                count,
                                selected,
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.toggle_file_type_filter(filter, cx);
                                },
                            ))
                        })),
                ),
        )
        // Compact utility footer: daemon status, active/queued summary, clickable speed-limit chip
        .child(
            v_flex()
                .px_3()
                .pt_2p5()
                .pb_5()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().sidebar_border)
                .child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .size(px(6.5))
                                        .rounded_full()
                                        .bg(dot_color),
                                )
                                .child(
                                    div()
                                        .id("sidebar-daemon-status")
                                        .test_support()
                                        .min_w_0()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().foreground)
                                        .truncate()
                                        .child(connection_label),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_features(tabular_nums())
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(queue_summary),
                        ),
                )
                .child(
                    Button::new("sidebar-speed-limit")
                        .outline()
                        .xsmall()
                        .w_full()
                        .icon(
                            Icon::new(LucideIcon::SlidersHorizontal)
                                .xsmall()
                                .text_color(if limit_kbps > 0 {
                                    cx.theme().primary
                                } else {
                                    muted_icon_color(cx)
                                }),
                        )
                        .label(limit_label)
                        .tooltip("Configure global speed limit and queue")
                        .on_click(cx.listener(|this, _, window, cx| {
                            settings_dialogs::open_speed_queue_dialog(this, window, cx);
                        })),
                ),
        )
}

fn section_heading(title: &'static str, cx: &Context<AppShell>) -> impl IntoElement {
    div()
        .px_2p5()
        .pb_1()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(title)
}

fn nav_row(
    id: impl Into<ElementId>,
    icon: LucideIcon,
    label: &'static str,
    count: usize,
    selected: bool,
    cx: &Context<AppShell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let icon_color = if selected {
        cx.theme().primary
    } else {
        muted_icon_color(cx)
    };
    let text_color = if selected {
        cx.theme().foreground
    } else {
        cx.theme().muted_foreground
    };
    let selected_bg = active_nav_bg(cx);
    let hover_bg = if selected {
        selected_bg
    } else {
        cx.theme().sidebar_accent
    };
    let fg = cx.theme().foreground;

    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .h(rems(2.05))
        .px_2p5()
        .rounded(cx.theme().radius)
        .when(selected, |row| row.bg(selected_bg))
        .hover(move |style| style.bg(hover_bg).text_color(fg))
        .child(
            h_flex()
                .items_center()
                .gap_2p5()
                .min_w_0()
                .child(Icon::new(icon).small().text_color(icon_color))
                .child(
                    div()
                        .text_sm()
                        .truncate()
                        .font_weight(if selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(text_color)
                        .child(label),
                ),
        )
        .child(
            div()
                .text_xs()
                .font_features(tabular_nums())
                .text_color(if selected {
                    cx.theme().foreground
                } else {
                    cx.theme().muted_foreground
                })
                .child(count.to_string()),
        )
}
