use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::{
    div, prelude::FluentBuilder as _, px, relative, rems, AnyElement, AppContext as _,
    ClipboardItem, Context, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Render, Styled as _, WeakEntity, Window,
    WindowControlArea,
};
use rustdownload_client::{
    format_bytes, format_eta_verbose, format_progress_window_title, format_remaining_time,
    format_speed, is_pausable_status, is_resumable_status, progress_window_determinate_fraction,
    segment_bar_slices, segment_fraction, DownloadView,
};
use rustdownload_core::{
    DownloadOptions, PersistedStatus, ProxyMode, ProxySettings, SegmentSnapshot, MAX_CONNECTIONS,
    MIN_CONNECTIONS,
};

use crate::theme::tabular_nums;
use crate::titlebar::render_window_controls;
use crate::{AppCore, ZoomIn, ZoomOut, ZoomReset};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressTab {
    Download,
    Options,
    Connections,
}

impl ProgressTab {
    const fn index(self) -> usize {
        match self {
            Self::Download => 0,
            Self::Options => 1,
            Self::Connections => 2,
        }
    }

    const fn from_index(ix: usize) -> Self {
        match ix {
            0 => Self::Download,
            1 => Self::Options,
            _ => Self::Connections,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyOverrideChoice {
    UseGlobal,
    Direct,
    Http,
    Socks5,
}

impl ProxyOverrideChoice {
    fn from_option(proxy: Option<&ProxySettings>) -> Self {
        match proxy {
            None => Self::UseGlobal,
            Some(p) => match p.mode {
                ProxyMode::None => Self::Direct,
                ProxyMode::Http => Self::Http,
                ProxyMode::Socks5 => Self::Socks5,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentSummary {
    pub total: usize,
    pub active: usize,
    pub completed: usize,
}

/// Computes honest segment counts directly from real `SegmentSnapshot` data.
pub fn summarize_segments(segments: &[SegmentSnapshot], status: PersistedStatus) -> SegmentSummary {
    let total = segments.len();
    let completed = segments.iter().filter(|s| s.completed).count();
    let active = if status == PersistedStatus::Downloading {
        segments.iter().filter(|s| !s.completed).count()
    } else {
        0
    };
    SegmentSummary {
        total,
        active,
        completed,
    }
}

/// Plain status label for the Progress Window badge without repeating the percentage.
pub fn format_progress_status_badge(view: &DownloadView) -> &'static str {
    if view.verifying {
        return "Verifying";
    }
    match view.item.status {
        PersistedStatus::Downloading => "Downloading",
        PersistedStatus::Paused => "Paused",
        PersistedStatus::Queued => "Queued",
        PersistedStatus::Completed => "Completed",
        PersistedStatus::Failed => "Failed",
    }
}

/// Concise remaining-time formatting for the 4-column metric cell (never repeats "remaining").
pub fn format_concise_remaining(view: &DownloadView) -> String {
    if view.item.status != PersistedStatus::Downloading || view.verifying {
        return "-".to_string();
    }
    let clock = format_remaining_time(view);
    if !clock.is_empty() {
        return format_eta_verbose(view.eta_seconds);
    }
    "-".to_string()
}

pub struct ProgressWindowView {
    focus_handle: FocusHandle,
    download_id: String,
    view: DownloadView,
    default_max_connections: u8,
    active_tab: ProgressTab,
    last_title: String,
    should_move: bool,
    core: WeakEntity<AppCore>,

    // Options tab controls
    speed_limit_input: Entity<InputState>,
    proxy_choice: ProxyOverrideChoice,
    proxy_host_input: Entity<InputState>,
    proxy_port_input: Entity<InputState>,
    options_feedback: Option<(String, bool)>,

    // Connections tab controls
    connections_input: Entity<InputState>,
    connections_feedback: Option<(String, bool)>,
}

impl ProgressWindowView {
    pub fn new(
        view: DownloadView,
        default_max_connections: u8,
        core: WeakEntity<AppCore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let initial_title = format_progress_window_title(&view);
        window.set_window_title(&initial_title);

        let opts = &view.item.options;
        let speed_limit_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("0 (unlimited)");
            if let Some(kbps) = opts.bandwidth_limit_kbps {
                s.set_value(kbps.to_string(), window, cx);
            }
            s
        });
        let proxy_choice = ProxyOverrideChoice::from_option(opts.proxy.as_ref());
        let proxy_host_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("127.0.0.1");
            if let Some(p) = &opts.proxy {
                s.set_value(p.host.clone(), window, cx);
            }
            s
        });
        let proxy_port_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("8080");
            if let Some(p) = &opts.proxy {
                if p.port > 0 {
                    s.set_value(p.port.to_string(), window, cx);
                }
            }
            s
        });
        let connections_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(format!("Default ({default_max_connections})"));
            if let Some(conns) = opts.max_connections {
                s.set_value(conns.to_string(), window, cx);
            }
            s
        });

        Self {
            focus_handle,
            download_id: view.item.id.clone(),
            view,
            default_max_connections,
            active_tab: ProgressTab::Download,
            last_title: initial_title,
            should_move: false,
            core,
            speed_limit_input,
            proxy_choice,
            proxy_host_input,
            proxy_port_input,
            options_feedback: None,
            connections_input,
            connections_feedback: None,
        }
    }

    pub fn update_snapshot(
        &mut self,
        view: &DownloadView,
        default_max_connections: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view == *view && self.default_max_connections == default_max_connections {
            return;
        }
        self.view.clone_from(view);
        self.default_max_connections = default_max_connections;
        let next_title = format_progress_window_title(&self.view);
        if self.last_title != next_title {
            self.last_title = next_title.clone();
            window.set_window_title(&next_title);
        }
        cx.notify();
    }

    fn apply_options(&mut self, cx: &mut Context<Self>) {
        let raw_speed = self.speed_limit_input.read(cx).value().trim().to_string();
        let bandwidth_limit_kbps = if raw_speed.is_empty() {
            None
        } else {
            match raw_speed.parse::<u64>() {
                Ok(0) => None,
                Ok(v) => Some(v),
                Err(_) => {
                    self.options_feedback = Some((
                        "Speed limit must be a non-negative number in KB/s.".to_string(),
                        true,
                    ));
                    cx.notify();
                    return;
                }
            }
        };

        let proxy = match self.proxy_choice {
            ProxyOverrideChoice::UseGlobal => None,
            ProxyOverrideChoice::Direct => Some(ProxySettings::default()),
            ProxyOverrideChoice::Http | ProxyOverrideChoice::Socks5 => {
                let host = self.proxy_host_input.read(cx).value().trim().to_string();
                let raw_port = self.proxy_port_input.read(cx).value().trim().to_string();
                let Ok(port) = raw_port.parse::<u16>() else {
                    self.options_feedback =
                        Some(("Proxy port must be between 1 and 65535.".to_string(), true));
                    cx.notify();
                    return;
                };
                let mode = match self.proxy_choice {
                    ProxyOverrideChoice::Http => ProxyMode::Http,
                    ProxyOverrideChoice::Socks5 => ProxyMode::Socks5,
                    _ => ProxyMode::None,
                };
                let settings = ProxySettings {
                    mode,
                    host,
                    port,
                    auth: None,
                };
                if let Err(err) = settings.validate() {
                    self.options_feedback = Some((err.to_string(), true));
                    cx.notify();
                    return;
                }
                Some(settings)
            }
        };

        let next_opts = DownloadOptions {
            bandwidth_limit_kbps,
            proxy,
            ..self.view.item.options.clone()
        }
        .normalized();
        if let Err(err) = next_opts.validate() {
            self.options_feedback = Some((err.to_string(), true));
            cx.notify();
            return;
        }

        let id = self.download_id.clone();
        let _ = self.core.update(cx, |core, cx| {
            core.update_download_options(id, next_opts, cx);
        });
        self.options_feedback = Some(("Options applied.".to_string(), false));
        cx.notify();
    }

    fn apply_connections(&mut self, cx: &mut Context<Self>) {
        let raw = self.connections_input.read(cx).value().trim().to_string();
        let max_connections = if raw.is_empty() {
            None
        } else {
            let Ok(parsed) = raw.parse::<u8>() else {
                self.connections_feedback = Some((
                    format!(
                        "Connections must be a number between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}."
                    ),
                    true,
                ));
                cx.notify();
                return;
            };
            if !(MIN_CONNECTIONS..=MAX_CONNECTIONS).contains(&parsed) {
                self.connections_feedback = Some((
                    format!("Connections must be between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}."),
                    true,
                ));
                cx.notify();
                return;
            }
            Some(parsed)
        };

        let next_opts = DownloadOptions {
            max_connections,
            ..self.view.item.options.clone()
        }
        .normalized();

        let id = self.download_id.clone();
        let _ = self.core.update(cx, |core, cx| {
            core.update_download_options(id, next_opts, cx);
        });
        self.connections_feedback = Some(("Connection limit updated.".to_string(), false));
        cx.notify();
    }

    fn render_custom_titlebar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Dedicated non-maximizable titlebar: drag region + Minimize and Close only.
        h_flex()
            .id("progress-titlebar")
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
                            .font_features(tabular_nums())
                            .text_color(cx.theme().foreground)
                            .child(self.last_title.clone()),
                    ),
            )
            .child(render_window_controls(false, window, cx))
    }

    fn render_download_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = &self.view;
        let status = view.item.status;
        let status_label = format_progress_status_badge(view);
        let status_color = match status {
            PersistedStatus::Downloading => cx.theme().primary,
            PersistedStatus::Completed => cx.theme().success,
            PersistedStatus::Failed => cx.theme().danger,
            PersistedStatus::Paused | PersistedStatus::Queued => cx.theme().muted_foreground,
        };

        let speed_text = if status == PersistedStatus::Downloading && !view.verifying {
            format_speed(view.speed_bps)
        } else {
            "-".to_string()
        };
        let remaining_text = format_concise_remaining(view);
        let resumable_text = if view.item.resumable { "Yes" } else { "No" };
        let configured_conns = view
            .item
            .options
            .max_connections
            .unwrap_or(self.default_max_connections);
        let active_conns = view.active_connections();
        let connections_text = format!("{active_conns} / {configured_conns}");

        let determinate = progress_window_determinate_fraction(view);
        let pct_label = match determinate {
            Some(f) => format!("{:.1}%", (f * 100.0).clamp(0.0, 100.0)),
            None if status == PersistedStatus::Completed => "100%".to_string(),
            None if view.verifying => "Verifying".to_string(),
            None => "-".to_string(),
        };
        let bytes_label = match view.item.total_bytes {
            Some(total) if total > 0 => format!(
                "{} of {}",
                format_bytes(view.item.downloaded_bytes),
                format_bytes(total)
            ),
            _ => format_bytes(view.item.downloaded_bytes),
        };
        let overall_fill_frac = determinate
            .unwrap_or(if status == PersistedStatus::Completed {
                1.0
            } else {
                0.0
            })
            .clamp(0.0, 1.0) as f32;

        let slices = segment_bar_slices(&view.item.segments, view.item.total_bytes);
        let summary = summarize_segments(&view.item.segments, status);
        let segments_left_label = if summary.total > 0 {
            format!("Segments: {}", summary.total)
        } else if status == PersistedStatus::Completed {
            "Segments: 1".to_string()
        } else {
            "Segments: 1 (single stream)".to_string()
        };
        let segments_right_label = if summary.total > 0 {
            format!(
                "{} active · {}/{} done",
                summary.active, summary.completed, summary.total
            )
        } else if status == PersistedStatus::Completed {
            "1/1 done".to_string()
        } else {
            "Pending".to_string()
        };

        let url_for_copy = view.item.url.clone();
        let url_tooltip = view.item.url.clone();

        v_flex()
            .w_full()
            .px_5()
            .py_3p5()
            .gap_3()
            // Filename + status + single-line URL with Copy button
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(view.item.filename.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .bg(cx.theme().colors.list)
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(status_color)
                                    .child(status_label),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("progress-url-line")
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(view.item.url.clone()),
                            )
                            .child(
                                Button::new("progress-copy-url")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::Copy).xsmall())
                                    .label("Copy")
                                    .tooltip(url_tooltip)
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            url_for_copy.clone(),
                                        ));
                                    }),
                            ),
                    ),
            )
            // Subtle 1px hairline
            .child(div().w_full().h(px(1.0)).bg(cx.theme().border))
            // 4-column tabular metrics row
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .justify_between()
                    .gap_4()
                    .child(progress_metric("Speed", speed_text, cx))
                    .child(progress_metric("Remaining", remaining_text, cx))
                    .child(progress_metric("Resumable", resumable_text.to_string(), cx))
                    .child(progress_metric("Connections", connections_text, cx)),
            )
            // Subtle 1px hairline
            .child(div().w_full().h(px(1.0)).bg(cx.theme().border))
            // Thicker rounded overall progress bar
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_features(tabular_nums())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(bytes_label),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .font_features(tabular_nums())
                                    .text_color(cx.theme().foreground)
                                    .child(pct_label),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(11.0))
                            .rounded_full()
                            .overflow_hidden()
                            .bg(cx.theme().muted)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(overall_fill_frac))
                                    .rounded_full()
                                    .bg(status_color),
                            ),
                    ),
            )
            // Unified Segments bar directly underneath
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .font_features(tabular_nums())
                                    .text_color(cx.theme().foreground)
                                    .child(segments_left_label),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_features(tabular_nums())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(segments_right_label),
                            ),
                    )
                    .child(render_unified_segments_bar(
                        &slices,
                        overall_fill_frac,
                        status == PersistedStatus::Completed,
                        cx,
                    )),
            )
            .when_some(view.item.last_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .truncate()
                        .child(err),
                )
            })
            .into_any_element()
    }

    fn render_options_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let dest_display = self.view.item.dest_path.display().to_string();
        let dest_for_open = self.view.item.dest_path.clone();
        let choice = self.proxy_choice;

        let proxy_btn = |id: &'static str, label: &'static str, target: ProxyOverrideChoice| {
            Button::new(id)
                .outline()
                .xsmall()
                .label(label)
                .when(choice == target, |b| b.border_color(cx.theme().primary))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.proxy_choice = target;
                    cx.notify();
                }))
        };

        v_flex()
            .w_full()
            .px_5()
            .py_3p5()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child("Speed limit for this download (KB/s, 0 = unlimited)"),
                    )
                    .child(
                        Input::new(&self.speed_limit_input)
                            .small()
                            .w(rems(14.0))
                            .aria_label("Per-download speed limit"),
                    ),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child("Proxy override"),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(proxy_btn(
                                "pw-proxy-global",
                                "Use global",
                                ProxyOverrideChoice::UseGlobal,
                            ))
                            .child(proxy_btn(
                                "pw-proxy-direct",
                                "Direct",
                                ProxyOverrideChoice::Direct,
                            ))
                            .child(proxy_btn(
                                "pw-proxy-http",
                                "HTTP",
                                ProxyOverrideChoice::Http,
                            ))
                            .child(proxy_btn(
                                "pw-proxy-socks5",
                                "SOCKS5",
                                ProxyOverrideChoice::Socks5,
                            )),
                    )
                    .when(
                        matches!(
                            choice,
                            ProxyOverrideChoice::Http | ProxyOverrideChoice::Socks5
                        ),
                        |col| {
                            col.child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div().flex_1().child(
                                            Input::new(&self.proxy_host_input)
                                                .small()
                                                .aria_label("Proxy host"),
                                        ),
                                    )
                                    .child(
                                        div().w(rems(6.5)).child(
                                            Input::new(&self.proxy_port_input)
                                                .small()
                                                .aria_label("Proxy port"),
                                        ),
                                    ),
                            )
                        },
                    ),
            )
            .child(div().w_full().h(px(1.0)).bg(cx.theme().border))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .child("Destination"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(dest_display),
                            ),
                    )
                    .child(
                        Button::new("pw-open-folder")
                            .outline()
                            .small()
                            .icon(Icon::new(LucideIcon::FolderOpen).xsmall())
                            .label("Open Folder")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let path = dest_for_open.clone();
                                let _ = this.core.update(cx, |core, cx| {
                                    core.open_folder(&path, cx);
                                });
                            })),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(match &self.options_feedback {
                        Some((msg, is_err)) => div()
                            .text_xs()
                            .text_color(if *is_err {
                                cx.theme().danger
                            } else {
                                cx.theme().success
                            })
                            .child(msg.clone())
                            .into_any_element(),
                        None => div().into_any_element(),
                    })
                    .child(
                        Button::new("pw-apply-options")
                            .outline()
                            .small()
                            .label("Apply")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.apply_options(cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_connections_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let adaptive_cap = self.view.item.adaptive_concurrency_cap;
        let segments = &self.view.item.segments;
        let status = self.view.item.status;

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .px_5()
            .py_4()
            .gap_3()
            // Top bar: per-download max connections editor
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .child(format!(
                                        "Max connections ({MIN_CONNECTIONS}-{MAX_CONNECTIONS})"
                                    )),
                            )
                            .child(
                                div().w(rems(7.5)).child(
                                    Input::new(&self.connections_input)
                                        .small()
                                        .aria_label("Per-download max connections"),
                                ),
                            )
                            .child(
                                Button::new("pw-apply-connections")
                                    .outline()
                                    .small()
                                    .label("Apply")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.apply_connections(cx);
                                    })),
                            ),
                    )
                    .when_some(self.connections_feedback.clone(), |row, (msg, is_err)| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(if is_err {
                                    cx.theme().danger
                                } else {
                                    cx.theme().success
                                })
                                .child(msg),
                        )
                    }),
            )
            // Optional adaptive concurrency fallback note
            .when_some(adaptive_cap, |col, cap| {
                col.child(
                    div()
                        .px_3()
                        .py_1p5()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().colors.list)
                        .border_1()
                        .border_color(cx.theme().border)
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(format!(
                            "Server rate-limiting detected: adaptive cap reduced active connections to {cap}."
                        )),
                )
            })
            .child(div().w_full().h(px(1.0)).bg(cx.theme().border))
            // Scrollable live per-segment breakdown list
            .child(if segments.is_empty() {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("No active segment breakdown reported yet.")
                    .into_any_element()
            } else {
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .gap_1p5()
                    .children(segments.iter().map(|seg| {
                        let frac = segment_fraction(seg);
                        let done = seg.written_byte.saturating_sub(seg.start_byte);
                        let span = seg.end_byte.saturating_sub(seg.start_byte);
                        let seg_speed = self
                            .view
                            .segment_speeds
                            .get(&seg.segment_id)
                            .copied()
                            .unwrap_or(0);
                        let state_label = if seg.completed {
                            "Done"
                        } else if status == PersistedStatus::Downloading {
                            "Active"
                        } else {
                            "Paused"
                        };
                        let state_color = if seg.completed {
                            cx.theme().success
                        } else if status == PersistedStatus::Downloading {
                            cx.theme().primary
                        } else {
                            cx.theme().muted_foreground
                        };

                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .px_2p5()
                            .py_1p5()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().colors.list)
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(
                                div()
                                    .w(rems(2.5))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .font_features(tabular_nums())
                                    .text_color(cx.theme().foreground)
                                    .child(format!("#{}", seg.segment_id + 1)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_features(tabular_nums())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!(
                                        "{} / {} ({:.0}%)",
                                        format_bytes(done),
                                        format_bytes(span),
                                        (frac * 100.0).clamp(0.0, 100.0)
                                    )),
                            )
                            .child(
                                div()
                                    .w(rems(5.5))
                                    .text_right()
                                    .text_xs()
                                    .font_features(tabular_nums())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(if seg.completed {
                                        "-".to_string()
                                    } else {
                                        format_speed(seg_speed)
                                    }),
                            )
                            .child(
                                div()
                                    .w(rems(3.75))
                                    .text_right()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(state_color)
                                    .child(state_label),
                            )
                    }))
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.view.item.status;
        let can_pause = is_pausable_status(status);
        let can_resume = is_resumable_status(status);
        let id_for_cancel = self.download_id.clone();
        let id_for_toggle = self.download_id.clone();

        h_flex()
            .flex_shrink_0()
            .w_full()
            .items_center()
            .justify_between()
            .px_5()
            .py_2p5()
            .bg(cx.theme().status_bar)
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("pw-cancel-download")
                    .danger()
                    .outline()
                    .small()
                    .label("Cancel Download")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let id = id_for_cancel.clone();
                        let _ = this.core.update(cx, |core, cx| {
                            core.confirm_remove_download(id, false, cx);
                        });
                        window.remove_window();
                    })),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("pw-close-window")
                            .outline()
                            .small()
                            .label("Close")
                            .on_click(|_, window, _| {
                                window.remove_window();
                            }),
                    )
                    .when(can_pause || can_resume, |row| {
                        row.child(
                            Button::new("pw-primary-toggle")
                                .primary()
                                .small()
                                .icon(Icon::new(if can_pause {
                                    LucideIcon::Pause
                                } else {
                                    LucideIcon::Play
                                }))
                                .label(if can_pause { "Pause" } else { "Resume" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let id = id_for_toggle.clone();
                                    let _ = this.core.update(cx, |core, cx| {
                                        if can_pause {
                                            core.pause_download(id, cx);
                                        } else {
                                            core.resume_download(id, cx);
                                        }
                                    });
                                })),
                        )
                    }),
            )
    }
}

impl Focusable for ProgressWindowView {
    fn focus_handle(&self, _cx: &gpui_kit::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ProgressWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_ix = self.active_tab.index();

        v_flex()
            .key_context("RustdownloadApp")
            .track_focus(&self.focus_handle)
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
                div()
                    .flex_shrink_0()
                    .w_full()
                    .px_4()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        TabBar::new("progress-window-tabs")
                            .underline()
                            .selected_index(active_ix)
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.active_tab = ProgressTab::from_index(*ix);
                                cx.notify();
                            }))
                            .child(Tab::new().label("Download"))
                            .child(Tab::new().label("Options"))
                            .child(Tab::new().label("Connections")),
                    ),
            )
            // Content area: top-aligned on resize, never pushes footer off-screen
            .child(v_flex().flex_1().min_h_0().w_full().justify_start().child(
                match self.active_tab {
                    ProgressTab::Download => self.render_download_tab(cx),
                    ProgressTab::Options => self.render_options_tab(cx),
                    ProgressTab::Connections => self.render_connections_tab(cx),
                },
            ))
            .child(self.render_footer(cx))
    }
}

fn progress_metric(
    label: &'static str,
    value: String,
    cx: &Context<ProgressWindowView>,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap_0p5()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .font_features(tabular_nums())
                .truncate()
                .text_color(cx.theme().foreground)
                .child(value),
        )
}

fn render_unified_segments_bar(
    slices: &[rustdownload_client::SegmentBarSlice],
    fallback_fill_frac: f32,
    completed_fallback: bool,
    cx: &Context<ProgressWindowView>,
) -> impl IntoElement {
    let completed_color = cx.theme().success;
    let active_color = cx.theme().primary;
    let divider_color = cx.theme().background;

    div()
        .relative()
        .w_full()
        .h(px(10.0))
        .rounded_full()
        .overflow_hidden()
        .bg(cx.theme().muted)
        .map(|track| {
            if slices.is_empty() {
                track.child(
                    div()
                        .h_full()
                        .w(relative(fallback_fill_frac))
                        .rounded_full()
                        .bg(if completed_fallback {
                            completed_color
                        } else {
                            active_color
                        }),
                )
            } else {
                track
                    .children(slices.iter().enumerate().filter_map(|(ix, slice)| {
                        let fill_w = (slice.fill_frac as f32).clamp(0.0, 1.0);
                        if fill_w <= 0.0 {
                            return None;
                        }
                        let left_x = (slice.start_frac as f32).clamp(0.0, 1.0);
                        let touches_left = ix == 0 && left_x <= 0.005;
                        let touches_right = left_x + fill_w >= 0.995;
                        let color = if slice.completed {
                            completed_color
                        } else {
                            active_color
                        };
                        // GPUI overflow_hidden() clips to a rectangle; round outer slice edges
                        // explicitly so completed/active fills match the pill track cleanly.
                        Some(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(relative(left_x))
                                .w(relative(fill_w))
                                .when(touches_left, |el| el.rounded_l_full())
                                .when(touches_right, |el| el.rounded_r_full())
                                .bg(color),
                        )
                    }))
                    .children(slices.iter().skip(1).map(|slice| {
                        let left_x = (slice.start_frac as f32).clamp(0.0, 1.0);
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(relative(left_x))
                            .w(px(1.0))
                            .bg(divider_color)
                    }))
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn segment_summary_and_bar_slices_reflect_real_telemetry_only() {
        let segs = vec![
            SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                written_byte: 250,
                end_byte: 250,
                completed: true,
            },
            SegmentSnapshot {
                segment_id: 1,
                start_byte: 250,
                written_byte: 400,
                end_byte: 500,
                completed: false,
            },
            SegmentSnapshot {
                segment_id: 2,
                start_byte: 500,
                written_byte: 500,
                end_byte: 1000,
                completed: false,
            },
        ];

        let summary = summarize_segments(&segs, PersistedStatus::Downloading);
        assert_eq!(summary.total, 3);
        assert_eq!(summary.completed, 1);
        assert_eq!(summary.active, 2);

        let paused = summarize_segments(&segs, PersistedStatus::Paused);
        assert_eq!(paused.active, 0);
        assert_eq!(paused.completed, 1);

        let slices = segment_bar_slices(&segs, Some(1000));
        assert_eq!(slices.len(), 3);
        assert!(slices[0].completed);
        assert!((slices[0].fill_frac - 0.25).abs() < 1e-6);
        assert!(!slices[1].completed);
        assert!((slices[1].start_frac - 0.25).abs() < 1e-6);
        assert!((slices[1].fill_frac - 0.15).abs() < 1e-6);
        assert!((slices[2].fill_frac - 0.0).abs() < 1e-6);

        // Empty segments never fabricate splits.
        assert!(segment_bar_slices(&[], Some(1000)).is_empty());
        let empty_summary = summarize_segments(&[], PersistedStatus::Downloading);
        assert_eq!(empty_summary.total, 0);
    }

    #[test]
    fn concise_remaining_never_repeats_the_word_remaining() {
        let mut view = DownloadView::from_item(rustdownload_client::DownloadItem {
            id: "dl-1".to_string(),
            url: "https://example.org/file.bin".to_string(),
            filename: "file.bin".to_string(),
            dest_path: PathBuf::from("/tmp/file.bin"),
            category: None,
            referer: None,
            resumable: true,
            temp_path: None,
            created_at: 1,
            updated_at: 1,
            status: PersistedStatus::Downloading,
            downloaded_bytes: 500,
            total_bytes: Some(1000),
            speed_bps: 100,
            active_workers: 2,
            segments: Vec::new(),
            last_error: None,
            file_missing: false,
            options: DownloadOptions::default(),
            adaptive_concurrency_cap: None,
        });
        view.eta_seconds = Some(95);
        let text = format_concise_remaining(&view);
        assert_eq!(text, "1 min 35 sec");
        assert!(!text.to_lowercase().contains("remaining"));
        assert_eq!(format_progress_status_badge(&view), "Downloading");
        assert!(!format_progress_status_badge(&view).contains('%'));
    }
}
