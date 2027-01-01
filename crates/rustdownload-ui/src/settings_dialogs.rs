use std::cell::Cell;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::{
    div, prelude::FluentBuilder as _, px, rems, AppContext as _, Context, Entity, Focusable as _,
    FontWeight, IntoElement as _, ParentElement as _, PathPromptOptions, SharedString, Styled as _,
    Window,
};
use rustdownload_core::{
    format_extensions_csv, parse_extensions_csv, CategoryFolderRule, CategoryFolders, ProxyAuth,
    ProxyMode, ProxySettings, SpawnMode, MAX_CONNECTIONS, MIN_CONNECTIONS,
};

use crate::AppShell;

fn spawn_folder_picker_into_input(
    input: Entity<InputState>,
    prompt: &'static str,
    window: &mut Window,
    cx: &mut gpui_kit::App,
) {
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(SharedString::from(prompt)),
    });
    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = rx.await {
            if let Some(chosen) = paths.into_iter().next() {
                let text = chosen.display().to_string();
                let _ = window_handle.update(cx, |_, window, cx| {
                    input.update(cx, |state, cx| {
                        state.set_value(text, window, cx);
                    });
                });
            }
        }
    })
    .detach();
}

#[derive(Clone)]
struct CategoryRowInputs {
    label: &'static str,
    folder: Entity<InputState>,
    extensions: Option<Entity<InputState>>,
}

pub fn open_category_folders_dialog(
    shell: &AppShell,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    let current = (*shell.effective_settings(cx).general.category_folders).clone();
    let shell_weak = cx.entity().downgrade();

    let make_input =
        |val: &str, placeholder: &'static str, window: &mut Window, cx: &mut Context<AppShell>| {
            let initial = val.to_string();
            cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                state.set_value(initial, window, cx);
                state
            })
        };

    let rows = [
        CategoryRowInputs {
            label: "Videos",
            folder: make_input(&current.videos.folder, "Videos", window, cx),
            extensions: Some(make_input(
                &format_extensions_csv(&current.videos.extensions),
                "mp4, mkv, webm",
                window,
                cx,
            )),
        },
        CategoryRowInputs {
            label: "Music",
            folder: make_input(&current.music.folder, "Music", window, cx),
            extensions: Some(make_input(
                &format_extensions_csv(&current.music.extensions),
                "mp3, flac, ogg",
                window,
                cx,
            )),
        },
        CategoryRowInputs {
            label: "Archives",
            folder: make_input(&current.archives.folder, "Archives", window, cx),
            extensions: Some(make_input(
                &format_extensions_csv(&current.archives.extensions),
                "zip, tar, gz",
                window,
                cx,
            )),
        },
        CategoryRowInputs {
            label: "Programs",
            folder: make_input(&current.programs.folder, "Programs", window, cx),
            extensions: Some(make_input(
                &format_extensions_csv(&current.programs.extensions),
                "deb, iso, exe",
                window,
                cx,
            )),
        },
        CategoryRowInputs {
            label: "Documents",
            folder: make_input(&current.documents.folder, "Documents", window, cx),
            extensions: Some(make_input(
                &format_extensions_csv(&current.documents.extensions),
                "pdf, docx, txt",
                window,
                cx,
            )),
        },
        CategoryRowInputs {
            label: "Other",
            folder: make_input(&current.other.folder, "Stay in Download folder", window, cx),
            extensions: None,
        },
    ];

    let error_msg: Entity<Option<String>> = cx.new(|_| None);
    let initial_focus = Cell::new(true);

    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            rows[0].folder.focus_handle(cx).focus(window, cx);
        }

        let current_error = error_msg.read(cx).clone();
        let rows_for_reset = rows.clone();
        let rows_for_save = rows.clone();
        let err_for_reset = error_msg.clone();
        let err_for_save = error_msg.clone();
        let shell_for_save = shell_weak.clone();

        dialog
            .centered()
            .width(px(720.0))
            .title("Category folders")
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                "Enter a subfolder name relative to Download folder, or choose an absolute path. Leave Other empty to keep unmatched files in Download folder.",
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .px_0p5()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child(div().w(rems(5.5)).child("Category"))
                            .child(div().flex_1().child("Folder or absolute path"))
                            .child(div().w(rems(19.5)).child("Extensions")),
                    )
                    .children(rows.iter().enumerate().map(|(ix, row)| {
                        let label = row.label;
                        let folder_in = &row.folder;
                        let ext_in = &row.extensions;
                        let folder_for_pick = folder_in.clone();
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(rems(5.5))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .child(label),
                            )
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(folder_in)
                                                .id(SharedString::from(format!("cat-folder-{ix}")))
                                                .small()
                                                .aria_label(format!("{label} folder")),
                                        ),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("cat-browse-{ix}")))
                                            .outline()
                                            .small()
                                            .icon(Icon::new(LucideIcon::FolderOpen).xsmall())
                                            .tooltip("Choose folder")
                                            .on_click(move |_, window, cx| {
                                                spawn_folder_picker_into_input(
                                                    folder_for_pick.clone(),
                                                    "Select category folder",
                                                    window,
                                                    cx,
                                                );
                                            }),
                                    ),
                            )
                            .child(match ext_in {
                                Some(ext_state) => div()
                                    .w(rems(19.5))
                                    .flex_shrink_0()
                                    .child(
                                        Input::new(ext_state)
                                            .id(SharedString::from(format!("cat-ext-{ix}")))
                                            .small()
                                            .aria_label(format!("{label} extensions")),
                                    )
                                    .into_any_element(),
                                None => div()
                                    .w(rems(19.5))
                                    .flex_shrink_0()
                                    .px_2()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("All other file types")
                                    .into_any_element(),
                            })
                    }))
                    .when_some(current_error, |col, err| {
                        col.child(div().text_xs().text_color(cx.theme().danger).child(err))
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        Button::new("cat-reset")
                            .outline()
                            .small()
                            .label("Reset categories")
                            .on_click(move |_, window, cx| {
                                let defaults = CategoryFolders::default();
                                let rules = [
                                    &defaults.videos,
                                    &defaults.music,
                                    &defaults.archives,
                                    &defaults.programs,
                                    &defaults.documents,
                                    &defaults.other,
                                ];
                                for (row, rule) in rows_for_reset.iter().zip(rules) {
                                    let folder = rule.folder.clone();
                                    row.folder.update(cx, |s, cx| s.set_value(folder, window, cx));
                                    if let Some(ext_in) = &row.extensions {
                                        let csv = format_extensions_csv(&rule.extensions);
                                        ext_in.update(cx, |s, cx| s.set_value(csv, window, cx));
                                    }
                                }
                                err_for_reset.update(cx, |e, cx| {
                                    *e = None;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("cat-cancel").label("Cancel").on_click(
                                |_, window, cx| {
                                    window.close_dialog(cx);
                                },
                            ))
                            .child(
                                Button::new("cat-save")
                                    .primary()
                                    .label("Save")
                                    .on_click(move |_, window, cx| {
                                        let read_rule = |ix: usize| -> CategoryFolderRule {
                                            let folder =
                                                rows_for_save[ix].folder.read(cx).value().trim().to_string();
                                            let extensions = rows_for_save[ix]
                                                .extensions
                                                .as_ref()
                                                .map(|e| parse_extensions_csv(&e.read(cx).value()))
                                                .unwrap_or_default();
                                            CategoryFolderRule { folder, extensions }
                                        };
                                        let updated = CategoryFolders {
                                            videos: read_rule(0),
                                            music: read_rule(1),
                                            archives: read_rule(2),
                                            programs: read_rule(3),
                                            documents: read_rule(4),
                                            other: read_rule(5),
                                        };
                                        if let Err(err) = updated.validate() {
                                            err_for_save.update(cx, |slot, cx| {
                                                *slot = Some(err.to_string());
                                                cx.notify();
                                            });
                                            return;
                                        }
                                        let _ = shell_for_save.update(cx, |shell, cx| {
                                            shell.mutate_and_save_settings(
                                                |s| *s.general.category_folders = updated.clone(),
                                                cx,
                                            );
                                        });
                                        window.close_dialog(cx);
                                    }),
                            ),
                    ),
            )
    });
}

pub fn open_connections_dialog(shell: &AppShell, window: &mut Window, cx: &mut Context<AppShell>) {
    let general = shell.effective_settings(cx).general;
    let shell_weak = cx.entity().downgrade();

    let max_conn_input = cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder("8");
        s.set_value(general.max_connections.to_string(), window, cx);
        s
    });
    let spawn_mode = cx.new(|_| general.spawn_mode);
    let error_msg: Entity<Option<String>> = cx.new(|_| None);
    let initial_focus = Cell::new(true);

    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            max_conn_input.focus_handle(cx).focus(window, cx);
        }
        let mode = *spawn_mode.read(cx);
        let err = error_msg.read(cx).clone();
        let mode_all = spawn_mode.clone();
        let mode_one = spawn_mode.clone();
        let conn_for_save = max_conn_input.clone();
        let mode_for_save = spawn_mode.clone();
        let err_for_save = error_msg.clone();
        let shell_for_save = shell_weak.clone();

        dialog
            .centered()
            .width(px(420.0))
            .title("Connections per file")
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
                                    .child(format!(
                                        "Max connections ({MIN_CONNECTIONS}-{MAX_CONNECTIONS})"
                                    )),
                            )
                            .child(
                                Input::new(&max_conn_input)
                                    .small()
                                    .aria_label("Max connections"),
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
                                    .child("Segment startup strategy"),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new("spawn-all")
                                            .outline()
                                            .small()
                                            .label("All at once")
                                            .when(mode == SpawnMode::AllAtOnce, |b| {
                                                b.border_color(cx.theme().primary)
                                            })
                                            .on_click(move |_, _, cx| {
                                                mode_all.update(cx, |m, cx| {
                                                    *m = SpawnMode::AllAtOnce;
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .child(
                                        Button::new("spawn-one")
                                            .outline()
                                            .small()
                                            .label("One by one")
                                            .when(mode == SpawnMode::OneByOne, |b| {
                                                b.border_color(cx.theme().primary)
                                            })
                                            .on_click(move |_, _, cx| {
                                                mode_one.update(cx, |m, cx| {
                                                    *m = SpawnMode::OneByOne;
                                                    cx.notify();
                                                });
                                            }),
                                    ),
                            ),
                    )
                    .when_some(err, |col, msg| {
                        col.child(div().text_xs().text_color(cx.theme().danger).child(msg))
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("conn-cancel").label("Cancel").on_click(
                        |_, window, cx| {
                            window.close_dialog(cx);
                        },
                    ))
                    .child(
                        Button::new("conn-save")
                            .primary()
                            .label("Save")
                            .on_click(move |_, window, cx| {
                                let raw = conn_for_save.read(cx).value().trim().to_string();
                                let Ok(parsed) = raw.parse::<u8>() else {
                                    err_for_save.update(cx, |slot, cx| {
                                        *slot = Some(format!(
                                            "Enter a number between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}."
                                        ));
                                        cx.notify();
                                    });
                                    return;
                                };
                                if !(MIN_CONNECTIONS..=MAX_CONNECTIONS).contains(&parsed) {
                                    err_for_save.update(cx, |slot, cx| {
                                        *slot = Some(format!(
                                            "Connections must be between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}."
                                        ));
                                        cx.notify();
                                    });
                                    return;
                                }
                                let next_mode = *mode_for_save.read(cx);
                                let _ = shell_for_save.update(cx, |shell, cx| {
                                    shell.mutate_and_save_settings(
                                        |s| {
                                            s.general.max_connections = parsed;
                                            s.general.spawn_mode = next_mode;
                                        },
                                        cx,
                                    );
                                });
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}

pub fn open_speed_queue_dialog(shell: &AppShell, window: &mut Window, cx: &mut Context<AppShell>) {
    let general = shell.effective_settings(cx).general;
    let shell_weak = cx.entity().downgrade();

    let speed_input = cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder("0 (unlimited)");
        s.set_value(general.bandwidth_limit_kbps.to_string(), window, cx);
        s
    });
    let concurrent_input = cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder("3");
        s.set_value(general.max_concurrent_downloads.to_string(), window, cx);
        s
    });
    let error_msg: Entity<Option<String>> = cx.new(|_| None);
    let initial_focus = Cell::new(true);

    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            speed_input.focus_handle(cx).focus(window, cx);
        }
        let err = error_msg.read(cx).clone();
        let speed_for_save = speed_input.clone();
        let conc_for_save = concurrent_input.clone();
        let err_for_save = error_msg.clone();
        let shell_for_save = shell_weak.clone();

        dialog
            .centered()
            .width(px(420.0))
            .title("Speed and queue")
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
                                    .child("Global speed limit (KB/s, 0 = unlimited)"),
                            )
                            .child(
                                Input::new(&speed_input)
                                    .small()
                                    .aria_label("Global speed limit in KB/s"),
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
                                    .child("Max concurrent downloads (1-16)"),
                            )
                            .child(
                                Input::new(&concurrent_input)
                                    .small()
                                    .aria_label("Max concurrent downloads"),
                            ),
                    )
                    .when_some(err, |col, msg| {
                        col.child(div().text_xs().text_color(cx.theme().danger).child(msg))
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("sq-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(Button::new("sq-save").primary().label("Save").on_click(
                        move |_, window, cx| {
                            let raw_speed = speed_for_save.read(cx).value().trim().to_string();
                            let Ok(kbps) = raw_speed.parse::<u64>() else {
                                err_for_save.update(cx, |slot, cx| {
                                    *slot = Some(
                                        "Speed limit must be a non-negative integer in KB/s."
                                            .to_string(),
                                    );
                                    cx.notify();
                                });
                                return;
                            };
                            let raw_conc = conc_for_save.read(cx).value().trim().to_string();
                            let Ok(conc) = raw_conc.parse::<u8>() else {
                                err_for_save.update(cx, |slot, cx| {
                                    *slot = Some(
                                        "Max concurrent downloads must be between 1 and 16."
                                            .to_string(),
                                    );
                                    cx.notify();
                                });
                                return;
                            };
                            if !(1..=16).contains(&conc) {
                                err_for_save.update(cx, |slot, cx| {
                                    *slot = Some(
                                        "Max concurrent downloads must be between 1 and 16."
                                            .to_string(),
                                    );
                                    cx.notify();
                                });
                                return;
                            }
                            let _ = shell_for_save.update(cx, |shell, cx| {
                                shell.mutate_and_save_settings(
                                    |s| {
                                        s.general.bandwidth_limit_kbps = kbps;
                                        s.general.max_concurrent_downloads = conc;
                                    },
                                    cx,
                                );
                            });
                            window.close_dialog(cx);
                        },
                    )),
            )
    });
}

pub fn open_user_agent_dialog(shell: &AppShell, window: &mut Window, cx: &mut Context<AppShell>) {
    let general = shell.effective_settings(cx).general;
    let shell_weak = cx.entity().downgrade();

    let ua_input = cx.new(|cx| {
        let mut s =
            InputState::new(window, cx).placeholder(rustdownload_core::config::DEFAULT_USER_AGENT);
        s.set_value(general.default_ua.clone(), window, cx);
        s
    });
    let force_ua = cx.new(|_| general.force_default_ua);
    let error_msg: Entity<Option<String>> = cx.new(|_| None);
    let initial_focus = Cell::new(true);

    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            ua_input.focus_handle(cx).focus(window, cx);
        }
        let forced = *force_ua.read(cx);
        let err = error_msg.read(cx).clone();
        let force_toggle = force_ua.clone();
        let ua_for_save = ua_input.clone();
        let force_for_save = force_ua.clone();
        let err_for_save = error_msg.clone();
        let shell_for_save = shell_weak.clone();

        dialog
            .centered()
            .width(px(460.0))
            .title("Default User-Agent")
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        Input::new(&ua_input)
                            .small()
                            .aria_label("Default User-Agent"),
                    )
                    .child(
                        Checkbox::new("force-default-ua")
                            .checked(forced)
                            .label("Override browser extension User-Agent for all downloads")
                            .on_change(move |next, _, cx| {
                                force_toggle.update(cx, |slot, cx| {
                                    *slot = *next;
                                    cx.notify();
                                });
                            }),
                    )
                    .when_some(err, |col, msg| {
                        col.child(div().text_xs().text_color(cx.theme().danger).child(msg))
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("ua-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(Button::new("ua-save").primary().label("Save").on_click(
                        move |_, window, cx| {
                            let next_ua = ua_for_save.read(cx).value().trim().to_string();
                            let next_force = *force_for_save.read(cx);
                            let mut probe = rustdownload_core::Settings::default();
                            probe.general.default_ua = next_ua.clone();
                            if let Err(err) = probe.general.validate() {
                                err_for_save.update(cx, |slot, cx| {
                                    *slot = Some(err.to_string());
                                    cx.notify();
                                });
                                return;
                            }
                            let _ = shell_for_save.update(cx, |shell, cx| {
                                shell.mutate_and_save_settings(
                                    |s| {
                                        s.general.default_ua = next_ua.clone();
                                        s.general.force_default_ua = next_force;
                                    },
                                    cx,
                                );
                            });
                            window.close_dialog(cx);
                        },
                    )),
            )
    });
}

pub fn open_proxy_dialog(shell: &AppShell, window: &mut Window, cx: &mut Context<AppShell>) {
    let proxy = shell.effective_settings(cx).proxy;
    let shell_weak = cx.entity().downgrade();

    let mode_state = cx.new(|_| proxy.mode);
    let host_input = cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder("127.0.0.1");
        s.set_value(proxy.host.clone(), window, cx);
        s
    });
    let port_input = cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder("8080");
        if proxy.port > 0 {
            s.set_value(proxy.port.to_string(), window, cx);
        }
        s
    });
    let user_input = cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder("Optional");
        if let Some(auth) = &proxy.auth {
            s.set_value(auth.username.clone(), window, cx);
        }
        s
    });
    let pass_input = cx.new(|cx| {
        let mut s = InputState::new(window, cx)
            .placeholder("Optional")
            .masked(true);
        if let Some(auth) = &proxy.auth {
            s.set_value(auth.password.clone(), window, cx);
        }
        s
    });
    let error_msg: Entity<Option<String>> = cx.new(|_| None);

    window.open_dialog(cx, move |dialog, _window, cx| {
        let mode = *mode_state.read(cx);
        let err = error_msg.read(cx).clone();
        let mode_for_save = mode_state.clone();
        let host_for_save = host_input.clone();
        let port_for_save = port_input.clone();
        let user_for_save = user_input.clone();
        let pass_for_save = pass_input.clone();
        let err_for_save = error_msg.clone();
        let shell_for_save = shell_weak.clone();

        let mode_btn = |id: &'static str, label: &'static str, target: ProxyMode| {
            let state = mode_state.clone();
            Button::new(id)
                .outline()
                .small()
                .label(label)
                .when(mode == target, |b| b.border_color(cx.theme().primary))
                .on_click(move |_, _, cx| {
                    state.update(cx, |m, cx| {
                        *m = target;
                        cx.notify();
                    });
                })
        };

        dialog
            .centered()
            .width(px(460.0))
            .title("Proxy server")
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(mode_btn("proxy-none", "None", ProxyMode::None))
                            .child(mode_btn("proxy-http", "HTTP", ProxyMode::Http))
                            .child(mode_btn("proxy-socks5", "SOCKS5", ProxyMode::Socks5)),
                    )
                    .when(mode != ProxyMode::None, |col| {
                        col.child(
                            h_flex()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("Host"),
                                        )
                                        .child(
                                            Input::new(&host_input)
                                                .small()
                                                .aria_label("Proxy host"),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .w(rems(6.5))
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("Port"),
                                        )
                                        .child(
                                            Input::new(&port_input)
                                                .small()
                                                .aria_label("Proxy port"),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("Username"),
                                        )
                                        .child(
                                            Input::new(&user_input)
                                                .small()
                                                .aria_label("Proxy username"),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("Password"),
                                        )
                                        .child(
                                            Input::new(&pass_input)
                                                .small()
                                                .aria_label("Proxy password"),
                                        ),
                                ),
                        )
                    })
                    .when_some(err, |col, msg| {
                        col.child(div().text_xs().text_color(cx.theme().danger).child(msg))
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("proxy-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(Button::new("proxy-save").primary().label("Save").on_click(
                        move |_, window, cx| {
                            let chosen_mode = *mode_for_save.read(cx);
                            let next_proxy = if chosen_mode == ProxyMode::None {
                                ProxySettings::default()
                            } else {
                                let host = host_for_save.read(cx).value().trim().to_string();
                                let port_raw = port_for_save.read(cx).value().trim().to_string();
                                let Ok(port) = port_raw.parse::<u16>() else {
                                    err_for_save.update(cx, |slot, cx| {
                                        *slot = Some(
                                            "Port must be a number between 1 and 65535."
                                                .to_string(),
                                        );
                                        cx.notify();
                                    });
                                    return;
                                };
                                let user = user_for_save.read(cx).value().trim().to_string();
                                let pass = pass_for_save.read(cx).value().to_string();
                                let auth = if user.is_empty() && pass.is_empty() {
                                    None
                                } else {
                                    Some(ProxyAuth {
                                        username: user,
                                        password: pass,
                                    })
                                };
                                ProxySettings {
                                    mode: chosen_mode,
                                    host,
                                    port,
                                    auth,
                                }
                            };
                            if let Err(err) = next_proxy.validate() {
                                err_for_save.update(cx, |slot, cx| {
                                    *slot = Some(err.to_string());
                                    cx.notify();
                                });
                                return;
                            }
                            let _ = shell_for_save.update(cx, |shell, cx| {
                                shell
                                    .mutate_and_save_settings(|s| s.proxy = next_proxy.clone(), cx);
                            });
                            window.close_dialog(cx);
                        },
                    )),
            )
    });
}

pub fn open_reset_defaults_dialog(
    _shell: &AppShell,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    let shell_weak = cx.entity().downgrade();

    window.open_dialog(cx, move |dialog, _window, cx| {
        let shell_for_reset = shell_weak.clone();
        dialog
            .centered()
            .width(px(440.0))
            .title("Reset settings to defaults?")
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Resets download folders, category mappings, connection limits, proxy, and notification preferences to defaults. Browser extension pairing and daemon identity are preserved.",
                    ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("reset-cancel").label("Cancel").on_click(
                        |_, window, cx| {
                            window.close_dialog(cx);
                        },
                    ))
                    .child(
                        Button::new("reset-confirm")
                            .danger()
                            .label("Reset")
                            .on_click(move |_, window, cx| {
                                let _ = shell_for_reset.update(cx, |shell, cx| {
                                    shell.reset_settings_to_defaults(window, cx);
                                });
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}
