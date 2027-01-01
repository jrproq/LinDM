use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::{
    div, prelude::FluentBuilder as _, rems, Anchor, ClipboardItem, Context, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use rustdownload_client::{
    classify_filename, format_bandwidth, format_remaining_time, format_row_metadata,
    format_row_size_slot, format_table_status, is_pausable_status, is_resumable_status,
    sanitize_progress_fraction, sort_option_label, DownloadView, FileKind, QueueFilter,
    RowMetadataTone, SortColumn, QUEUE_SORT_OPTIONS,
};
use rustdownload_core::PersistedStatus;

use crate::bridge::FileTypeFilter;
use crate::theme::tabular_nums;
use crate::AppShell;

fn file_kind_icon(kind: FileKind) -> LucideIcon {
    match kind {
        FileKind::Video => LucideIcon::Film,
        FileKind::Audio => LucideIcon::Music,
        FileKind::Archive => LucideIcon::Archive,
        FileKind::DiskImage => LucideIcon::Disc,
        FileKind::Executable => LucideIcon::Terminal,
        FileKind::Document => LucideIcon::FileText,
        FileKind::Image => LucideIcon::Image,
        FileKind::Generic => LucideIcon::File,
    }
}

pub fn render_workspace(shell: &AppShell, cx: &Context<AppShell>) -> impl IntoElement {
    let bridge = shell.bridge_state(cx);
    let queue_filter = shell.queue_filter;
    let file_type_filter = shell.file_type_filter;
    let search_active = !shell.search_query_lower.is_empty();
    let visible_views: Vec<&DownloadView> = bridge
        .filtered_views(queue_filter, file_type_filter, &shell.search_query_lower)
        .collect();
    let sort_col = bridge.model.sort_column();
    let notice = bridge.notice.as_deref();
    let model_empty = bridge.model.is_empty();
    let heading = match queue_filter {
        QueueFilter::All => "Downloads",
        _ => queue_filter.label(),
    };

    v_flex()
        .flex_1()
        .h_full()
        .min_w_0()
        .min_h_0()
        .bg(cx.theme().background)
        // Top content bar over 1px divider
        .child(render_content_bar(
            heading,
            visible_views.len(),
            file_type_filter,
            sort_col,
            cx,
        ))
        // Optional inline notice (RPC error or offline banner)
        .when_some(notice, |col, msg| {
            col.child(render_notice_banner(msg.to_string(), cx))
        })
        // Main list or centered empty state
        .child(if visible_views.is_empty() {
            render_empty_state(
                model_empty,
                search_active || file_type_filter.is_some() || queue_filter != QueueFilter::All,
                cx,
            )
            .into_any_element()
        } else {
            render_download_list(&visible_views, cx).into_any_element()
        })
}

fn render_content_bar(
    heading: &'static str,
    visible_count: usize,
    file_type_filter: Option<FileTypeFilter>,
    current_sort: SortColumn,
    cx: &Context<AppShell>,
) -> impl IntoElement {
    let shell_entity = cx.entity().downgrade();
    let add_hint = if cfg!(target_os = "macos") {
        "Cmd+N"
    } else {
        "Ctrl+N"
    };

    h_flex()
        .h(rems(3.0))
        .flex_shrink_0()
        .px_5()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(heading),
                )
                .child(
                    div()
                        .text_xs()
                        .font_features(tabular_nums())
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("· {visible_count}")),
                )
                .when_some(file_type_filter, |bar, ft| {
                    bar.child(
                        Button::new("clear-file-type")
                            .ghost()
                            .xsmall()
                            .label(ft.label())
                            .icon(Icon::new(LucideIcon::X).xsmall())
                            .tooltip("Clear file type filter")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_file_type_filter(cx);
                            })),
                    )
                }),
        )
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("sort-dropdown")
                        .ghost()
                        .small()
                        .icon(Icon::new(LucideIcon::ArrowUpDown).xsmall())
                        .label(format!("Sort: {}", sort_option_label(current_sort)))
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                            for (col, label) in QUEUE_SORT_OPTIONS {
                                let entity = shell_entity.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(label)
                                        .checked(col == current_sort)
                                        .on_click(move |_, _, cx| {
                                            let _ = entity.update(cx, |this, cx| {
                                                this.set_sort_column(col, cx);
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                )
                .child(
                    Button::new("header-add-url")
                        .primary()
                        .small()
                        .icon(Icon::new(LucideIcon::Plus).xsmall())
                        .label("Add URL")
                        .tooltip(format!("Add URL ({add_hint})"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_add_dialog(None, window, cx);
                        })),
                ),
        )
}

fn render_notice_banner(message: String, cx: &Context<AppShell>) -> impl IntoElement {
    h_flex()
        .px_5()
        .py_2()
        .items_center()
        .justify_between()
        .gap_3()
        .bg(cx.theme().colors.list)
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .child(
                    Icon::new(LucideIcon::CircleAlert)
                        .small()
                        .text_color(cx.theme().danger),
                )
                .child(
                    div()
                        .text_xs()
                        .truncate()
                        .text_color(cx.theme().foreground)
                        .child(message),
                ),
        )
        .child(
            Button::new("dismiss-notice")
                .ghost()
                .xsmall()
                .icon(Icon::new(LucideIcon::X).xsmall())
                .tooltip("Dismiss")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.dismiss_notice(cx);
                })),
        )
}

fn render_empty_state(
    total_empty: bool,
    has_active_filters: bool,
    cx: &Context<AppShell>,
) -> impl IntoElement {
    let title = if total_empty {
        "Nothing is downloading"
    } else {
        "No matching downloads"
    };
    let paste_hint = if cfg!(target_os = "macos") {
        "Paste a link with Cmd+V or click Add URL."
    } else {
        "Paste a link with Ctrl+V or click Add URL."
    };
    let subtitle = if total_empty {
        paste_hint
    } else {
        "Try clearing the search query or switching filters."
    };

    v_flex()
        .flex_1()
        .size_full()
        .items_center()
        .justify_center()
        .gap_3()
        .px_6()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(rems(3.25))
                .rounded_full()
                .bg(cx.theme().colors.list)
                .border_1()
                .border_color(cx.theme().border)
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(LucideIcon::Inbox).large()),
        )
        .child(
            v_flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(title),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(subtitle),
                ),
        )
        .child(
            h_flex()
                .gap_2()
                .pt_1()
                .when(has_active_filters && !total_empty, |row| {
                    row.child(
                        Button::new("empty-clear-filters")
                            .label("Clear filters")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_all_filters(window, cx);
                            })),
                    )
                })
                .child(
                    Button::new("empty-add-download")
                        .primary()
                        .icon(Icon::new(LucideIcon::Plus).small())
                        .label("Add URL")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_add_dialog(None, window, cx);
                        })),
                ),
        )
}

fn render_download_list(
    visible_views: &[&DownloadView],
    cx: &Context<AppShell>,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .px_4()
        .py_3()
        .gap_2()
        .children(
            visible_views
                .iter()
                .map(|view| render_download_row(view, cx)),
        )
}

fn render_download_row(view: &DownloadView, cx: &Context<AppShell>) -> impl IntoElement {
    let id_str = view.item.id.as_str();
    let kind = classify_filename(&view.item.filename);
    let (subtitle, subtitle_tone) = format_row_metadata(view);
    let size_text = format_row_size_slot(view);
    let speed_text = format_bandwidth(view);
    let status_or_speed = if speed_text.is_empty() {
        format_table_status(view)
    } else {
        speed_text
    };
    let eta_raw = format_remaining_time(view);
    let eta_text = if eta_raw.is_empty() {
        "-".to_string()
    } else {
        eta_raw
    };

    let progress_pct = view
        .progress_fraction()
        .and_then(sanitize_progress_fraction)
        .map(|f| (f * 100.0) as f32)
        .unwrap_or(0.0);
    let is_indeterminate = view.verifying
        || (view.item.status == PersistedStatus::Downloading && view.item.total_bytes.is_none());

    let progress_color = match view.item.status {
        PersistedStatus::Downloading => cx.theme().primary,
        PersistedStatus::Completed => cx.theme().success,
        PersistedStatus::Failed => cx.theme().danger,
        PersistedStatus::Paused | PersistedStatus::Queued => cx.theme().muted_foreground,
    };

    let subtitle_color = match subtitle_tone {
        RowMetadataTone::Muted => cx.theme().muted_foreground,
        RowMetadataTone::Complete => cx.theme().success,
        RowMetadataTone::Warning => cx.theme().warning,
        RowMetadataTone::Error => cx.theme().danger,
    };

    let status = view.item.status;
    let can_pause = is_pausable_status(status);
    let can_resume = is_resumable_status(status);
    let can_open_file = status == PersistedStatus::Completed && !view.item.file_missing;
    let can_open_progress_on_dblclick = matches!(
        status,
        PersistedStatus::Downloading | PersistedStatus::Paused | PersistedStatus::Queued
    );
    let can_delete_disk_file = status == PersistedStatus::Completed && !view.item.file_missing;

    let item_id_for_dblclick = view.item.id.clone();
    let item_id_for_toggle = view.item.id.clone();
    let item_id_for_remove = view.item.id.clone();
    let filename_for_remove = view.item.filename.clone();
    let dest_path = view.item.dest_path.clone();

    // Clones for the right-click context menu.
    let shell_weak = cx.entity().downgrade();
    let menu_id = view.item.id.clone();
    let menu_filename = view.item.filename.clone();
    let menu_url = view.item.url.clone();
    let menu_dest_path = view.item.dest_path.clone();
    let hover_bg = cx.theme().list_hover;

    h_flex()
        .id(SharedString::from(format!("download-row:{id_str}")))
        .test_support()
        .w_full()
        .items_center()
        .gap_3()
        .px_3p5()
        .py_2p5()
        .rounded(cx.theme().radius)
        .bg(cx.theme().colors.list)
        .border_1()
        .border_color(cx.theme().border)
        .hover(move |style| style.bg(hover_bg))
        .on_click(
            cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                if ev.click_count() >= 2 && can_open_progress_on_dblclick {
                    this.open_or_focus_progress_window(item_id_for_dblclick.clone(), window, cx);
                }
            }),
        )
        // File-kind icon slot
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(rems(2.25))
                .rounded(cx.theme().radius)
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .text_color(if status == PersistedStatus::Downloading {
                    cx.theme().primary
                } else {
                    cx.theme().muted_foreground
                })
                .child(Icon::new(file_kind_icon(kind)).size_4()),
        )
        // Filename, subtitle, and inline progress bar
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .text_color(cx.theme().foreground)
                        .child(view.item.filename.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .truncate()
                        .text_color(subtitle_color)
                        .child(subtitle),
                )
                .child(
                    div().pt_0p5().child(
                        Progress::new(SharedString::from(format!("download-progress:{id_str}")))
                            .xsmall()
                            .value(progress_pct)
                            .loading(is_indeterminate)
                            .color(progress_color)
                            .accessibility_label(format!("Progress for {}", view.item.filename)),
                    ),
                ),
        )
        // Tabular metadata columns: Size, Speed / Status, Remaining
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_3()
                .child(metric_cell(
                    "Size",
                    size_text,
                    rems(7.2),
                    cx.theme().foreground,
                    cx,
                ))
                .child(metric_cell(
                    "Speed",
                    status_or_speed,
                    rems(7.2),
                    if status == PersistedStatus::Downloading {
                        cx.theme().foreground
                    } else {
                        cx.theme().muted_foreground
                    },
                    cx,
                ))
                .child(metric_cell(
                    "Remaining",
                    eta_text,
                    rems(4.8),
                    cx.theme().muted_foreground,
                    cx,
                )),
        )
        // Quiet row action buttons
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .when(can_pause || can_resume, |actions| {
                    let icon = if can_pause {
                        LucideIcon::Pause
                    } else {
                        LucideIcon::Play
                    };
                    let tip = if can_pause { "Pause" } else { "Resume" };
                    actions.child(
                        Button::new(SharedString::from(format!("row-toggle:{id_str}")))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(icon).small())
                            .tooltip(tip)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if can_pause {
                                    this.pause_download(item_id_for_toggle.clone(), cx);
                                } else {
                                    this.resume_download(item_id_for_toggle.clone(), cx);
                                }
                            })),
                    )
                })
                .child(
                    Button::new(SharedString::from(format!("row-folder:{id_str}")))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(LucideIcon::FolderOpen).small())
                        .tooltip("Open folder")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_folder(&dest_path, cx);
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("row-remove:{id_str}")))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(LucideIcon::Trash).small())
                        .tooltip("Remove")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.prompt_remove_download(
                                item_id_for_remove.clone(),
                                filename_for_remove.clone(),
                                can_delete_disk_file,
                                window,
                                cx,
                            );
                        })),
                ),
        )
        .context_menu(move |mut menu, _, _| {
            if can_pause {
                let shell = shell_weak.clone();
                let id = menu_id.clone();
                menu = menu.item(PopupMenuItem::new("Pause").on_click(move |_, _, cx| {
                    let _ = shell.update(cx, |this, cx| this.pause_download(id.clone(), cx));
                }));
            } else if can_resume {
                let shell = shell_weak.clone();
                let id = menu_id.clone();
                menu = menu.item(PopupMenuItem::new("Resume").on_click(move |_, _, cx| {
                    let _ = shell.update(cx, |this, cx| this.resume_download(id.clone(), cx));
                }));
            }

            {
                let shell = shell_weak.clone();
                let id = menu_id.clone();
                menu = menu.item(PopupMenuItem::new("Show Progress Window").on_click(
                    move |_, window, cx| {
                        let _ = shell.update(cx, |this, cx| {
                            this.open_or_focus_progress_window(id.clone(), window, cx);
                        });
                    },
                ));
            }

            menu = menu.separator();

            {
                let shell = shell_weak.clone();
                let path = menu_dest_path.clone();
                menu = menu.item(
                    PopupMenuItem::new("Open File")
                        .disabled(!can_open_file)
                        .on_click(move |_, _, cx| {
                            let _ = shell.update(cx, |this, cx| this.open_file(&path, cx));
                        }),
                );
            }

            {
                let shell = shell_weak.clone();
                let path = menu_dest_path.clone();
                menu = menu.item(PopupMenuItem::new("Open Folder").on_click(move |_, _, cx| {
                    let _ = shell.update(cx, |this, cx| this.open_folder(&path, cx));
                }));
            }

            {
                let url = menu_url.clone();
                menu = menu.item(PopupMenuItem::new("Copy URL").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                }));
            }

            {
                let shell = shell_weak.clone();
                let id = menu_id.clone();
                menu = menu.item(PopupMenuItem::new("Properties").on_click(
                    move |_, window, cx| {
                        let _ = shell.update(cx, |this, cx| {
                            this.open_properties_dialog(id.clone(), window, cx);
                        });
                    },
                ));
            }

            menu = menu.separator();

            {
                let shell = shell_weak.clone();
                let id = menu_id.clone();
                let filename = menu_filename.clone();
                menu = menu.item(
                    PopupMenuItem::new("Remove…").on_click(move |_, window, cx| {
                        let _ = shell.update(cx, |this, cx| {
                            this.prompt_remove_download(
                                id.clone(),
                                filename.clone(),
                                can_delete_disk_file,
                                window,
                                cx,
                            );
                        });
                    }),
                );
            }

            menu
        })
}

fn metric_cell(
    label: &'static str,
    value: String,
    width: gpui_kit::Rems,
    value_color: gpui_kit::Hsla,
    cx: &Context<AppShell>,
) -> impl IntoElement {
    v_flex()
        .w(width)
        .items_end()
        .gap_0p5()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(
            div()
                .w_full()
                .text_right()
                .truncate()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .font_features(tabular_nums())
                .text_color(value_color)
                .child(value),
        )
}
