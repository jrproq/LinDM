use std::cell::Cell;
use std::path::{Component, Path};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogId;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::{
    div, prelude::FluentBuilder as _, px, rems, AppContext as _, ClipboardItem, Context, Entity,
    Focusable as _, FontWeight, InteractiveElement as _, ParentElement as _, PathPromptOptions,
    SharedString, Styled as _, TestSupportExt as _, Window,
};
use rustdownload_client::{
    format_bytes, format_exact_bytes, format_table_status, format_timestamp_local,
    non_empty_trimmed, CreateDownloadRequest, DownloadView, PairingRequest,
};
use rustdownload_core::{
    validate_download_url, validate_save_dir, PersistedStatus, MAX_CONNECTIONS, MIN_CONNECTIONS,
};

use crate::theme::tabular_nums;
use crate::AppShell;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedAddDownload {
    pub request: CreateDownloadRequest,
    pub max_connections: Option<u8>,
}

/// Validates and builds a download request from the Add URL dialog inputs.
pub fn validate_add_url_inputs(
    raw_url: &str,
    raw_folder: &str,
    raw_filename: &str,
    raw_connections: &str,
    default_download_dir: &Path,
) -> Result<ValidatedAddDownload, String> {
    let url = raw_url.trim();
    validate_download_url(url).map_err(|err| err.to_string())?;

    let (category, save_dir) = resolve_save_folder_override(raw_folder, default_download_dir)?;

    let filename = non_empty_trimmed(raw_filename);
    if let Some(name) = filename.as_deref() {
        if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
            return Err("Filename must not contain path separators.".to_string());
        }
    }

    let max_connections = match non_empty_trimmed(raw_connections) {
        None => None,
        Some(raw) => {
            let parsed = raw.parse::<u8>().map_err(|_| {
                format!(
                    "Connections must be a number between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}."
                )
            })?;
            if !(MIN_CONNECTIONS..=MAX_CONNECTIONS).contains(&parsed) {
                return Err(format!(
                    "Connections must be between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}."
                ));
            }
            Some(parsed)
        }
    };

    Ok(ValidatedAddDownload {
        request: CreateDownloadRequest {
            url: url.to_string(),
            filename,
            category,
            save_dir,
            ..Default::default()
        },
        max_connections,
    })
}

fn resolve_save_folder_override(
    raw_folder: &str,
    default_download_dir: &Path,
) -> Result<(Option<String>, Option<String>), String> {
    let trimmed = raw_folder.trim();
    if trimmed.is_empty() {
        return Ok((None, None));
    }
    let path = Path::new(trimmed);
    if path == default_download_dir {
        return Ok((None, None));
    }
    if path.is_absolute() {
        let validated = validate_save_dir(trimmed).map_err(|err| err.to_string())?;
        if let Ok(rel) = validated.strip_prefix(default_download_dir) {
            let mut comps = rel.components();
            if let (Some(Component::Normal(first)), None) = (comps.next(), comps.next()) {
                return Ok((Some(first.to_string_lossy().to_string()), None));
            }
            if rel.as_os_str().is_empty() {
                return Ok((None, None));
            }
        }
        return Ok((None, Some(validated.display().to_string())));
    }
    let mut comps = path.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(name)), None) => {
            Ok((Some(name.to_string_lossy().to_string()), None))
        }
        _ => Err("Enter a single subfolder name or an absolute directory path.".to_string()),
    }
}

pub fn open_add_url_dialog(
    shell: &AppShell,
    prefill_url: Option<String>,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    let settings = shell.effective_settings(cx);
    let default_dir = settings.general.download_dir;
    let default_conns = settings.general.max_connections;
    let default_dir_label = default_dir.display().to_string();

    let url_input = cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder("https://example.com/archive.tar.gz");
        if let Some(url) = prefill_url {
            s.set_value(url, window, cx);
        }
        s
    });
    let folder_input = cx.new(|cx| {
        InputState::new(window, cx).placeholder(format!("Default ({default_dir_label})"))
    });
    let filename_input =
        cx.new(|cx| InputState::new(window, cx).placeholder("Auto-detect from URL or server"));
    let conn_input =
        cx.new(|cx| InputState::new(window, cx).placeholder(format!("Default ({default_conns})")));

    let error_msg: Entity<Option<String>> = cx.new(|_| None);
    let shell_weak = cx.entity().downgrade();

    let submit = {
        let url_input = url_input.clone();
        let folder_input = folder_input.clone();
        let filename_input = filename_input.clone();
        let conn_input = conn_input.clone();
        let error_msg = error_msg.clone();
        let shell_weak = shell_weak.clone();
        let default_dir = default_dir.clone();
        std::rc::Rc::new(move |window: &mut Window, cx: &mut gpui_kit::App| {
            let raw_url = url_input.read(cx).value().to_string();
            let raw_folder = folder_input.read(cx).value().to_string();
            let raw_filename = filename_input.read(cx).value().to_string();
            let raw_conns = conn_input.read(cx).value().to_string();

            match validate_add_url_inputs(
                &raw_url,
                &raw_folder,
                &raw_filename,
                &raw_conns,
                &default_dir,
            ) {
                Ok(validated) => {
                    let result = shell_weak
                        .update(cx, |shell, cx| {
                            shell.submit_download_request(
                                validated.request,
                                validated.max_connections,
                                cx,
                            );
                        })
                        .map_err(|_| "Window closed.".to_string());
                    match result {
                        Ok(()) => window.close_dialog(cx),
                        Err(msg) => error_msg.update(cx, |slot, cx| {
                            *slot = Some(msg);
                            cx.notify();
                        }),
                    }
                }
                Err(msg) => error_msg.update(cx, |slot, cx| {
                    *slot = Some(msg);
                    cx.notify();
                }),
            }
        })
    };

    for input in [&url_input, &folder_input, &filename_input, &conn_input] {
        let submit_enter = submit.clone();
        window
            .subscribe(input, cx, move |_, ev, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    submit_enter(window, cx);
                }
            })
            .detach();
    }

    let initial_focus = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            url_input.focus_handle(cx).focus(window, cx);
        }
        let current_error = error_msg.read(cx).clone();
        let submit_btn = submit.clone();
        let folder_for_pick = folder_input.clone();

        dialog
            .centered()
            .width(px(520.0))
            .title("Add download")
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .child("URL"),
                            )
                            .child(
                                Input::new(&url_input)
                                    .id("add-url-input")
                                    .cleanable(true)
                                    .aria_label("Download URL"),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .child("Save folder (optional)"),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&folder_input)
                                                .small()
                                                .aria_label("Save folder override"),
                                        ),
                                    )
                                    .child(
                                        Button::new("add-browse-folder")
                                            .outline()
                                            .small()
                                            .icon(Icon::new(LucideIcon::FolderOpen).xsmall())
                                            .label("Choose")
                                            .on_click(move |_, window, cx| {
                                                let rx = cx.prompt_for_paths(PathPromptOptions {
                                                    files: false,
                                                    directories: true,
                                                    multiple: false,
                                                    prompt: Some("Select save folder".into()),
                                                });
                                                let handle = window.window_handle();
                                                let input = folder_for_pick.clone();
                                                cx.spawn(async move |cx| {
                                                    if let Ok(Ok(Some(paths))) = rx.await {
                                                        if let Some(dir) = paths.into_iter().next()
                                                        {
                                                            let text = dir.display().to_string();
                                                            let _ = handle.update(
                                                                cx,
                                                                |_, window, cx| {
                                                                    input.update(cx, |s, cx| {
                                                                        s.set_value(
                                                                            text, window, cx,
                                                                        );
                                                                    });
                                                                },
                                                            );
                                                        }
                                                    }
                                                })
                                                .detach();
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().foreground)
                                            .child("Filename (optional)"),
                                    )
                                    .child(
                                        Input::new(&filename_input)
                                            .small()
                                            .aria_label("Custom filename"),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .w(rems(9.0))
                                    .flex_shrink_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().foreground)
                                            .child(format!(
                                                "Connections ({MIN_CONNECTIONS}-{MAX_CONNECTIONS})"
                                            )),
                                    )
                                    .child(
                                        Input::new(&conn_input)
                                            .small()
                                            .aria_label("Per-download connections"),
                                    ),
                            ),
                    )
                    .when_some(current_error, |col, err| {
                        col.child(div().text_xs().text_color(cx.theme().danger).child(err))
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("add-dialog-cancel").label("Cancel").on_click(
                        |_, window, cx| {
                            window.close_dialog(cx);
                        },
                    ))
                    .child(
                        Button::new("add-dialog-submit")
                            .primary()
                            .label("Start download")
                            .on_click(move |_, window, cx| {
                                submit_btn(window, cx);
                            }),
                    ),
            )
    });
}

pub fn open_remove_dialog(
    id: String,
    filename: String,
    can_delete_disk_file: bool,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    let delete_file_state = cx.new(|_| false);
    let shell_weak = cx.entity().downgrade();
    let title = format!("Remove \"{filename}\"?");

    window.open_dialog(cx, move |dialog, _window, cx| {
        let delete_checked = *delete_file_state.read(cx);
        let toggle_state = delete_file_state.clone();
        let confirm_state = delete_file_state.clone();
        let shell_for_remove = shell_weak.clone();
        let id_for_remove = id.clone();

        dialog
            .centered()
            .width(px(430.0))
            .title(title.clone())
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(if delete_checked {
                                "Removes this transfer from the list and permanently deletes the downloaded file from disk."
                            } else {
                                "Removes this transfer from the list. Any completed file stays on disk."
                            }),
                    )
                    .when(can_delete_disk_file, |col| {
                        col.child(
                            Checkbox::new("remove-delete-disk-file")
                                .checked(delete_checked)
                                .label("Also delete file from disk")
                                .on_change(move |next, _, cx| {
                                    toggle_state.update(cx, |slot, cx| {
                                        *slot = *next;
                                        cx.notify();
                                    });
                                }),
                        )
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("remove-cancel").label("Cancel").on_click(
                        |_, window, cx| {
                            window.close_dialog(cx);
                        },
                    ))
                    .child(
                        Button::new("remove-confirm")
                            .danger()
                            .label("Remove")
                            .on_click(move |_, window, cx| {
                                let delete_disk = *confirm_state.read(cx);
                                let _ = shell_for_remove.update(cx, |shell, cx| {
                                    shell.confirm_remove_download(
                                        id_for_remove.clone(),
                                        delete_disk,
                                        cx,
                                    );
                                });
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}

pub fn format_pairing_code_display(code: &str) -> String {
    let trimmed = code.trim();
    if trimmed.len() == 6 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        format!("{} {}", &trimmed[..3], &trimmed[3..])
    } else {
        trimmed.to_string()
    }
}

pub fn open_pairing_dialog(
    req: PairingRequest,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) -> DialogId {
    let shell_weak = cx.entity().downgrade();
    let request_id = req.request_id;
    let client_name = req.client_name;
    let origin = req.origin;
    let formatted_code = format_pairing_code_display(&req.code);

    window.open_dialog(cx, move |dialog, _window, cx| {
        let shell_for_approve = shell_weak.clone();
        let shell_for_deny = shell_weak.clone();
        let id_for_approve = request_id.clone();
        let id_for_deny = request_id.clone();

        dialog
            .centered()
            .width(px(440.0))
            .title("Approve browser connection")
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().foreground)
                            .child(format!("{client_name} wants to connect to rustdownload.")),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .items_center()
                            .gap_1()
                            .py_3()
                            .px_4()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().background)
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Verify this code matches the browser extension popup"),
                            )
                            .child(
                                div()
                                    .id("pairing-code-display")
                                    .test_support()
                                    .text_2xl()
                                    .font_weight(FontWeight::BOLD)
                                    .font_features(tabular_nums())
                                    .text_color(cx.theme().foreground)
                                    .child(formatted_code.clone()),
                            ),
                    )
                    .when(!origin.is_empty(), |col| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(format!("Origin: {origin}")),
                        )
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("pairing-deny-btn")
                            .outline()
                            .label("Deny")
                            .on_click(move |_, window, cx| {
                                let _ = shell_for_deny.update(cx, |shell, cx| {
                                    shell.deny_pairing(id_for_deny.clone(), cx);
                                });
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("pairing-approve-btn")
                            .primary()
                            .label("Approve")
                            .on_click(move |_, window, cx| {
                                let _ = shell_for_approve.update(cx, |shell, cx| {
                                    shell.approve_pairing(id_for_approve.clone(), cx);
                                });
                                window.close_dialog(cx);
                            }),
                    ),
            )
    })
}

pub fn open_properties_dialog(
    view: DownloadView,
    default_max_connections: u8,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    let item = view.item.clone();
    let filename = item.filename.clone();
    let url = item.url.clone();
    let dest_display = item.dest_path.display().to_string();
    let dest_path = item.dest_path.clone();

    let size_text = match item.total_bytes {
        Some(total) if item.status == PersistedStatus::Completed => format_exact_bytes(total),
        Some(total) => format!(
            "{} / {}",
            format_bytes(item.downloaded_bytes),
            format_exact_bytes(total)
        ),
        None => format_exact_bytes(item.downloaded_bytes),
    };

    let status_text = format!(
        "{} · {}",
        format_table_status(&view),
        if item.resumable {
            "Resumable"
        } else {
            "Not resumable"
        }
    );

    let configured_conns = item
        .options
        .max_connections
        .unwrap_or(default_max_connections);
    let conns_text = format!(
        "{} active / {} configured",
        view.active_connections(),
        configured_conns
    );

    let created_text = format_timestamp_local(item.created_at);
    let updated_label = if item.status == PersistedStatus::Completed {
        "Completed"
    } else {
        "Last updated"
    };
    let updated_text = format_timestamp_local(item.updated_at);
    let last_error = item.last_error.clone();
    let shell_weak = cx.entity().downgrade();

    window.open_dialog(cx, move |dialog, _window, cx| {
        let url_for_copy = url.clone();
        let path_for_folder = dest_path.clone();
        let shell_for_folder = shell_weak.clone();

        let prop_row = |label: &'static str, value: String, tabular: bool| {
            h_flex()
                .w_full()
                .items_start()
                .gap_3()
                .child(
                    div()
                        .w(rems(7.25))
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .when(tabular, |el| el.font_features(tabular_nums()))
                        .text_color(cx.theme().foreground)
                        .child(value),
                )
        };

        dialog
            .centered()
            .width(px(540.0))
            .title("Properties")
            .child(
                v_flex()
                    .gap_2p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .truncate()
                            .child(filename.clone()),
                    )
                    .child(div().w_full().h(px(1.0)).bg(cx.theme().border))
                    .child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap_3()
                            .child(
                                div()
                                    .w(rems(7.25))
                                    .flex_shrink_0()
                                    .pt_1()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().muted_foreground)
                                    .child("URL"),
                            )
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_start()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .px_2()
                                            .py_1()
                                            .rounded(cx.theme().radius)
                                            .bg(cx.theme().background)
                                            .border_1()
                                            .border_color(cx.theme().border)
                                            .text_xs()
                                            .text_color(cx.theme().foreground)
                                            .child(SharedString::from(url.clone())),
                                    )
                                    .child(
                                        Button::new("props-copy-url")
                                            .outline()
                                            .xsmall()
                                            .icon(Icon::new(LucideIcon::Copy).xsmall())
                                            .label("Copy")
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    url_for_copy.clone(),
                                                ));
                                            }),
                                    ),
                            ),
                    )
                    .child(prop_row("Saved to", dest_display.clone(), false))
                    .child(prop_row("Size", size_text.clone(), true))
                    .child(prop_row("Status", status_text.clone(), false))
                    .child(prop_row("Connections", conns_text.clone(), true))
                    .child(prop_row("Created", created_text.clone(), true))
                    .child(prop_row(updated_label, updated_text.clone(), true))
                    .when_some(last_error.clone(), |col, err| {
                        col.child(div().w_full().h(px(1.0)).bg(cx.theme().border))
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().danger)
                                            .child("Error"),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .px_2p5()
                                            .py_1p5()
                                            .rounded(cx.theme().radius)
                                            .bg(cx.theme().background)
                                            .border_1()
                                            .border_color(cx.theme().danger)
                                            .text_xs()
                                            .text_color(cx.theme().danger)
                                            .child(err),
                                    ),
                            )
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .gap_2()
                    .child(
                        Button::new("props-open-folder")
                            .outline()
                            .small()
                            .icon(Icon::new(LucideIcon::FolderOpen).xsmall())
                            .label("Open Folder")
                            .on_click(move |_, _, cx| {
                                let _ = shell_for_folder.update(cx, |shell, cx| {
                                    shell.open_folder(&path_for_folder, cx);
                                });
                            }),
                    )
                    .child(
                        Button::new("props-close")
                            .primary()
                            .small()
                            .label("Close")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn add_url_validation_accepts_valid_inputs_and_rejects_bad_ones() {
        let dl_dir = PathBuf::from("/home/user/Downloads");

        let ok = validate_add_url_inputs(
            "  https://example.org/file.iso  ",
            "Linux",
            "ubuntu.iso",
            "12",
            &dl_dir,
        )
        .expect("valid inputs must succeed");
        assert_eq!(ok.request.url, "https://example.org/file.iso");
        assert_eq!(ok.request.category.as_deref(), Some("Linux"));
        assert_eq!(ok.request.save_dir, None);
        assert_eq!(ok.request.filename.as_deref(), Some("ubuntu.iso"));
        assert_eq!(ok.max_connections, Some(12));

        // Direct child of default download dir resolves to its subfolder name.
        let sub = validate_add_url_inputs(
            "https://example.org/video.mp4",
            "/home/user/Downloads/Videos",
            "",
            "",
            &dl_dir,
        )
        .expect("direct subfolder must resolve");
        assert_eq!(sub.request.category.as_deref(), Some("Videos"));
        assert_eq!(sub.request.save_dir, None);
        assert_eq!(sub.max_connections, None);

        // Arbitrary absolute directory outside the default download dir resolves to save_dir.
        let arbitrary = validate_add_url_inputs(
            "https://example.org/archive.tar.gz",
            "/mnt/storage/backups",
            "",
            "",
            &dl_dir,
        )
        .expect("arbitrary absolute directory must resolve to save_dir");
        assert_eq!(arbitrary.request.category, None);
        assert_eq!(
            arbitrary.request.save_dir.as_deref(),
            Some("/mnt/storage/backups")
        );

        // Reject invalid URL, bad connection bounds, path traversal, and slash in filename.
        assert!(validate_add_url_inputs("ftp://example.org/a", "", "", "", &dl_dir).is_err());
        assert!(validate_add_url_inputs("https://example.org/a", "", "", "0", &dl_dir).is_err());
        assert!(validate_add_url_inputs("https://example.org/a", "", "", "99", &dl_dir).is_err());
        assert!(
            validate_add_url_inputs("https://example.org/a", "../escape", "", "", &dl_dir).is_err()
        );
        assert!(validate_add_url_inputs(
            "https://example.org/a",
            "/mnt/data/../escape",
            "",
            "",
            &dl_dir
        )
        .is_err());
        assert!(
            validate_add_url_inputs("https://example.org/a", "", "dir/file.bin", "", &dl_dir)
                .is_err()
        );
    }
}
