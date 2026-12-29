use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, BitsetIter, Button, CallbackAction, EventControllerKey, FilterChange, Label,
    PopoverMenu, PropagationPhase, Shortcut, ShortcutController, ShortcutScope, ShortcutTrigger,
    SorterChange, StringObject, Window,
};
use lindm_client::{
    apply_never_show_completion_dialog, clipboard_download_url, detect_newly_started_ids,
    filter_view_ids, format_batch_status, format_pairing_banner_label, format_speed,
    is_pausable_status, is_resumable_status, parent_folder, persist_disable_completion_dialog,
    redownload_request, sanitize_disconnect_message, save_ui_layout, sort_option_column,
    sort_option_index, DaemonClient, DaemonEvent, DownloadItem, DownloadView, PairingRequest,
    QueueFilter, RemoveMode, SelectionSummary, SettingsTab, SortColumn, SortDirection,
    PAIRING_APPROVE_DELAY, PAIRING_BANNER_TTL,
};
use lindm_core::PersistedStatus;
use tokio::sync::{mpsc, watch};

use crate::settings_dialog::build_inline_settings_view;
use crate::tray::{
    open_http_url, send_completion_notification, spawn_tray, LindmTray, TrayCommand,
};

use super::dialogs::show_completion_dialog;
use super::sidebar::filter_icon_name;
use super::{
    apply_sort_dir_a11y, bring_window_to_front, copy_to_clipboard, is_editable_focused,
    is_focus_inside_list_row, open_path_async, schedule_layout_save,
    should_send_completion_notification, sort_dir_icon, spawn_rt_local, FooterConnection,
    UiController, LINUX_UPDATE_COMMAND, STATUS_TRANSIENT_TTL,
};

impl UiController {
    pub(super) fn wire_signals(self: &Rc<Self>, drawer_close: &Button, search_close_btn: &Button) {
        {
            let ctrl = self.clone();
            self.window.connect_close_request(move |win| {
                if ctrl.tray_online.load(Ordering::Acquire) {
                    win.set_visible(false);
                    glib::Propagation::Stop
                } else {
                    ctrl.quit_ui();
                    glib::Propagation::Proceed
                }
            });
        }

        // Responsive rail collapse when window width <= 780px
        {
            let ctrl_w = Rc::downgrade(self);
            self.window.connect_realize(move |win| {
                if let Some(surface) = win.surface() {
                    let cw = ctrl_w.clone();
                    surface.connect_width_notify(move |s| {
                        if let Some(ctrl) = cw.upgrade() {
                            ctrl.sync_rail_for_window_width(s.width());
                        }
                    });
                }
            });
        }
        {
            let ctrl = self.clone();
            self.rail_toggle_btn.connect_clicked(move |_| {
                let next = !ctrl.rail_is_compact.get();
                ctrl.rail_manual_compact.set(Some(next));
                ctrl.set_rail_compact(next);
            });
        }

        // Queue filter rail buttons
        for (idx, filter) in QueueFilter::ALL.iter().enumerate() {
            let ctrl = self.clone();
            let filter = *filter;
            self.nav_buttons[idx].button.connect_toggled(move |btn| {
                if btn.is_active() {
                    ctrl.set_queue_filter(filter);
                }
            });
            let ctrl_click = self.clone();
            self.nav_buttons[idx].button.connect_clicked(move |_| {
                if ctrl_click.is_settings_open() {
                    ctrl_click.set_queue_filter(filter);
                }
            });
        }

        // Settings rail button (returning via sidebar filters or Escape)
        {
            let ctrl = self.clone();
            self.settings_nav_btn.connect_toggled(move |btn| {
                if btn.is_active() {
                    if !ctrl.is_settings_open() {
                        ctrl.open_settings_on_tab(SettingsTab::General);
                    }
                } else if ctrl.is_settings_open() {
                    ctrl.close_inline_settings();
                }
            });
        }
        // Contextual Disconnected Retry action
        {
            let ctrl = self.clone();
            self.conn_retry_btn.connect_clicked(move |_| {
                ctrl.retry_daemon_connection();
            });
        }
        // Sync transitions when desktop reduced-motion (gtk-enable-animations) toggles
        if let Some(settings) = gtk4::Settings::default() {
            let ctrl_w = Rc::downgrade(self);
            let id = settings.connect_gtk_enable_animations_notify(move |s| {
                if let Some(ctrl) = ctrl_w.upgrade() {
                    ctrl.sync_animations(s.is_gtk_enable_animations());
                }
            });
            let settings_drop = RefCell::new(Some((settings, id)));
            self.window.connect_destroy(move |_| {
                if let Some((s, hid)) = settings_drop.borrow_mut().take() {
                    s.disconnect(hid);
                }
            });
        }

        // Sort dropdown & direction button
        {
            let ctrl = self.clone();
            self.sort_dropdown.connect_selected_notify(move |dd| {
                if ctrl.suppress_sort_save.get() {
                    return;
                }
                let next_col = sort_option_column(dd.selected() as usize);
                let next_dir = next_col.default_direction();
                ctrl.apply_sort_selection(next_col, next_dir, true);
            });
        }
        {
            let ctrl = self.clone();
            self.sort_dir_btn.connect_clicked(move |_| {
                let (col, dir) = {
                    let prefs = ctrl.layout_prefs.borrow();
                    (prefs.sort_column, prefs.sort_direction.toggle())
                };
                ctrl.apply_sort_selection(col, dir, true);
            });
        }

        {
            let ctrl = self.clone();
            self.selection_model
                .connect_selection_changed(move |_, _, _| {
                    ctrl.sync_selected_ids_from_selection();
                });
        }
        {
            let ctrl = self.clone();
            self.selection_model
                .connect_items_changed(move |_, _, _, _| {
                    ctrl.sync_selected_ids_from_selection();
                    ctrl.update_search_and_empty_state();
                });
        }

        {
            let ctrl = self.clone();
            self.list_view.connect_activate(move |_, pos| {
                if let Some(so) = ctrl
                    .selection_model
                    .item(pos)
                    .and_downcast::<StringObject>()
                {
                    let id = so.string().to_string();
                    let status = ctrl.model.borrow().get(&id).map(|v| v.item.status);
                    if matches!(
                        status,
                        Some(
                            PersistedStatus::Downloading
                                | PersistedStatus::Paused
                                | PersistedStatus::Queued
                                | PersistedStatus::Failed
                        )
                    ) {
                        ctrl.open_or_focus_progress_window(&id);
                    } else {
                        ctrl.open_properties_dialog(&id);
                    }
                }
            });
        }

        // Per-row primary quick action (Pause / Resume / Open Folder)
        {
            let ctrl_w = Rc::downgrade(self);
            *self.row_quick_action_cb.borrow_mut() = Some(Rc::new(move |id: String| {
                let Some(ctrl) = ctrl_w.upgrade() else {
                    return;
                };
                let item_opt = ctrl.model.borrow().get(&id).map(|v| v.item.clone());
                let Some(item) = item_opt else {
                    return;
                };
                match item.status {
                    PersistedStatus::Downloading | PersistedStatus::Queued => {
                        ctrl.run_single_pause_resume(&id, true);
                    }
                    PersistedStatus::Paused | PersistedStatus::Failed => {
                        ctrl.run_single_pause_resume(&id, false);
                    }
                    PersistedStatus::Completed if !item.file_missing => {
                        open_path_async(&ctrl.rt, parent_folder(&item.dest_path).to_path_buf());
                    }
                    PersistedStatus::Completed => {}
                }
            }));
        }

        {
            let ctrl = self.clone();
            self.search_entry
                .connect_changed(move |_| ctrl.apply_search_filter());
        }
        {
            let ctrl = self.clone();
            self.search_entry
                .connect_stop_search(move |_| ctrl.close_search_bar());
        }
        {
            let ctrl = self.clone();
            search_close_btn.connect_clicked(move |_| ctrl.close_search_bar());
        }
        {
            let ctrl = self.clone();
            self.empty_action_btn
                .connect_clicked(move |_| ctrl.open_add_url_dialog(None));
        }
        {
            let ctrl = self.clone();
            self.empty_clear_btn.connect_clicked(move |_| {
                ctrl.search_entry.set_text("");
                if ctrl.active_filter.get() != QueueFilter::All {
                    ctrl.nav_buttons[0].button.set_active(true);
                }
                ctrl.list_view.grab_focus();
            });
        }

        {
            let ctrl = self.clone();
            self.search_btn.connect_toggled(move |btn| {
                let open = btn.is_active();
                ctrl.search_revealer.set_reveal_child(open);
                if open {
                    ctrl.focus_search_entry();
                } else {
                    ctrl.search_entry.set_text("");
                    ctrl.list_view.grab_focus();
                }
            });
        }

        {
            let ctrl = self.clone();
            self.details_btn.connect_toggled(move |btn| {
                ctrl.drawer_revealer.set_reveal_child(btn.is_active());
                if btn.is_active() {
                    ctrl.refresh_drawer();
                }
            });
        }
        {
            let details_btn = self.details_btn.clone();
            drawer_close.connect_clicked(move |_| {
                details_btn.set_active(false);
            });
        }

        {
            let ctrl = self.clone();
            self.add_btn
                .connect_clicked(move |_| ctrl.open_add_url_dialog(None));
        }
        {
            let ctrl = self.clone();
            self.pause_btn
                .connect_clicked(move |_| ctrl.run_batch_action(true));
        }
        {
            let ctrl = self.clone();
            self.resume_btn
                .connect_clicked(move |_| ctrl.run_batch_action(false));
        }
        {
            let ctrl = self.clone();
            self.delete_btn.connect_clicked(move |_| {
                ctrl.open_delete_confirm_dialog(RemoveMode::RemoveFromList)
            });
        }
        {
            let ctrl = self.clone();
            self.update_copy_btn.connect_clicked(move |btn| {
                if copy_to_clipboard(LINUX_UPDATE_COMMAND) {
                    btn.set_label("Copied");
                    ctrl.set_transient_status("Update command copied to clipboard");
                    let btn_reset = btn.downgrade();
                    glib::timeout_add_local_once(Duration::from_secs(2), move || {
                        if let Some(b) = btn_reset.upgrade() {
                            b.set_label("Copy Update Command");
                        }
                    });
                }
            });
        }
        {
            let ctrl = self.clone();
            self.update_release_btn.connect_clicked(move |_| {
                if let Some((_, url)) = ctrl.pending_update.borrow().as_ref() {
                    let target = url.clone();
                    ctrl.rt.spawn(async move {
                        open_http_url(&target).await;
                    });
                }
            });
        }
        {
            let ctrl = self.clone();
            self.update_dismiss_btn
                .connect_clicked(move |_| ctrl.dismiss_update_banner());
        }
        {
            let ctrl = self.clone();
            self.pair_approve_btn
                .connect_clicked(move |_| ctrl.respond_to_pairing(true));
        }
        {
            let ctrl = self.clone();
            self.pair_deny_btn
                .connect_clicked(move |_| ctrl.respond_to_pairing(false));
        }

        self.wire_context_menu();
        self.wire_shortcuts();
    }

    pub(super) fn apply_sort_selection(
        &self,
        sort_col: SortColumn,
        sort_dir: SortDirection,
        persist: bool,
    ) {
        let changed = {
            let mut prefs = self.layout_prefs.borrow_mut();
            if prefs.sort_column != sort_col || prefs.sort_direction != sort_dir {
                prefs.sort_column = sort_col;
                prefs.sort_direction = sort_dir;
                true
            } else {
                false
            }
        };
        self.suppress_sort_save.set(true);
        self.sort_dropdown
            .set_selected(sort_option_index(sort_col) as u32);
        self.suppress_sort_save.set(false);
        self.sort_dir_btn.set_icon_name(sort_dir_icon(sort_dir));
        apply_sort_dir_a11y(&self.sort_dir_btn, sort_dir);
        self.model.borrow_mut().set_sort(sort_col, sort_dir);
        self.custom_sorter.changed(SorterChange::Different);
        if changed && persist {
            schedule_layout_save(
                self.endpoint.config_dir.clone(),
                self.layout_prefs.clone(),
                self.layout_save_source.clone(),
            );
        }
    }

    pub(super) fn wire_context_menu(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let add_act = |name: &str, f: fn(&Rc<Self>)| {
            let act = gio::SimpleAction::new(name, None);
            let ctrl = self.clone();
            act.connect_activate(move |_, _| f(&ctrl));
            group.add_action(&act);
            act
        };
        let act_pause = add_act("pause", |c| c.run_batch_action(true));
        let act_resume = add_act("resume", |c| c.run_batch_action(false));
        let act_open_file = add_act("open_file", |c| c.open_selected_path(false));
        let act_open_folder = add_act("open_folder", |c| c.open_selected_path(true));
        let act_copy_url = add_act("copy_url", |c| c.copy_selected_url());
        let act_redownload = add_act("redownload", |c| c.redownload_selected());
        let act_show_progress = add_act("show_progress", |c| {
            let id = {
                let ids = c.selected_ids.borrow();
                (ids.len() == 1).then(|| ids[0].clone())
            };
            if let Some(id) = id {
                c.open_or_focus_progress_window(&id);
            }
        });
        let act_properties = add_act("properties", |c| {
            let id = {
                let ids = c.selected_ids.borrow();
                (ids.len() == 1).then(|| ids[0].clone())
            };
            if let Some(id) = id {
                c.open_properties_dialog(&id);
            }
        });
        let act_inspect = add_act("inspect_segments", |c| {
            c.details_btn.set_active(true);
            c.drawer_revealer.set_reveal_child(true);
            c.refresh_drawer();
        });
        let act_remove_list = add_act("remove_list", |c| {
            c.open_delete_confirm_dialog(RemoveMode::RemoveFromList)
        });
        let act_delete_file_only = add_act("delete_file_only", |c| {
            c.open_delete_confirm_dialog(RemoveMode::DeleteFileKeepHistory)
        });
        let act_remove_and_delete = add_act("remove_and_delete", |c| {
            c.open_delete_confirm_dialog(RemoveMode::RemoveAndDeleteFile)
        });
        self.list_view.insert_action_group("row", Some(&group));

        let menu = gio::Menu::new();
        for section in [
            &[
                ("Show Progress Window", "row.show_progress"),
                ("Pause", "row.pause"),
                ("Resume", "row.resume"),
            ][..],
            &[
                ("Open File", "row.open_file"),
                ("Open Folder", "row.open_folder"),
                ("Copy URL", "row.copy_url"),
                ("Redownload", "row.redownload"),
                ("Inspect Segments", "row.inspect_segments"),
                ("Properties", "row.properties"),
            ],
            &[
                ("Remove from list", "row.remove_list"),
                ("Delete file (keep in history)", "row.delete_file_only"),
                ("Remove from list & delete file", "row.remove_and_delete"),
            ],
        ] {
            let sub = gio::Menu::new();
            for &(label, action) in section {
                sub.append(Some(label), Some(action));
            }
            menu.append_section(None, &sub);
        }

        let popover = PopoverMenu::from_model(Some(&menu));
        popover.set_parent(&self.list_view);
        popover.set_has_arrow(false);
        popover.set_halign(Align::Start);
        let pop_destroy = popover.clone();
        self.list_view
            .connect_destroy(move |_| pop_destroy.unparent());

        let ctrl_weak = Rc::downgrade(self);
        *self.context_menu_cb.borrow_mut() = Some(Rc::new(move |pos: u32, x: i32, y: i32| {
            let Some(ctrl) = ctrl_weak.upgrade() else {
                return;
            };
            if !ctrl.selection_model.is_selected(pos) {
                ctrl.selection_model.select_item(pos, true);
            }
            let s = ctrl.selection_summary();
            let single = s.total == 1;
            let single_non_completed = single && s.completed == 0;
            act_show_progress.set_enabled(single_non_completed);
            act_pause.set_enabled(s.pausable > 0);
            act_resume.set_enabled(s.resumable > 0);
            act_open_file.set_enabled(s.single_openable);
            act_open_folder.set_enabled(single);
            act_copy_url.set_enabled(single);
            act_redownload.set_enabled(s.single_redownloadable);
            act_inspect.set_enabled(single);
            act_properties.set_enabled(single);
            act_remove_list.set_enabled(s.total > 0);
            act_delete_file_only.set_enabled(s.completed_present > 0);
            act_remove_and_delete.set_enabled(s.completed_present > 0);
            popover.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
            popover.popup();
        }));
    }

    pub(super) fn open_context_menu_for_selection(&self) -> bool {
        let bitset = self.selection_model.selection();
        if bitset.is_empty() {
            return false;
        }
        let pos = bitset.minimum();
        let (x, y) = GtkWindowExt::focus(&self.window)
            .filter(|w| is_focus_inside_list_row(w, &self.list_view))
            .and_then(|w| {
                w.compute_point(
                    &self.list_view,
                    &gtk4::graphene::Point::new(24.0, (w.height() as f32) * 0.5),
                )
            })
            .map(|pt| (pt.x().max(0.0) as i32, pt.y().max(0.0) as i32))
            .unwrap_or((24, (self.list_view.height() / 2).max(32)));
        let handler = self.context_menu_cb.borrow().clone();
        if let Some(cb) = handler {
            cb(pos, x, y);
            true
        } else {
            false
        }
    }

    pub(super) fn wire_shortcuts(self: &Rc<Self>) {
        let sc = ShortcutController::new();
        sc.set_scope(ShortcutScope::Local);
        sc.set_propagation_phase(PropagationPhase::Bubble);

        let add = |trigger: &str, skip_editable: bool, f: fn(&Rc<Self>)| {
            let ctrl = self.clone();
            sc.add_shortcut(Shortcut::new(
                ShortcutTrigger::parse_string(trigger),
                Some(CallbackAction::new(move |_, _| {
                    if skip_editable && is_editable_focused(&ctrl.window) {
                        return glib::Propagation::Proceed;
                    }
                    f(&ctrl);
                    glib::Propagation::Stop
                })),
            ));
        };

        add("<Control>n", false, |c| c.open_add_url_dialog(None));
        add("<Control>v", true, |c| {
            if !c.is_settings_open() {
                c.paste_url_from_clipboard();
            }
        });
        add("<Control>f", false, |c| {
            if c.is_settings_open() {
                c.close_inline_settings();
            }
            c.search_btn.set_active(true);
            c.search_revealer.set_reveal_child(true);
            c.focus_search_entry();
        });
        add("<Control>i", false, |c| {
            if !c.is_settings_open() {
                c.details_btn.set_active(!c.details_btn.is_active());
            }
        });
        add("<Control>a", true, |c| {
            if !c.is_settings_open() {
                c.select_all_visible();
            }
        });
        add("<Control><Shift>a", true, |c| {
            if !c.is_settings_open() {
                c.selection_model.unselect_all();
            }
        });
        add("<Control>o", true, |c| {
            if !c.is_settings_open() && c.selected_ids.borrow().len() == 1 {
                c.open_selected_path(true);
            }
        });
        add("Delete", true, |c| {
            if !c.is_settings_open() && !c.selected_ids.borrow().is_empty() {
                c.open_delete_confirm_dialog(RemoveMode::RemoveFromList);
            }
        });
        add("<Shift>Delete", true, |c| {
            if !c.is_settings_open() && !c.selected_ids.borrow().is_empty() {
                c.open_delete_confirm_dialog(RemoveMode::RemoveAndDeleteFile);
            }
        });
        add("<Control>comma", false, |c| {
            if c.is_settings_open() {
                c.close_inline_settings();
            } else {
                c.open_settings_on_tab(SettingsTab::General);
            }
        });
        add("<Control>q", false, |c| c.quit_ui());

        let c = self.clone();
        sc.add_shortcut(Shortcut::new(
            ShortcutTrigger::parse_string("Escape"),
            Some(CallbackAction::new(move |_, _| {
                if c.is_settings_open() {
                    c.close_inline_settings();
                } else if c.search_revealer.reveals_child() {
                    c.close_search_bar();
                } else if !c.selected_ids.borrow().is_empty() {
                    c.selection_model.unselect_all();
                } else if c.details_btn.is_active() {
                    c.details_btn.set_active(false);
                } else {
                    return glib::Propagation::Proceed;
                }
                glib::Propagation::Stop
            })),
        ));
        self.window.add_controller(sc);

        let key_ctrl = EventControllerKey::new();
        key_ctrl.set_propagation_phase(PropagationPhase::Capture);
        let c = self.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let default_mods = mods & gtk4::accelerator_get_default_mod_mask();
            if key == gdk::Key::Menu && default_mods.is_empty()
                || key == gdk::Key::F10 && default_mods == gdk::ModifierType::SHIFT_MASK
            {
                let focused_in_row = GtkWindowExt::focus(&c.window)
                    .is_some_and(|w| is_focus_inside_list_row(&w, &c.list_view));
                return if focused_in_row && c.open_context_menu_for_selection() {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                };
            }
            if key != gdk::Key::space || !default_mods.is_empty() {
                return glib::Propagation::Proceed;
            }
            let focused_in_row = GtkWindowExt::focus(&c.window).is_some_and(|w| {
                !w.is::<gtk4::Editable>()
                    && !w.is::<Button>()
                    && is_focus_inside_list_row(&w, &c.list_view)
            });
            if !focused_in_row {
                return glib::Propagation::Proceed;
            }
            let s = c.selection_summary();
            if s.pausable > 0 {
                c.run_batch_action(true);
                glib::Propagation::Stop
            } else if s.resumable > 0 {
                c.run_batch_action(false);
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.list_view.add_controller(key_ctrl);
    }

    pub(super) fn quit_ui(&self) {
        if let Some(src) = self.layout_save_source.borrow_mut().take() {
            src.remove();
            let snapshot = *self.layout_prefs.borrow();
            let _ = save_ui_layout(&self.endpoint.config_dir, &snapshot);
        }
        let _ = self.tray_active_tx.borrow_mut().take();
        if let Some(handle) = self.tray_handle.borrow_mut().take() {
            self.rt.spawn(async move {
                handle.shutdown().await;
            });
        }
        let _ = self.hold_guard.borrow_mut().take();
        self.app.quit();
    }

    fn apply_status_style(lbl: &Label, is_error: bool) {
        if is_error {
            lbl.remove_css_class("dim-label");
            lbl.add_css_class("lindm-status-error");
        } else {
            lbl.remove_css_class("lindm-status-error");
            lbl.add_css_class("dim-label");
        }
    }

    pub(super) fn sync_connection_chrome(&self) {
        let conn = self.footer_conn.get();
        let in_settings = self.is_settings_open();
        self.header_connecting_box
            .set_visible(!in_settings && conn == FooterConnection::Connecting);
        if conn == FooterConnection::Disconnected {
            let text = match self.disconnected_reason.borrow().as_deref() {
                Some(reason) if !reason.is_empty() => format!("Disconnected: {reason}"),
                _ => "Disconnected from LinDM service".to_string(),
            };
            self.conn_error_label.set_text(&text);
            self.conn_revealer.set_reveal_child(true);
        } else {
            self.conn_revealer.set_reveal_child(false);
        }
    }

    pub(super) fn set_transient_status(&self, msg: &str) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        Self::apply_status_style(&self.toast_label, false);
        self.toast_label.set_text(msg);
        self.toast_revealer.set_reveal_child(!msg.is_empty());
        let gen_ref = self.status_generation.clone();
        let rev_w = self.toast_revealer.downgrade();
        let lbl_w = self.toast_label.downgrade();
        glib::timeout_add_local_once(STATUS_TRANSIENT_TTL, move || {
            if gen_ref.get() == next_gen {
                if let Some(rev) = rev_w.upgrade() {
                    rev.set_reveal_child(false);
                }
                if let Some(lbl) = lbl_w.upgrade() {
                    lbl.set_text("");
                }
            }
        });
    }

    pub(super) fn set_sticky_status(&self, msg: &str) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        Self::apply_status_style(&self.toast_label, false);
        self.toast_label.set_text(msg);
        self.toast_revealer.set_reveal_child(!msg.is_empty());
    }

    pub(super) fn set_error_status(&self, msg: &str) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        Self::apply_status_style(&self.toast_label, true);
        self.toast_label.set_text(msg);
        self.toast_revealer.set_reveal_child(!msg.is_empty());
    }

    pub(super) fn clear_status(&self) {
        let next_gen = self.status_generation.get().wrapping_add(1);
        self.status_generation.set(next_gen);
        self.toast_label.set_text("");
        self.toast_revealer.set_reveal_child(false);
    }

    pub(super) fn set_connection_disconnected(&self, reason: &str) {
        let sanitized = sanitize_disconnect_message(reason);
        *self.disconnected_reason.borrow_mut() = Some(sanitized);
        self.footer_conn.set(FooterConnection::Disconnected);
        self.conn_retry_btn.set_sensitive(true);
        self.sync_connection_chrome();
        self.update_search_and_empty_state();
    }

    pub(super) fn set_connection_connected(&self) {
        *self.disconnected_reason.borrow_mut() = None;
        self.footer_conn.set(FooterConnection::Ready);
        self.conn_retry_btn.set_sensitive(true);
        self.sync_connection_chrome();
        self.clear_status();
        self.update_search_and_empty_state();
    }

    pub(super) fn retry_daemon_connection(self: &Rc<Self>) {
        self.conn_retry_btn.set_sensitive(false);
        self.footer_conn.set(FooterConnection::Connecting);
        self.sync_connection_chrome();
        let endpoint = self.endpoint.clone();
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { DaemonClient::connect_or_spawn(endpoint).await },
            move |res| match res {
                Ok(Ok(client)) => {
                    *ctrl.client.borrow_mut() = Some(client);
                    ctrl.set_connection_connected();
                    ctrl.refresh_downloads_async();
                }
                Ok(Err(err)) => {
                    ctrl.set_connection_disconnected(&err.to_string());
                }
                Err(err) => {
                    ctrl.set_connection_disconnected(&err.to_string());
                }
            },
        );
    }

    pub(super) fn refresh_footer_speed(&self) {
        let (active, speed_bps) = {
            let model = self.model.borrow();
            (model.active_count(), model.aggregate_speed_bps())
        };
        let show = !self.is_settings_open() && (active > 0 || speed_bps > 0);
        if show {
            if speed_bps > 0 {
                let speed_txt = format!("↓ {}", format_speed(speed_bps));
                if self.header_speed_label.text().as_str() != speed_txt {
                    self.header_speed_label.set_text(&speed_txt);
                }
                self.header_speed_label.set_visible(true);
            } else {
                self.header_speed_label.set_visible(false);
            }
            if active > 0 {
                let active_txt = if speed_bps > 0 {
                    format!("· {active} active")
                } else {
                    format!("{active} active")
                };
                if self.header_active_label.text().as_str() != active_txt {
                    self.header_active_label.set_text(&active_txt);
                }
                self.header_active_label.set_visible(true);
            } else {
                self.header_active_label.set_visible(false);
            }
            self.header_throughput_box.set_visible(true);
        } else {
            self.header_speed_label.set_text("");
            self.header_active_label.set_text("");
            self.header_throughput_box.set_visible(false);
        }
    }

    pub(super) fn refresh_status_counts(&self) {
        self.refresh_footer_speed();
        self.refresh_queue_counts();
    }

    pub(super) fn focus_search_entry(&self) {
        let entry_w = self.search_entry.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(entry) = entry_w.upgrade() {
                entry.grab_focus();
                entry.select_region(0, -1);
            }
        });
    }

    pub(super) fn close_search_bar(&self) {
        self.search_entry.set_text("");
        self.search_btn.set_active(false);
        self.search_revealer.set_reveal_child(false);
        self.list_view.grab_focus();
    }

    pub(super) fn sync_selected_ids_from_selection(&self) {
        let bitset = self.selection_model.selection();
        let mut ids = Vec::with_capacity(bitset.size() as usize);
        if let Some((iter, first)) = BitsetIter::init_first(&bitset) {
            if let Some(so) = self
                .selection_model
                .item(first)
                .and_downcast::<StringObject>()
            {
                ids.push(so.string().to_string());
            }
            for pos in iter {
                if let Some(so) = self
                    .selection_model
                    .item(pos)
                    .and_downcast::<StringObject>()
                {
                    ids.push(so.string().to_string());
                }
            }
        }
        *self.selected_ids.borrow_mut() = ids;
        self.refresh_toolbar_sensitivity();
        self.refresh_status_counts();
        self.refresh_drawer();
    }

    pub(super) fn select_id_if_visible(&self, id: &str) {
        let n = self.selection_model.n_items();
        for pos in 0..n {
            if let Some(so) = self
                .selection_model
                .item(pos)
                .and_downcast::<StringObject>()
            {
                if so.string() == id {
                    self.selection_model.select_item(pos, true);
                    return;
                }
            }
        }
    }

    pub(super) fn re_sort_table(&self) {
        self.custom_sorter.changed(SorterChange::Different);
    }

    pub(super) fn paste_url_from_clipboard(self: &Rc<Self>) {
        let Some(display) = gdk::Display::default() else {
            return;
        };
        let ctrl = self.clone();
        display
            .clipboard()
            .read_text_async(gio::Cancellable::NONE, move |res| {
                if let Ok(Some(text)) = res {
                    if let Some(url) = clipboard_download_url(&text) {
                        ctrl.open_add_url_dialog(Some(url));
                    }
                }
            });
    }

    pub(super) fn open_selected_path(&self, open_folder: bool) {
        let ids = self.selected_ids.borrow();
        if ids.len() != 1 {
            return;
        }
        let Some(item) = self.model.borrow().get(&ids[0]).map(|v| v.item.clone()) else {
            return;
        };
        if !open_folder && (item.status != PersistedStatus::Completed || item.file_missing) {
            return;
        }
        let path = if open_folder {
            parent_folder(&item.dest_path).to_path_buf()
        } else {
            item.dest_path
        };
        open_path_async(&self.rt, path);
    }

    pub(super) fn copy_selected_url(&self) {
        let ids = self.selected_ids.borrow();
        if ids.len() != 1 {
            return;
        }
        let Some(url) = self.model.borrow().get(&ids[0]).map(|v| v.item.url.clone()) else {
            return;
        };
        if copy_to_clipboard(&url) {
            self.set_transient_status("URL copied to clipboard");
        }
    }

    pub(super) fn redownload_selected(self: &Rc<Self>) {
        let item = {
            let ids = self.selected_ids.borrow();
            if ids.len() != 1 {
                return;
            }
            self.model.borrow().get(&ids[0]).map(|v| v.item.clone())
        };
        let Some(item) = item else {
            return;
        };
        let Some(client) = self.client.borrow().clone() else {
            self.set_error_status("Not connected to LinDM.");
            return;
        };
        let req = redownload_request(&item);
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { client.create_download(&req).await },
            move |res| match res {
                Ok(Ok(created)) => {
                    let id = created.id.clone();
                    let started_active = created.status != PersistedStatus::Completed;
                    let completed = ctrl.model.borrow_mut().upsert_item(created);
                    ctrl.rebuild_or_update_table();
                    if let Some(done_item) = completed {
                        ctrl.on_download_completed(&done_item);
                    } else if started_active && ctrl.settings.borrow().general.show_progress_window
                    {
                        ctrl.open_or_focus_progress_window(&id);
                    }
                    ctrl.set_transient_status("Redownload started");
                }
                Ok(Err(err)) => ctrl.set_error_status(&format!("Redownload failed: {err}")),
                Err(err) => ctrl.set_error_status(&format!("Redownload task failed: {err}")),
            },
        );
    }

    pub(super) fn apply_search_filter(&self) {
        let query = self.search_entry.text().trim().to_lowercase();
        *self.search_query.borrow_mut() = query;
        self.custom_filter.changed(FilterChange::Different);
        self.update_search_and_empty_state();
        self.sync_selected_ids_from_selection();
    }

    pub(super) fn update_search_and_empty_state(&self) {
        let total = self.model.borrow().len();
        let visible = self.filter_model.n_items() as usize;
        let has_query = !self.search_query.borrow().is_empty();
        let active_filter = self.active_filter.get();

        if has_query {
            self.search_count_label
                .set_text(&format!("{visible} of {total}"));
            self.search_count_label.set_visible(true);
        } else {
            self.search_count_label.set_text("");
            self.search_count_label.set_visible(false);
        }
        if total == 0 {
            if let Some(reason) = self.disconnected_reason.borrow().as_deref() {
                self.empty_icon
                    .set_icon_name(Some("network-offline-symbolic"));
                self.empty_icon.add_css_class("lindm-empty-icon-error");
                self.empty_label.set_text("Cannot reach LinDM service");
                self.empty_subtitle_label.set_text(reason);
                self.empty_subtitle_label.set_visible(!reason.is_empty());
                self.empty_hints_box.set_visible(false);
                self.empty_action_btn.set_visible(false);
                self.empty_clear_btn.set_visible(false);
            } else if !self.model.borrow().is_initialized() {
                self.empty_icon
                    .set_icon_name(Some("folder-download-symbolic"));
                self.empty_icon.remove_css_class("lindm-empty-icon-error");
                self.empty_label.set_text("Connecting to LinDM...");
                self.empty_subtitle_label
                    .set_text("Loading your download list from the background service.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_hints_box.set_visible(false);
                self.empty_action_btn.set_visible(false);
                self.empty_clear_btn.set_visible(false);
            } else if has_query {
                self.empty_icon.set_icon_name(Some("edit-find-symbolic"));
                self.empty_icon.remove_css_class("lindm-empty-icon-error");
                self.empty_label.set_text("No matching downloads");
                self.empty_subtitle_label
                    .set_text("No downloads match your search query.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_hints_box.set_visible(false);
                self.empty_action_btn.set_visible(false);
                self.empty_clear_btn.set_label("Clear Search");
                self.empty_clear_btn.set_visible(true);
            } else {
                self.empty_icon
                    .set_icon_name(Some("folder-download-symbolic"));
                self.empty_icon.remove_css_class("lindm-empty-icon-error");
                self.empty_label.set_text("No downloads yet");
                self.empty_subtitle_label
                    .set_text("Add a link from the sidebar or paste a URL from your clipboard.");
                self.empty_subtitle_label.set_visible(true);
                self.empty_hints_box.set_visible(true);
                self.empty_action_btn.set_visible(true);
                self.empty_clear_btn.set_visible(false);
            }
            self.table_stack.set_visible_child_name("empty");
        } else if visible == 0 {
            self.empty_icon.set_icon_name(Some(if has_query {
                "edit-find-symbolic"
            } else {
                filter_icon_name(active_filter)
            }));
            self.empty_icon.remove_css_class("lindm-empty-icon-error");
            if has_query {
                self.empty_label.set_text("No matching downloads");
                self.empty_subtitle_label
                    .set_text("No downloads match your search query.");
                self.empty_clear_btn.set_label("Clear Search");
            } else {
                self.empty_label.set_text(&format!(
                    "No {} downloads",
                    active_filter.label().to_ascii_lowercase()
                ));
                self.empty_subtitle_label
                    .set_text("Switch back to All Downloads to view your queue.");
                self.empty_clear_btn.set_label("Show All Downloads");
            }
            self.empty_subtitle_label.set_visible(true);
            self.empty_hints_box.set_visible(false);
            self.empty_action_btn.set_visible(false);
            self.empty_clear_btn.set_visible(true);
            self.table_stack.set_visible_child_name("empty");
        } else {
            self.table_stack.set_visible_child_name("list");
        }
        self.refresh_status_counts();
    }

    pub(super) fn select_all_visible(&self) {
        self.selection_model.select_all();
    }

    pub(super) fn selection_summary(&self) -> SelectionSummary {
        let ids = self.selected_ids.borrow();
        let model = self.model.borrow();
        let views: Vec<&DownloadView> = ids.iter().filter_map(|id| model.get(id)).collect();
        SelectionSummary::from_views(&views)
    }

    pub(super) fn start_backend(self: &Rc<Self>) {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<DaemonEvent>();
        let (tray_tx, mut tray_rx) = mpsc::unbounded_channel::<TrayCommand>();

        let ctrl_init = self.clone();
        let endpoint = self.endpoint.clone();
        let rt_init = self.rt.clone();

        let ctrl_tray_init = self.clone();
        let rt_tray = self.rt.clone();
        glib::MainContext::default().spawn_local(async move {
            let tray_online = Arc::clone(&ctrl_tray_init.tray_online);
            let tray_handle = rt_tray
                .spawn(async move { spawn_tray(tray_tx, tray_online).await })
                .await
                .ok()
                .flatten();
            if let Some(handle) = tray_handle.clone() {
                let rx = ctrl_tray_init
                    .tray_active_tx
                    .borrow()
                    .as_ref()
                    .map(watch::Sender::subscribe);
                if let Some(mut rx) = rx {
                    ctrl_tray_init.rt.spawn(async move {
                        let initial = *rx.borrow_and_update();
                        if initial > 0 {
                            handle
                                .update(move |tray: &mut LindmTray| {
                                    tray.set_active_downloads(initial);
                                })
                                .await;
                        }
                        while rx.changed().await.is_ok() {
                            let active = *rx.borrow_and_update();
                            handle
                                .update(move |tray: &mut LindmTray| {
                                    tray.set_active_downloads(active);
                                })
                                .await;
                        }
                    });
                }
            }
            *ctrl_tray_init.tray_handle.borrow_mut() = tray_handle;
        });

        glib::MainContext::default().spawn_local(async move {
            let connect_endpoint = endpoint.clone();
            let connect_res = rt_init
                .spawn(async move { DaemonClient::connect_or_spawn(connect_endpoint).await })
                .await;

            let initial_client = match connect_res {
                Ok(Ok(client)) => {
                    *ctrl_init.client.borrow_mut() = Some(client.clone());
                    Some(client)
                }
                Ok(Err(err)) => {
                    ctrl_init.set_connection_disconnected(&err.to_string());
                    None
                }
                Err(err) => {
                    ctrl_init.set_connection_disconnected(&err.to_string());
                    None
                }
            };

            ctrl_init.rt.spawn(async move {
                DaemonClient::run_events_loop_from_endpoint(
                    endpoint,
                    initial_client,
                    true,
                    event_tx,
                )
                .await;
            });
        });

        let ctrl_events = self.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Some(ev) = event_rx.recv().await {
                ctrl_events.handle_daemon_event(ev);
            }
        });

        let ctrl_tray = self.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Some(cmd) = tray_rx.recv().await {
                ctrl_tray.handle_tray_command(cmd);
            }
        });
    }

    pub(super) fn active_modal_window(&self) -> Option<Window> {
        self.delete_dialog
            .borrow()
            .clone()
            .or_else(|| self.properties_dialog.borrow().clone())
            .or_else(|| self.add_url_dialog.borrow().clone())
    }

    pub(super) fn handle_tray_command(self: &Rc<Self>, cmd: TrayCommand) {
        match cmd {
            TrayCommand::ToggleWindow => {
                let is_minimized = self
                    .window
                    .surface()
                    .and_downcast::<gdk::Toplevel>()
                    .is_some_and(|tl| tl.state().contains(gdk::ToplevelState::MINIMIZED));
                if let Some(modal) = self.active_modal_window() {
                    bring_window_to_front(&self.window);
                    bring_window_to_front(&modal);
                } else if self.window.is_visible() && !is_minimized {
                    self.window.set_visible(false);
                } else {
                    bring_window_to_front(&self.window);
                }
            }
            TrayCommand::ShowAddUrl => {
                bring_window_to_front(&self.window);
                if let Some(modal) = self.active_modal_window() {
                    bring_window_to_front(&modal);
                } else {
                    self.open_add_url_dialog(None);
                    if let Some(modal) = self.active_modal_window() {
                        bring_window_to_front(&modal);
                    }
                }
            }
            TrayCommand::ShowSettings => {
                bring_window_to_front(&self.window);
                if let Some(modal) = self.active_modal_window() {
                    bring_window_to_front(&modal);
                } else {
                    self.open_settings_on_tab(SettingsTab::General);
                }
            }
            TrayCommand::PauseAll => self.run_all_action(true),
            TrayCommand::ResumeAll => self.run_all_action(false),
            TrayCommand::QuitUi => self.quit_ui(),
        }
    }

    pub(super) fn handle_daemon_event(self: &Rc<Self>, ev: DaemonEvent) {
        match ev {
            DaemonEvent::Connected => {
                self.set_connection_connected();
            }
            DaemonEvent::ClientUpdated(client) => {
                *self.client.borrow_mut() = Some(client);
                self.update_search_and_empty_state();
            }
            DaemonEvent::Disconnected(reason) => {
                *self.client.borrow_mut() = None;
                self.set_connection_disconnected(&reason);
            }
            DaemonEvent::DownloadsLoaded(items) => {
                let (was_initialized, prev_ids): (bool, HashSet<String>) = {
                    let model = self.model.borrow();
                    (
                        model.is_initialized(),
                        model.iter().map(|v| v.item.id.clone()).collect(),
                    )
                };
                let newly_started = detect_newly_started_ids(was_initialized, &prev_ids, &items);
                let newly_completed = self.model.borrow_mut().sync_downloads(items);
                self.rebuild_or_update_table();
                self.sync_all_progress_windows();
                if self.settings.borrow().general.show_progress_window {
                    for id in newly_started {
                        self.open_or_focus_progress_window(&id);
                    }
                }
                for completed in newly_completed {
                    self.on_download_completed(&completed);
                }
            }
            DaemonEvent::Progress(frame) => {
                let (prev_state, needs_refresh, newly_completed, next_state) = {
                    let mut model = self.model.borrow_mut();
                    let prev = model
                        .get(&frame.download_id)
                        .map(|v| (v.item.status, v.verifying));
                    let (needs_refresh, newly_completed) = model.apply_progress(&frame);
                    let next = model
                        .get(&frame.download_id)
                        .map(|v| (v.item.status, v.verifying));
                    (prev, needs_refresh, newly_completed, next)
                };
                if frame.status == "cancelled" {
                    self.close_progress_window(&frame.download_id);
                    self.remove_row_widget(&frame.download_id);
                } else if needs_refresh {
                    self.refresh_downloads_async();
                } else {
                    self.update_single_row(&frame.download_id, prev_state != next_state);
                    self.update_progress_window(&frame.download_id);
                }
                if let Some(completed) = newly_completed {
                    self.on_download_completed(&completed);
                }
                if frame.status == "cancelled" || prev_state != next_state {
                    self.sync_tray_badge();
                }
            }
            DaemonEvent::SettingsLoaded(settings) => {
                let should_check =
                    !self.startup_update_checked.get() && settings.general.check_updates_on_startup;
                *self.settings.borrow_mut() = settings;
                if should_check {
                    self.startup_update_checked.set(true);
                    self.run_startup_update_check();
                }
            }
            DaemonEvent::PairingRequested(req) => {
                self.show_pairing_request(req);
            }
            DaemonEvent::Shutdown => {
                self.quit_ui();
            }
        }
    }

    pub(super) fn show_pairing_request(self: &Rc<Self>, req: PairingRequest) {
        let now = Instant::now();
        let immediate = self.pairing_queue.borrow_mut().enqueue(req, now);
        if let Some(active_req) = immediate {
            bring_window_to_front(&self.window);
            self.present_pairing_banner(active_req, PAIRING_BANNER_TTL);
        }
    }

    pub(super) fn cancel_pairing_timers(&self) {
        if let Some(id) = self.pairing_delay_source.borrow_mut().take() {
            id.remove();
        }
        if let Some(id) = self.pairing_expiry_source.borrow_mut().take() {
            id.remove();
        }
    }

    pub(super) fn present_pairing_banner(self: &Rc<Self>, req: PairingRequest, ttl: Duration) {
        self.cancel_pairing_timers();
        self.pair_label.set_text(&format_pairing_banner_label(&req));
        self.pair_code_label.set_text(&req.code);
        self.pair_approve_btn.set_sensitive(false);
        self.pair_deny_btn.set_sensitive(true);
        self.pair_revealer.set_reveal_child(true);
        self.set_sticky_status(&if req.origin.is_empty() {
            format!(
                "Connection requested by {} (code {})",
                req.client_name, req.code
            )
        } else {
            format!(
                "Connection requested by {} ({}, code {})",
                req.client_name, req.origin, req.code
            )
        });

        let ctrl_delay = self.clone();
        let expected_id = req.request_id.clone();
        let delay_id = glib::timeout_add_local_once(PAIRING_APPROVE_DELAY, move || {
            *ctrl_delay.pairing_delay_source.borrow_mut() = None;
            if !ctrl_delay.pairing_in_flight.get()
                && ctrl_delay.pairing_queue.borrow().active_id() == Some(expected_id.as_str())
            {
                ctrl_delay.pair_approve_btn.set_sensitive(true);
            }
        });
        *self.pairing_delay_source.borrow_mut() = Some(delay_id);

        let ctrl_exp = self.clone();
        let exp_req_id = req.request_id;
        let expiry_id = glib::timeout_add_local_once(ttl, move || {
            *ctrl_exp.pairing_expiry_source.borrow_mut() = None;
            if ctrl_exp.pairing_in_flight.get() {
                return;
            }
            let next = ctrl_exp.pairing_queue.borrow_mut().expire_active_and_next(
                &exp_req_id,
                Instant::now(),
                PAIRING_BANNER_TTL,
            );
            if let Some(next_opt) = next {
                ctrl_exp.cancel_pairing_timers();
                if let Some((next_req, remaining)) = next_opt {
                    ctrl_exp.present_pairing_banner(next_req, remaining);
                } else {
                    ctrl_exp.pair_revealer.set_reveal_child(false);
                    ctrl_exp.set_transient_status("Connection request expired");
                }
            }
        });
        *self.pairing_expiry_source.borrow_mut() = Some(expiry_id);
    }

    pub(super) fn advance_pairing_queue(self: &Rc<Self>) {
        self.cancel_pairing_timers();
        let next = self
            .pairing_queue
            .borrow_mut()
            .finish_active_and_next(Instant::now(), PAIRING_BANNER_TTL);
        if let Some((next_req, remaining)) = next {
            self.present_pairing_banner(next_req, remaining);
        } else {
            self.pair_revealer.set_reveal_child(false);
        }
    }

    pub(super) fn respond_to_pairing(self: &Rc<Self>, approve: bool) {
        if self.pairing_in_flight.get() {
            return;
        }
        let Some(request_id) = self
            .pairing_queue
            .borrow()
            .active_id()
            .map(ToOwned::to_owned)
        else {
            self.pair_revealer.set_reveal_child(false);
            return;
        };
        let Some(client) = self.client.borrow().clone() else {
            self.advance_pairing_queue();
            return;
        };

        self.pairing_in_flight.set(true);
        self.cancel_pairing_timers();
        self.pair_approve_btn.set_sensitive(false);
        self.pair_deny_btn.set_sensitive(false);

        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move {
                if approve {
                    client.approve_pairing(&request_id).await
                } else {
                    client.deny_pairing(&request_id).await
                }
            },
            move |res| {
                ctrl.pairing_in_flight.set(false);
                match res {
                    Ok(Ok(())) => {
                        ctrl.set_transient_status(if approve {
                            "Browser extension connected"
                        } else {
                            "Connection request denied"
                        });
                    }
                    Ok(Err(err)) => {
                        ctrl.set_error_status(&format!("Connection update failed: {err}"));
                    }
                    Err(err) => {
                        ctrl.set_error_status(&format!("Connection update failed: {err}"));
                    }
                }
                ctrl.advance_pairing_queue();
            },
        );
    }

    pub(super) fn refresh_downloads_async(self: &Rc<Self>) {
        if self.refresh_in_flight.get() {
            self.refresh_pending.set(true);
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        self.refresh_in_flight.set(true);
        self.refresh_pending.set(false);
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { client.list_downloads().await },
            move |res| {
                ctrl.refresh_in_flight.set(false);
                match res {
                    Ok(Ok(items)) => {
                        ctrl.handle_daemon_event(DaemonEvent::DownloadsLoaded(items));
                    }
                    Ok(Err(err)) => {
                        ctrl.set_error_status(&format!("Failed to refresh downloads: {err}"));
                    }
                    Err(err) => {
                        ctrl.set_error_status(&format!("Refresh task failed: {err}"));
                    }
                }
                if ctrl.refresh_pending.replace(false) {
                    ctrl.refresh_downloads_async();
                }
            },
        );
    }

    fn spawn_batch<I, T, F, Fut, C>(self: &Rc<Self>, items: Vec<I>, mut op: F, on_done: C)
    where
        I: Send + 'static,
        T: Send + 'static,
        F: FnMut(DaemonClient, I) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = T> + Send + 'static,
        C: FnOnce(&Rc<Self>, Result<Vec<T>, tokio::task::JoinError>) + 'static,
    {
        if items.is_empty() {
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move {
                futures_util::stream::iter(items)
                    .map(|item| op(client.clone(), item))
                    .buffer_unordered(4)
                    .collect::<Vec<_>>()
                    .await
            },
            move |res| on_done(&ctrl, res),
        );
    }

    pub(super) fn apply_item_batch_outcomes(
        &self,
        res: Result<Vec<anyhow::Result<DownloadItem>>, tokio::task::JoinError>,
        verb: &str,
        suffix: &str,
        task_label: &str,
    ) {
        match res {
            Ok(outcomes) => {
                let mut updated = Vec::with_capacity(outcomes.len());
                let mut failed = 0;
                for outcome in outcomes {
                    match outcome {
                        Ok(item) => updated.push(item),
                        Err(_) => failed += 1,
                    }
                }
                let ok = updated.len();
                if !updated.is_empty() {
                    self.model.borrow_mut().upsert_items(updated);
                }
                self.rebuild_or_update_table();
                self.sync_all_progress_windows();
                let msg = format_batch_status(verb, ok, failed, suffix);
                if failed > 0 {
                    self.set_error_status(&msg);
                } else {
                    self.set_transient_status(&msg);
                }
            }
            Err(err) => self.set_error_status(&format!("{task_label} task failed: {err}")),
        }
    }

    fn run_batch_action(self: &Rc<Self>, pause: bool) {
        let ids: Vec<String> = {
            let model = self.model.borrow();
            self.selected_ids
                .borrow()
                .iter()
                .filter(|id| {
                    model.get(id).is_some_and(|v| {
                        if pause {
                            is_pausable_status(v.item.status)
                        } else {
                            is_resumable_status(v.item.status)
                        }
                    })
                })
                .cloned()
                .collect()
        };
        let verb = if pause { "Paused" } else { "Resumed" };
        self.spawn_batch(
            ids,
            move |c, id| async move {
                if pause {
                    c.pause_download(&id).await
                } else {
                    c.resume_download(&id).await
                }
            },
            move |ctrl, res| ctrl.apply_item_batch_outcomes(res, verb, "", verb),
        );
    }

    fn run_all_action(self: &Rc<Self>, pause: bool) {
        let pred = if pause {
            is_pausable_status
        } else {
            is_resumable_status
        };
        let ids = filter_view_ids(self.model.borrow().iter(), pred);
        let verb = if pause { "Paused" } else { "Resumed" };
        self.spawn_batch(
            ids,
            move |c, id| async move {
                if pause {
                    c.pause_download(&id).await
                } else {
                    c.resume_download(&id).await
                }
            },
            move |ctrl, res| ctrl.apply_item_batch_outcomes(res, verb, "", verb),
        );
    }

    pub(super) fn execute_delete_selected(self: &Rc<Self>, targets: Vec<(String, bool)>) {
        self.spawn_batch(
            targets,
            |c, (id, delete_file)| async move {
                (
                    id.clone(),
                    c.cancel_download_with_options(&id, delete_file).await,
                )
            },
            |ctrl, res| match res {
                Ok(outcomes) => {
                    let mut removed_ids = HashSet::with_capacity(outcomes.len());
                    let (mut failed, mut deleted_files) = (0, 0);
                    for (id, outcome) in outcomes {
                        match outcome {
                            Ok(resp) => {
                                ctrl.close_progress_window(&id);
                                removed_ids.insert(id);
                                deleted_files += usize::from(resp.deleted_from_disk);
                            }
                            Err(_) => failed += 1,
                        }
                    }
                    let ok = removed_ids.len();
                    if ok > 0 {
                        ctrl.model.borrow_mut().remove_many(&removed_ids);
                        ctrl.rebuild_or_update_table();
                    }
                    let suffix = if deleted_files > 0 {
                        format!(
                            " ({deleted_files} file{} deleted from disk)",
                            if deleted_files == 1 { "" } else { "s" }
                        )
                    } else {
                        String::new()
                    };
                    let msg = format_batch_status("Removed", ok, failed, &suffix);
                    if failed > 0 {
                        ctrl.set_error_status(&msg);
                    } else {
                        ctrl.set_transient_status(&msg);
                    }
                }
                Err(err) => ctrl.set_error_status(&format!("Delete task failed: {err}")),
            },
        );
    }

    pub(super) fn execute_delete_files_only(self: &Rc<Self>, ids: Vec<String>) {
        self.spawn_batch(
            ids,
            |c, id| async move { c.delete_download_file(&id).await },
            |ctrl, res| {
                ctrl.apply_item_batch_outcomes(
                    res,
                    "Deleted file for",
                    " (kept in history)",
                    "Delete file",
                );
            },
        );
    }

    pub(super) fn show_update_banner(&self, latest: String, release_url: String) {
        self.update_label
            .set_text(&format!("LinDM v{latest} is available."));
        *self.pending_update.borrow_mut() = Some((latest, release_url));
        self.update_revealer.set_reveal_child(true);
    }

    pub(super) fn open_settings_on_tab(self: &Rc<Self>, tab: SettingsTab) {
        if let Some(existing) = self.inline_settings.borrow().as_ref() {
            existing.set_tab(tab);
            self.workspace_stack.set_visible_child_name("settings");
            self.rail_box.add_css_class("lindm-settings-open");
            self.view_title_label.set_text("Settings");
            self.view_count_pill.set_visible(false);
            self.header_connecting_box.set_visible(false);
            self.header_throughput_box.set_visible(false);
            self.downloads_header_controls.set_visible(false);
            if !self.settings_nav_btn.is_active() {
                self.settings_nav_btn.set_active(true);
            }
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            self.settings_nav_btn.set_active(false);
            self.set_error_status("Wait until LinDM is connected before opening Settings.");
            return;
        };
        let current = self.settings.borrow().clone();
        let ctrl_saved = self.clone();
        let ctrl_close = self.clone();
        let ctrl_update = self.clone();
        let view = build_inline_settings_view(
            self.window.upcast_ref::<Window>(),
            client,
            self.rt.clone(),
            current,
            tab,
            move |saved| {
                *ctrl_saved.settings.borrow_mut() = saved;
                ctrl_saved.set_transient_status("Settings saved");
            },
            move || {
                ctrl_close.close_inline_settings();
            },
            move |latest, release_url| {
                ctrl_update.show_update_banner(latest, release_url);
            },
        );
        while let Some(child) = self.settings_slot.first_child() {
            self.settings_slot.remove(&child);
        }
        self.settings_slot.append(&view.root);
        *self.inline_settings.borrow_mut() = Some(view);

        self.workspace_stack.set_visible_child_name("settings");
        self.rail_box.add_css_class("lindm-settings-open");
        self.view_title_label.set_text("Settings");
        self.view_count_pill.set_visible(false);
        self.header_connecting_box.set_visible(false);
        self.header_throughput_box.set_visible(false);
        self.downloads_header_controls.set_visible(false);
        if !self.settings_nav_btn.is_active() {
            self.settings_nav_btn.set_active(true);
        }
    }

    pub(super) fn close_inline_settings(&self) {
        if let Some(view) = self.inline_settings.borrow_mut().take() {
            view.revert_preview_theme();
        }
        while let Some(child) = self.settings_slot.first_child() {
            self.settings_slot.remove(&child);
        }
        self.workspace_stack.set_visible_child_name("downloads");
        self.rail_box.remove_css_class("lindm-settings-open");
        self.view_title_label
            .set_text(self.active_filter.get().label());
        self.downloads_header_controls.set_visible(true);
        if self.settings_nav_btn.is_active() {
            self.settings_nav_btn.set_active(false);
        }
        self.sync_connection_chrome();
        self.refresh_status_counts();
    }

    pub(super) fn run_startup_update_check(self: &Rc<Self>) {
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { client.check_updates(false).await },
            move |res| {
                if let Ok(Ok(info)) = res {
                    if info.update_available {
                        if let Some(latest) = info.latest_version {
                            let dismissed = ctrl
                                .settings
                                .borrow()
                                .general
                                .dismissed_update_version
                                .clone();
                            if dismissed.as_deref() != Some(latest.as_str()) {
                                ctrl.show_update_banner(latest, info.release_url);
                            }
                        }
                    }
                }
            },
        );
    }

    pub(super) fn dismiss_update_banner(self: &Rc<Self>) {
        self.update_revealer.set_reveal_child(false);
        let Some((version, _)) = self.pending_update.borrow_mut().take() else {
            return;
        };
        self.settings.borrow_mut().general.dismissed_update_version = Some(version.clone());
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move {
                let mut updated = client.get_settings().await?;
                updated.general.dismissed_update_version = Some(version);
                client.update_settings(&updated).await
            },
            move |res| {
                if let Ok(Ok(saved)) = res {
                    *ctrl.settings.borrow_mut() = saved;
                }
            },
        );
    }

    pub(super) fn disable_completion_dialog(self: &Rc<Self>) {
        if !apply_never_show_completion_dialog(&mut self.settings.borrow_mut(), true) {
            return;
        }
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move { persist_disable_completion_dialog(&client).await },
            move |res| match res {
                Ok(Ok(saved)) => {
                    *ctrl.settings.borrow_mut() = saved;
                }
                Ok(Err(err)) => {
                    ctrl.set_error_status(&format!(
                        "Failed to save completion dialog preference: {err}"
                    ));
                }
                Err(err) => {
                    ctrl.set_error_status(&format!("Settings task failed: {err}"));
                }
            },
        );
    }

    pub(super) fn on_download_completed(self: &Rc<Self>, item: &DownloadItem) {
        let app_active = self.window.is_active()
            || self
                .app
                .active_window()
                .is_some_and(|w| w.is_visible() && w.is_active());
        self.close_progress_window(&item.id);
        if item.options.open_folder_on_complete {
            open_path_async(&self.rt, parent_folder(&item.dest_path).to_path_buf());
        }
        let show_dialog = self.settings.borrow().general.show_completion_dialog;
        if should_send_completion_notification(show_dialog, app_active) {
            let filename = item.filename.clone();
            let dest_path = item.dest_path.clone();
            self.rt.spawn(async move {
                send_completion_notification(&filename, &dest_path).await;
            });
        }
        self.set_transient_status(&format!("Completed: {}", item.filename));

        if show_dialog {
            let ctrl = self.clone();
            let _ = show_completion_dialog(
                &self.app,
                self.window.upcast_ref::<Window>(),
                item,
                self.rt.clone(),
                move || ctrl.disable_completion_dialog(),
            );
        }
    }

    pub(super) fn run_single_pause_resume(self: &Rc<Self>, id: &str, pause: bool) {
        let Some(client) = self.client.borrow().clone() else {
            if let Some(state) = self.progress_windows.borrow().get(id).cloned() {
                state.rpc_in_flight.set(false);
                state.action_error_label.set_text("Not connected to LinDM.");
                state.action_error_label.set_visible(true);
                state
                    .pause_resume_btn
                    .set_sensitive(state.current_status.get() != PersistedStatus::Completed);
            }
            self.set_error_status("Not connected to LinDM.");
            return;
        };
        let dl_id = id.to_string();
        let id_done = id.to_string();
        let ctrl = self.clone();
        spawn_rt_local(
            &self.rt,
            async move {
                if pause {
                    client.pause_download(&dl_id).await
                } else {
                    client.resume_download(&dl_id).await
                }
            },
            move |res| {
                if let Some(state) = ctrl.progress_windows.borrow().get(&id_done).cloned() {
                    state.rpc_in_flight.set(false);
                }
                match res {
                    Ok(Ok(item)) => {
                        let updated_id = item.id.clone();
                        if let Some(state) =
                            ctrl.progress_windows.borrow().get(&updated_id).cloned()
                        {
                            state.action_error_label.set_text("");
                            state.action_error_label.set_visible(false);
                        }
                        let completed = ctrl.model.borrow_mut().upsert_item(item);
                        ctrl.rebuild_or_update_table();
                        ctrl.update_progress_window(&updated_id);
                        if let Some(done) = completed {
                            ctrl.on_download_completed(&done);
                        }
                    }
                    Ok(Err(err)) => {
                        let verb = if pause { "Pause" } else { "Resume" };
                        let msg = format!("{verb} failed: {err}");
                        if let Some(state) = ctrl.progress_windows.borrow().get(&id_done).cloned() {
                            state.action_error_label.set_text(&msg);
                            state.action_error_label.set_visible(true);
                            state.pause_resume_btn.set_sensitive(
                                state.current_status.get() != PersistedStatus::Completed,
                            );
                        }
                        ctrl.set_error_status(&msg);
                    }
                    Err(err) => {
                        let verb = if pause { "Pause" } else { "Resume" };
                        let msg = format!("{verb} task failed: {err}");
                        if let Some(state) = ctrl.progress_windows.borrow().get(&id_done).cloned() {
                            state.action_error_label.set_text(&msg);
                            state.action_error_label.set_visible(true);
                            state.pause_resume_btn.set_sensitive(
                                state.current_status.get() != PersistedStatus::Completed,
                            );
                        }
                        ctrl.set_error_status(&msg);
                    }
                }
            },
        );
    }
}
