use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, Box as GtkBox, Button, CheckButton, Entry, Grid, Image, Label, Orientation,
    PolicyType, ScrolledWindow, Separator, Window,
};
use lindm_client::{
    completion_dialog_subtitle, format_properties_file_size, format_properties_status,
    format_remove_single_subtitle, format_timestamp_local, middle_truncate_ellipsis,
    non_empty_trimmed, parent_folder, remove_consequence_copy, should_delete_file_for,
    snapshot_completed_ids, CreateDownloadRequest, DownloadItem, DownloadView, RemoveMode,
    SelectionSummary,
};
use lindm_core::{validate_download_url, PersistedStatus};

use crate::tray::open_http_url;

use super::css::attach_dark_class_sync;
use super::rows::icon_name_for_filename;
use super::{
    attach_escape_close, copy_to_clipboard, isolate_window_in_group, open_path_async, set_margins,
    spawn_rt_local, UiController,
};

impl UiController {
    pub(super) fn open_add_url_dialog(self: &Rc<Self>, initial_url: Option<String>) {
        if let Some(existing) = self.add_url_dialog.borrow().as_ref() {
            existing.present();
            return;
        }
        let dialog = Window::builder()
            .title("Add Download URL")
            .transient_for(&self.window)
            .modal(true)
            .default_width(500)
            .resizable(false)
            .build();
        attach_dark_class_sync(&dialog);

        let root = GtkBox::new(Orientation::Vertical, 12);
        set_margins(&root, 18);

        let header_box = GtkBox::new(Orientation::Vertical, 2);
        let title_lbl = Label::new(Some("Add Download URL"));
        title_lbl.set_halign(Align::Start);
        title_lbl.add_css_class("lindm-prop-title");
        let subtitle_lbl = Label::new(Some("Start a direct HTTP or HTTPS download."));
        subtitle_lbl.set_halign(Align::Start);
        subtitle_lbl.add_css_class("dim-label");
        subtitle_lbl.add_css_class("lindm-pref-desc");
        header_box.append(&title_lbl);
        header_box.append(&subtitle_lbl);
        root.append(&header_box);

        let url_section = GtkBox::new(Orientation::Vertical, 6);
        let url_lbl = Label::new(Some("URL"));
        url_lbl.set_halign(Align::Start);
        url_lbl.add_css_class("lindm-kv-key");
        let url_entry = Entry::builder()
            .placeholder_text("https://example.com/file.iso")
            .hexpand(true)
            .build();
        if let Some(url) = initial_url {
            url_entry.set_text(&url);
        }
        url_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            url_lbl.upcast_ref()
        ])]);
        url_section.append(&url_lbl);
        url_section.append(&url_entry);
        root.append(&url_section);

        let options_section = GtkBox::new(Orientation::Vertical, 6);
        let options_heading = Label::new(Some("Optional details"));
        options_heading.set_halign(Align::Start);
        options_heading.add_css_class("lindm-section-heading");
        options_section.append(&options_heading);

        let options_card = GtkBox::new(Orientation::Vertical, 0);
        options_card.add_css_class("lindm-dialog-callout");
        let grid = Grid::new();
        grid.set_row_spacing(10);
        grid.set_column_spacing(12);

        let filename_entry = Entry::builder()
            .placeholder_text("Optional filename override")
            .hexpand(true)
            .build();
        let referer_entry = Entry::builder()
            .placeholder_text("Optional HTTP Referer")
            .hexpand(true)
            .build();
        let checksum_entry = Entry::builder()
            .placeholder_text("Optional sha256:... or sha512:...")
            .hexpand(true)
            .build();

        let file_lbl = Label::new(Some("Save as"));
        file_lbl.set_halign(Align::Start);
        file_lbl.add_css_class("dim-label");
        filename_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            file_lbl.upcast_ref()
        ])]);
        let ref_lbl = Label::new(Some("Referer"));
        ref_lbl.set_halign(Align::Start);
        ref_lbl.add_css_class("dim-label");
        referer_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            ref_lbl.upcast_ref()
        ])]);
        let checksum_lbl = Label::new(Some("Checksum"));
        checksum_lbl.set_halign(Align::Start);
        checksum_lbl.add_css_class("dim-label");
        checksum_entry.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
            checksum_lbl.upcast_ref()
        ])]);

        grid.attach(&file_lbl, 0, 0, 1, 1);
        grid.attach(&filename_entry, 1, 0, 1, 1);
        grid.attach(&ref_lbl, 0, 1, 1, 1);
        grid.attach(&referer_entry, 1, 1, 1, 1);
        grid.attach(&checksum_lbl, 0, 2, 1, 1);
        grid.attach(&checksum_entry, 1, 2, 1, 1);
        options_card.append(&grid);
        options_section.append(&options_card);
        root.append(&options_section);

        let err_label = Label::new(None);
        err_label.set_halign(Align::Start);
        err_label.set_wrap(true);
        err_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        err_label.set_max_width_chars(52);
        err_label.add_css_class("lindm-status-error");
        err_label.set_visible(false);
        root.append(&err_label);

        root.append(&Separator::new(Orientation::Horizontal));

        let buttons = GtkBox::new(Orientation::Horizontal, 8);
        buttons.set_halign(Align::End);
        let cancel_btn = Button::with_label("Cancel");
        let start_btn = Button::with_label("Download");
        start_btn.add_css_class("suggested-action");
        start_btn.add_css_class("lindm-primary-btn");
        buttons.append(&cancel_btn);
        buttons.append(&start_btn);
        root.append(&buttons);

        dialog.set_child(Some(&root));

        let dlg_cancel = dialog.downgrade();
        cancel_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_cancel.upgrade() {
                d.close();
            }
        });

        let ctrl = self.clone();
        let dlg_submit = dialog.downgrade();
        let url_submit = url_entry.downgrade();
        let filename_submit = filename_entry.downgrade();
        let referer_submit = referer_entry.downgrade();
        let checksum_submit = checksum_entry.downgrade();
        let err_submit = err_label.downgrade();
        let start_submit = start_btn.downgrade();
        let submit_action = Rc::new(move || {
            let (Some(url_w), Some(file_w), Some(ref_w), Some(chk_w), Some(err_w), Some(btn_w)) = (
                url_submit.upgrade(),
                filename_submit.upgrade(),
                referer_submit.upgrade(),
                checksum_submit.upgrade(),
                err_submit.upgrade(),
                start_submit.upgrade(),
            ) else {
                return;
            };
            if !btn_w.is_sensitive() {
                return;
            }
            let raw_url = url_w.text().trim().to_string();
            if let Err(err) = validate_download_url(&raw_url) {
                err_w.remove_css_class("dim-label");
                err_w.add_css_class("lindm-status-error");
                err_w.set_text(&err.to_string());
                err_w.set_visible(true);
                return;
            }
            let Some(client) = ctrl.client.borrow().clone() else {
                err_w.remove_css_class("dim-label");
                err_w.add_css_class("lindm-status-error");
                err_w.set_text("Not connected to LinDM yet.");
                err_w.set_visible(true);
                return;
            };

            let filename = non_empty_trimmed(&file_w.text());
            let referer = non_empty_trimmed(&ref_w.text());
            let checksum = non_empty_trimmed(&chk_w.text());
            let req = CreateDownloadRequest {
                url: raw_url,
                filename,
                referer,
                checksum,
                ..Default::default()
            };

            btn_w.set_sensitive(false);
            err_w.remove_css_class("lindm-status-error");
            err_w.add_css_class("dim-label");
            err_w.set_text("Starting download...");
            err_w.set_visible(true);

            let ctrl_done = ctrl.clone();
            let dlg_done = dlg_submit.clone();
            let err_done = err_submit.clone();
            let btn_done = start_submit.clone();

            spawn_rt_local(
                &ctrl.rt,
                async move { client.create_download(&req).await },
                move |res| match res {
                    Ok(Ok(item)) => {
                        let id = item.id.clone();
                        let started_active = item.status != PersistedStatus::Completed;
                        let completed = ctrl_done.model.borrow_mut().upsert_item(item);
                        ctrl_done.rebuild_or_update_table();
                        ctrl_done.select_id_if_visible(&id);
                        if let Some(done_item) = completed {
                            ctrl_done.on_download_completed(&done_item);
                        } else if started_active
                            && ctrl_done.settings.borrow().general.show_progress_window
                        {
                            ctrl_done.open_or_focus_progress_window(&id);
                        }
                        ctrl_done.set_transient_status("Download started");
                        if let Some(d) = dlg_done.upgrade() {
                            d.close();
                        }
                    }
                    Ok(Err(err)) => {
                        if let Some(lbl) = err_done.upgrade() {
                            lbl.remove_css_class("dim-label");
                            lbl.add_css_class("lindm-status-error");
                            lbl.set_text(&err.to_string());
                            lbl.set_visible(true);
                        }
                        if let Some(btn) = btn_done.upgrade() {
                            btn.set_sensitive(true);
                        }
                    }
                    Err(err) => {
                        if let Some(lbl) = err_done.upgrade() {
                            lbl.remove_css_class("dim-label");
                            lbl.add_css_class("lindm-status-error");
                            lbl.set_text(&format!("Request failed: {err}"));
                            lbl.set_visible(true);
                        }
                        if let Some(btn) = btn_done.upgrade() {
                            btn.set_sensitive(true);
                        }
                    }
                },
            );
        });

        for entry in [&url_entry, &filename_entry, &referer_entry, &checksum_entry] {
            let submit_enter = submit_action.clone();
            entry.connect_activate(move |_| submit_enter());
        }
        let submit_btn = submit_action;
        start_btn.connect_clicked(move |_| submit_btn());
        let ctrl_close = self.clone();
        dialog.connect_close_request(move |_| {
            *ctrl_close.add_url_dialog.borrow_mut() = None;
            glib::Propagation::Proceed
        });
        *self.add_url_dialog.borrow_mut() = Some(dialog.clone());
        attach_escape_close(&dialog);
        dialog.present();
        url_entry.grab_focus();
    }

    pub(super) fn open_delete_confirm_dialog(self: &Rc<Self>, initial_mode: RemoveMode) {
        if let Some(existing) = self.delete_dialog.borrow().as_ref() {
            existing.present();
            return;
        }
        let (ids, completed_ids, single_item, summary) = {
            let selected = self.selected_ids.borrow();
            let model = self.model.borrow();
            let views: Vec<&DownloadView> =
                selected.iter().filter_map(|id| model.get(id)).collect();
            if views.is_empty() {
                return;
            }
            let summary = SelectionSummary::from_views(&views);
            let completed_ids = snapshot_completed_ids(&views);
            let single_item = (views.len() == 1).then(|| {
                let v = views[0];
                let status_sub = format_remove_single_subtitle(v);
                (v.item.filename.clone(), status_sub)
            });
            (
                views.iter().map(|v| v.item.id.clone()).collect::<Vec<_>>(),
                completed_ids,
                single_item,
                summary,
            )
        };

        let can_delete_disk = summary.completed_present > 0;
        let has_incomplete = summary.pausable > 0 || summary.resumable > 0;
        let effective_mode = if can_delete_disk {
            initial_mode
        } else {
            RemoveMode::RemoveFromList
        };

        let total = summary.total;
        let completed_present = summary.completed_present;
        let completed_total = summary.completed;
        let title_for_mode = move |mode: RemoveMode| -> String {
            match (mode, total == 1) {
                (RemoveMode::RemoveFromList, true) => "Remove Download".to_string(),
                (RemoveMode::RemoveFromList, false) => format!("Remove {total} Downloads"),
                (RemoveMode::DeleteFileKeepHistory, true) => "Delete File".to_string(),
                (RemoveMode::DeleteFileKeepHistory, false) => {
                    if completed_present == 1 {
                        "Delete File".to_string()
                    } else {
                        format!("Delete {completed_present} Files")
                    }
                }
                (RemoveMode::RemoveAndDeleteFile, true) => "Remove and Delete File".to_string(),
                (RemoveMode::RemoveAndDeleteFile, false) => {
                    format!("Remove and Delete {total} Downloads")
                }
            }
        };

        let initial_title = title_for_mode(effective_mode);
        let dialog = Window::builder()
            .title(&initial_title)
            .transient_for(&self.window)
            .modal(true)
            .default_width(440)
            .resizable(false)
            .build();
        attach_dark_class_sync(&dialog);

        let root = GtkBox::new(Orientation::Vertical, 14);
        set_margins(&root, 20);

        let heading = Label::builder()
            .label(&initial_title)
            .halign(Align::Start)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .max_width_chars(44)
            .build();
        heading.add_css_class("lindm-prop-title");
        root.append(&heading);

        // Target identity callout box
        let callout = GtkBox::new(Orientation::Horizontal, 10);
        callout.add_css_class("lindm-dialog-callout");
        callout.set_valign(Align::Center);
        if let Some((name, status_sub)) = single_item {
            let icon_box = GtkBox::new(Orientation::Horizontal, 0);
            icon_box.add_css_class("lindm-file-icon-box");
            icon_box.set_size_request(28, 28);
            icon_box.set_valign(Align::Center);
            let icon = Image::from_icon_name(icon_name_for_filename(&name));
            icon.set_pixel_size(16);
            icon.set_halign(Align::Center);
            icon.set_valign(Align::Center);
            icon.set_size_request(28, 28);
            icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
            icon_box.append(&icon);
            callout.append(&icon_box);

            let text_col = GtkBox::new(Orientation::Vertical, 2);
            text_col.set_hexpand(true);
            let display = middle_truncate_ellipsis(&name, 52);
            let name_lbl = Label::builder()
                .label(&display)
                .halign(Align::Start)
                .ellipsize(gtk4::pango::EllipsizeMode::Middle)
                .max_width_chars(42)
                .build();
            name_lbl.add_css_class("lindm-filename-label");
            if display != name {
                name_lbl.set_tooltip_text(Some(&name));
            }
            let sub_lbl = Label::builder()
                .label(&status_sub)
                .halign(Align::Start)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .build();
            sub_lbl.add_css_class("dim-label");
            sub_lbl.add_css_class("lindm-row-meta");
            sub_lbl.add_css_class("lindm-numeric");
            text_col.append(&name_lbl);
            text_col.append(&sub_lbl);
            callout.append(&text_col);
        } else {
            let text_col = GtkBox::new(Orientation::Vertical, 2);
            text_col.set_hexpand(true);
            let count_lbl = Label::builder()
                .label(format!("{total} selected downloads"))
                .halign(Align::Start)
                .build();
            count_lbl.add_css_class("lindm-filename-label");
            let parts: Vec<String> = [
                (summary.pausable, "active/queued"),
                (summary.resumable, "paused/failed"),
                (summary.completed, "completed"),
            ]
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, label)| format!("{n} {label}"))
            .collect();
            let detail_lbl = Label::builder()
                .label(parts.join(" · "))
                .halign(Align::Start)
                .build();
            detail_lbl.add_css_class("dim-label");
            detail_lbl.add_css_class("lindm-row-meta");
            detail_lbl.add_css_class("lindm-numeric");
            text_col.append(&count_lbl);
            text_col.append(&detail_lbl);
            callout.append(&text_col);
        }
        root.append(&callout);

        let selected_mode = Rc::new(Cell::new(effective_mode));
        let rb_remove_list = CheckButton::with_label(RemoveMode::RemoveFromList.option_label());
        let rb_delete_file_only =
            CheckButton::with_label(RemoveMode::DeleteFileKeepHistory.option_label());
        let rb_remove_and_delete =
            CheckButton::with_label(RemoveMode::RemoveAndDeleteFile.option_label());
        rb_delete_file_only.set_group(Some(&rb_remove_list));
        rb_remove_and_delete.set_group(Some(&rb_remove_list));
        match effective_mode {
            RemoveMode::RemoveFromList => rb_remove_list.set_active(true),
            RemoveMode::DeleteFileKeepHistory => rb_delete_file_only.set_active(true),
            RemoveMode::RemoveAndDeleteFile => rb_remove_and_delete.set_active(true),
        }
        if can_delete_disk {
            let group = GtkBox::new(Orientation::Vertical, 0);
            group.add_css_class("lindm-pref-group");
            group.set_overflow(gtk4::Overflow::Hidden);
            for (idx, rb) in [&rb_remove_list, &rb_delete_file_only, &rb_remove_and_delete]
                .into_iter()
                .enumerate()
            {
                if idx > 0 {
                    let sep = Separator::new(Orientation::Horizontal);
                    sep.add_css_class("lindm-pref-sep");
                    group.append(&sep);
                }
                let row = GtkBox::new(Orientation::Horizontal, 0);
                row.add_css_class("lindm-radio-row");
                rb.set_hexpand(true);
                row.append(rb);
                group.append(&row);
            }
            root.append(&group);
        }

        let consequence_for_mode = move |mode: RemoveMode| -> (&'static str, bool) {
            remove_consequence_copy(
                mode,
                total,
                completed_total,
                completed_present,
                has_incomplete,
            )
        };
        let apply_confirm_style = move |btn: &Button, mode: RemoveMode| {
            let is_destructive = mode != RemoveMode::RemoveFromList || has_incomplete;
            if is_destructive {
                btn.remove_css_class("suggested-action");
                btn.remove_css_class("lindm-primary-btn");
                btn.add_css_class("destructive-action");
            } else {
                btn.remove_css_class("destructive-action");
                btn.add_css_class("suggested-action");
                btn.add_css_class("lindm-primary-btn");
            }
        };

        let (initial_copy, initial_danger) = consequence_for_mode(effective_mode);
        let notice_box = GtkBox::new(Orientation::Horizontal, 8);
        notice_box.add_css_class("lindm-dialog-notice");
        if initial_danger {
            notice_box.add_css_class("lindm-dialog-notice-danger");
        }
        let warn_lbl = Label::builder()
            .label(initial_copy)
            .halign(Align::Start)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .max_width_chars(46)
            .build();
        warn_lbl.set_hexpand(true);
        notice_box.append(&warn_lbl);
        root.append(&notice_box);

        let buttons = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .halign(Align::End)
            .build();
        buttons.set_margin_top(4);
        let cancel_btn = Button::with_label("Cancel");
        let confirm_btn = Button::with_label(effective_mode.confirm_label());
        apply_confirm_style(&confirm_btn, effective_mode);
        buttons.append(&cancel_btn);
        buttons.append(&confirm_btn);
        root.append(&buttons);
        dialog.set_child(Some(&root));

        let wire_mode = |rb: &CheckButton, mode: RemoveMode| {
            let mode_cell = selected_mode.clone();
            let warn = warn_lbl.downgrade();
            let notice = notice_box.downgrade();
            let confirm = confirm_btn.downgrade();
            let heading_w = heading.downgrade();
            let dlg_title = dialog.downgrade();
            rb.connect_toggled(move |btn| {
                if btn.is_active() {
                    mode_cell.set(mode);
                    let (txt, danger) = consequence_for_mode(mode);
                    if let Some(w) = warn.upgrade() {
                        w.set_text(txt);
                    }
                    if let Some(n) = notice.upgrade() {
                        if danger {
                            n.add_css_class("lindm-dialog-notice-danger");
                        } else {
                            n.remove_css_class("lindm-dialog-notice-danger");
                        }
                    }
                    if let Some(c) = confirm.upgrade() {
                        c.set_label(mode.confirm_label());
                        apply_confirm_style(&c, mode);
                    }
                    let next_title = title_for_mode(mode);
                    if let Some(h) = heading_w.upgrade() {
                        h.set_text(&next_title);
                    }
                    if let Some(d) = dlg_title.upgrade() {
                        d.set_title(Some(&next_title));
                    }
                }
            });
        };
        wire_mode(&rb_remove_list, RemoveMode::RemoveFromList);
        wire_mode(&rb_delete_file_only, RemoveMode::DeleteFileKeepHistory);
        wire_mode(&rb_remove_and_delete, RemoveMode::RemoveAndDeleteFile);

        let dlg_cancel = dialog.downgrade();
        cancel_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_cancel.upgrade() {
                d.close();
            }
        });
        let (ctrl, dlg_confirm, mode_confirm) =
            (self.clone(), dialog.downgrade(), selected_mode.clone());
        confirm_btn.connect_clicked(move |_| {
            let mode = mode_confirm.get();
            if let Some(d) = dlg_confirm.upgrade() {
                d.close();
            }
            match mode {
                RemoveMode::RemoveFromList => {
                    let targets: Vec<(String, bool)> =
                        ids.iter().map(|id| (id.clone(), false)).collect();
                    ctrl.execute_delete_selected(targets);
                }
                RemoveMode::DeleteFileKeepHistory => {
                    let file_ids: Vec<String> = ids
                        .iter()
                        .filter(|id| completed_ids.contains(*id))
                        .cloned()
                        .collect();
                    ctrl.execute_delete_files_only(file_ids);
                }
                RemoveMode::RemoveAndDeleteFile => {
                    let targets: Vec<(String, bool)> = ids
                        .iter()
                        .map(|id| (id.clone(), should_delete_file_for(id, true, &completed_ids)))
                        .collect();
                    ctrl.execute_delete_selected(targets);
                }
            }
        });

        let ctrl_close = self.clone();
        dialog.connect_close_request(move |_| {
            *ctrl_close.delete_dialog.borrow_mut() = None;
            glib::Propagation::Proceed
        });
        *self.delete_dialog.borrow_mut() = Some(dialog.clone());
        attach_escape_close(&dialog);
        dialog.present();
        cancel_btn.grab_focus();
    }

    pub(super) fn open_properties_dialog(self: &Rc<Self>, id: &str) {
        if let Some(existing) = self.properties_dialog.borrow().as_ref() {
            existing.present();
            return;
        }
        let Some(view) = self.model.borrow().get(id).cloned() else {
            return;
        };
        let item = view.item;

        let dialog = Window::builder()
            .title("Download Properties")
            .transient_for(&self.window)
            .modal(true)
            .default_width(540)
            .default_height(420)
            .resizable(true)
            .build();
        attach_dark_class_sync(&dialog);

        let root = GtkBox::new(Orientation::Vertical, 12);
        set_margins(&root, 18);

        let header_lbl = Label::new(Some(&item.filename));
        header_lbl.set_halign(Align::Start);
        header_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        header_lbl.set_tooltip_text(Some(&item.filename));
        header_lbl.add_css_class("lindm-prop-title");
        root.append(&header_lbl);
        root.append(&Separator::new(Orientation::Horizontal));

        let grid = Grid::new();
        grid.set_row_spacing(8);
        grid.set_column_spacing(12);

        let size_text = format_properties_file_size(&item);
        let size_lbl = Label::new(Some(&size_text));
        size_lbl.set_halign(Align::Start);
        size_lbl.set_selectable(true);
        size_lbl.add_css_class("lindm-mono");

        let status_box = GtkBox::new(Orientation::Vertical, 2);
        let status_lbl = Label::new(Some(format_properties_status(&item)));
        if item.status == PersistedStatus::Completed && item.file_missing {
            status_lbl.add_css_class("lindm-status-warning");
        }
        status_lbl.set_halign(Align::Start);
        status_box.append(&status_lbl);
        if item.status == PersistedStatus::Failed {
            if let Some(err) = &item.last_error {
                let err_lbl = Label::new(Some(err));
                err_lbl.set_halign(Align::Start);
                err_lbl.set_wrap(true);
                err_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
                err_lbl.set_max_width_chars(52);
                err_lbl.add_css_class("lindm-status-error");
                status_box.append(&err_lbl);
            }
        }

        let saved_row = GtkBox::new(Orientation::Horizontal, 6);
        saved_row.set_hexpand(true);
        let saved_entry = Entry::new();
        saved_entry.set_text(&item.dest_path.to_string_lossy());
        saved_entry.set_editable(false);
        saved_entry.set_hexpand(true);
        let open_folder_btn = Button::with_label("Open Folder");
        saved_row.append(&saved_entry);
        saved_row.append(&open_folder_btn);
        if item.status == PersistedStatus::Completed {
            let open_file_btn = Button::with_label("Open File");
            open_file_btn.set_sensitive(!item.file_missing);
            let file_path = item.dest_path.clone();
            let rt_file = self.rt.clone();
            open_file_btn.connect_clicked(move |_| open_path_async(&rt_file, file_path.clone()));
            saved_row.append(&open_file_btn);
        }
        {
            let folder_path = parent_folder(&item.dest_path).to_path_buf();
            let rt_folder = self.rt.clone();
            open_folder_btn
                .connect_clicked(move |_| open_path_async(&rt_folder, folder_path.clone()));
        }

        let mut row_idx = 0;
        attach_kv_row(&grid, row_idx, "File Size:", &size_lbl);
        row_idx += 1;
        attach_kv_row(&grid, row_idx, "Status:", &status_box);
        row_idx += 1;
        attach_kv_row(&grid, row_idx, "Saved To:", &saved_row);
        row_idx += 1;

        if let Some(temp_path) = &item.temp_path {
            let temp_entry = Entry::new();
            temp_entry.set_text(&temp_path.to_string_lossy());
            temp_entry.set_editable(false);
            temp_entry.set_hexpand(true);
            attach_kv_row(&grid, row_idx, "Temp Path:", &temp_entry);
            row_idx += 1;
        }

        let url_editable = matches!(
            item.status,
            PersistedStatus::Paused | PersistedStatus::Failed
        );
        let url_row = GtkBox::new(Orientation::Horizontal, 6);
        url_row.set_hexpand(true);
        let url_entry = Entry::new();
        url_entry.set_text(&item.url);
        url_entry.set_editable(url_editable);
        url_entry.set_hexpand(true);
        url_row.append(&url_entry);
        let copy_btn = Button::with_label("Copy");
        let copy_gen = Rc::new(Cell::new(0u64));
        let url_entry_copy = url_entry.downgrade();
        let ctrl_copy = self.clone();
        copy_btn.connect_clicked(move |btn| {
            let Some(entry) = url_entry_copy.upgrade() else {
                return;
            };
            let current_url = entry.text();
            if copy_to_clipboard(&current_url) {
                ctrl_copy.set_transient_status("URL copied to clipboard");
                let gen = copy_gen.get().wrapping_add(1);
                copy_gen.set(gen);
                btn.set_label("Copied");
                let btn_reset = btn.downgrade();
                let gen_check = copy_gen.clone();
                glib::timeout_add_local_once(Duration::from_secs(2), move || {
                    if gen_check.get() == gen {
                        if let Some(b) = btn_reset.upgrade() {
                            b.set_label("Copy");
                        }
                    }
                });
            }
        });
        url_row.append(&copy_btn);
        attach_kv_row(&grid, row_idx, "URL:", &url_row);
        row_idx += 1;

        let url_err_lbl = Label::new(None);
        url_err_lbl.set_halign(Align::Start);
        url_err_lbl.set_wrap(true);
        url_err_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        url_err_lbl.set_max_width_chars(52);
        url_err_lbl.add_css_class("lindm-status-error");
        url_err_lbl.set_visible(false);
        if url_editable {
            grid.attach(&url_err_lbl, 1, row_idx, 1, 1);
            row_idx += 1;
        }

        let referer_val = item
            .referer
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let referer_row = GtkBox::new(Orientation::Horizontal, 6);
        referer_row.set_hexpand(true);
        let referer_entry = Entry::new();
        referer_entry.set_text(referer_val.unwrap_or("-"));
        referer_entry.set_editable(false);
        referer_entry.set_hexpand(true);
        referer_row.append(&referer_entry);
        if let Some(ref_url) = referer_val {
            if validate_download_url(ref_url).is_ok() {
                let show_page_btn = Button::with_label("Show Page");
                let ref_owned = ref_url.to_string();
                let rt_ref = self.rt.clone();
                show_page_btn.connect_clicked(move |_| {
                    let target = ref_owned.clone();
                    rt_ref.spawn(async move {
                        open_http_url(&target).await;
                    });
                });
                referer_row.append(&show_page_btn);
            }
        }
        attach_kv_row(&grid, row_idx, "Page URL:", &referer_row);
        row_idx += 1;

        let added_lbl = Label::new(Some(&format_timestamp_local(item.created_at)));
        added_lbl.set_halign(Align::Start);
        added_lbl.add_css_class("lindm-mono");
        attach_kv_row(&grid, row_idx, "Added On:", &added_lbl);
        row_idx += 1;

        let updated_lbl = Label::new(Some(&format_timestamp_local(item.updated_at)));
        updated_lbl.set_halign(Align::Start);
        updated_lbl.add_css_class("lindm-mono");
        attach_kv_row(&grid, row_idx, "Last Try / Updated:", &updated_lbl);

        let prop_scroller = ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(PolicyType::Never)
            .child(&grid)
            .build();
        root.append(&prop_scroller);
        root.append(&Separator::new(Orientation::Horizontal));

        let footer = GtkBox::new(Orientation::Horizontal, 8);
        footer.set_halign(Align::End);

        let close_btn = Button::with_label(if url_editable { "Cancel" } else { "Close" });
        let dlg_close = dialog.downgrade();
        close_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_close.upgrade() {
                d.close();
            }
        });
        footer.append(&close_btn);

        let save_btn = Button::with_label("Save");
        save_btn.add_css_class("suggested-action");
        save_btn.add_css_class("lindm-primary-btn");
        if url_editable {
            save_btn.set_sensitive(false);
            footer.append(&save_btn);

            let orig_url = item.url.clone();
            let err_lbl_chg = url_err_lbl.downgrade();
            let save_btn_chg = save_btn.downgrade();
            url_entry.connect_changed(move |entry| {
                let (Some(err_lbl), Some(btn)) = (err_lbl_chg.upgrade(), save_btn_chg.upgrade())
                else {
                    return;
                };
                let text = entry.text().trim().to_string();
                if text == orig_url {
                    err_lbl.set_visible(false);
                    btn.set_sensitive(false);
                } else if let Err(err) = validate_download_url(&text) {
                    err_lbl.set_text(&err.to_string());
                    err_lbl.set_visible(true);
                    btn.set_sensitive(false);
                } else {
                    err_lbl.set_visible(false);
                    btn.set_sensitive(true);
                }
            });

            let save_btn_activate = save_btn.downgrade();
            url_entry.connect_activate(move |_| {
                if let Some(btn) = save_btn_activate.upgrade() {
                    if btn.is_sensitive() {
                        btn.emit_clicked();
                    }
                }
            });

            let ctrl_save = self.clone();
            let dl_id = item.id.clone();
            let entry_save = url_entry.downgrade();
            let err_save = url_err_lbl.downgrade();
            let dlg_save = dialog.downgrade();
            let save_btn_click = save_btn.downgrade();
            save_btn.connect_clicked(move |_| {
                let (Some(entry_w), Some(err_w), Some(btn_w)) = (
                    entry_save.upgrade(),
                    err_save.upgrade(),
                    save_btn_click.upgrade(),
                ) else {
                    return;
                };
                let new_url = entry_w.text().trim().to_string();
                if let Err(err) = validate_download_url(&new_url) {
                    err_w.set_text(&err.to_string());
                    err_w.set_visible(true);
                    return;
                }
                let Some(client) = ctrl_save.client.borrow().clone() else {
                    err_w.set_text("Not connected to LinDM.");
                    err_w.set_visible(true);
                    return;
                };
                btn_w.set_sensitive(false);
                let ctrl_done = ctrl_save.clone();
                let dl_id_req = dl_id.clone();
                let err_done = err_save.clone();
                let dlg_done = dlg_save.clone();
                let btn_done = save_btn_click.clone();
                spawn_rt_local(
                    &ctrl_save.rt,
                    async move { client.update_download_url(&dl_id_req, &new_url).await },
                    move |res| match res {
                        Ok(Ok(updated)) => {
                            let updated_id = updated.id.clone();
                            ctrl_done.model.borrow_mut().upsert_item(updated);
                            ctrl_done.rebuild_or_update_table();
                            ctrl_done.update_progress_window(&updated_id);
                            ctrl_done.set_transient_status("Download URL updated");
                            if let Some(d) = dlg_done.upgrade() {
                                d.close();
                            }
                        }
                        Ok(Err(err)) => {
                            if let Some(lbl) = err_done.upgrade() {
                                lbl.set_text(&err.to_string());
                                lbl.set_visible(true);
                            }
                            if let Some(btn) = btn_done.upgrade() {
                                btn.set_sensitive(true);
                            }
                        }
                        Err(err) => {
                            if let Some(lbl) = err_done.upgrade() {
                                lbl.set_text(&format!("Update task failed: {err}"));
                                lbl.set_visible(true);
                            }
                            if let Some(btn) = btn_done.upgrade() {
                                btn.set_sensitive(true);
                            }
                        }
                    },
                );
            });
        }

        root.append(&footer);

        let ctrl_close = self.clone();
        dialog.connect_close_request(move |_| {
            *ctrl_close.properties_dialog.borrow_mut() = None;
            glib::Propagation::Proceed
        });
        *self.properties_dialog.borrow_mut() = Some(dialog.clone());
        dialog.set_child(Some(&root));
        attach_escape_close(&dialog);
        dialog.present();
        if url_editable {
            url_entry.grab_focus();
        } else {
            close_btn.grab_focus();
        }
    }
}

pub(super) fn attach_kv_row(grid: &Grid, row: i32, key: &str, widget: &impl IsA<gtk4::Widget>) {
    let key_lbl = Label::new(Some(key));
    key_lbl.set_halign(Align::End);
    key_lbl.set_valign(Align::Start);
    key_lbl.add_css_class("lindm-kv-key");
    key_lbl.add_css_class("dim-label");
    let widget_ref: &gtk4::Widget = widget.as_ref();
    widget_ref.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
        key_lbl.upcast_ref()
    ])]);
    if let Some(child) = widget_ref.first_child() {
        if child.is::<Entry>() || child.is::<Label>() {
            child.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[
                key_lbl.upcast_ref()
            ])]);
        }
    }
    grid.attach(&key_lbl, 0, row, 1, 1);
    grid.attach(widget, 1, row, 1, 1);
}

pub(super) fn show_completion_dialog<F>(
    app: &Application,
    parent: &Window,
    item: &DownloadItem,
    rt: Arc<tokio::runtime::Runtime>,
    on_never_show: F,
) -> Window
where
    F: Fn() + 'static,
{
    let mut builder = Window::builder()
        .application(app)
        .title("Download Complete")
        .modal(false)
        .default_width(420)
        .resizable(false);
    if parent.is_visible() {
        builder = builder.transient_for(parent);
    }
    let dialog = builder.build();
    attach_dark_class_sync(&dialog);
    let window_group = isolate_window_in_group(&dialog);

    let root = GtkBox::new(Orientation::Vertical, 10);
    set_margins(&root, 18);

    let title = Label::new(Some(&item.filename));
    title.set_halign(Align::Start);
    title.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    title.set_max_width_chars(52);
    title.set_tooltip_text(Some(&item.filename));
    title.add_css_class("lindm-prop-title");

    let detail = Label::new(Some(&completion_dialog_subtitle(item)));
    detail.set_halign(Align::Start);
    detail.set_wrap(true);
    detail.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    detail.set_max_width_chars(52);
    detail.add_css_class("dim-label");

    let never_show_cb = CheckButton::with_label("Never show this again");
    never_show_cb.set_halign(Align::Start);

    root.append(&title);
    root.append(&detail);
    root.append(&never_show_cb);
    root.append(&Separator::new(Orientation::Horizontal));

    let actions = GtkBox::new(Orientation::Horizontal, 8);
    actions.set_halign(Align::End);

    let close_btn = Button::with_label("Close");
    let open_folder_btn = Button::with_label("Open Folder");
    let open_file_btn = Button::with_label("Open File");
    open_file_btn.add_css_class("suggested-action");
    open_file_btn.add_css_class("lindm-primary-btn");

    actions.append(&close_btn);
    actions.append(&open_folder_btn);
    actions.append(&open_file_btn);
    root.append(&actions);

    dialog.set_child(Some(&root));

    let handled_close = Cell::new(false);
    let cb_close = never_show_cb.downgrade();
    let group_holder = RefCell::new(Some(window_group));
    dialog.connect_close_request(move |_| {
        let _ = group_holder.borrow_mut().take();
        if !handled_close.replace(true) && cb_close.upgrade().is_some_and(|cb| cb.is_active()) {
            on_never_show();
        }
        glib::Propagation::Proceed
    });

    let file_path = item.dest_path.clone();
    let dlg_open_file = dialog.downgrade();
    let rt_file = rt.clone();
    open_file_btn.connect_clicked(move |_| {
        open_path_async(&rt_file, file_path.clone());
        if let Some(d) = dlg_open_file.upgrade() {
            d.close();
        }
    });

    let folder_path = parent_folder(&item.dest_path).to_path_buf();
    let dlg_open_folder = dialog.downgrade();
    open_folder_btn.connect_clicked(move |_| {
        open_path_async(&rt, folder_path.clone());
        if let Some(d) = dlg_open_folder.upgrade() {
            d.close();
        }
    });

    let dlg_close = dialog.downgrade();
    close_btn.connect_clicked(move |_| {
        if let Some(d) = dlg_close.upgrade() {
            d.close();
        }
    });

    dialog.set_default_widget(Some(&open_file_btn));
    attach_escape_close(&dialog);
    dialog.present();
    open_file_btn.grab_focus();
    dialog
}
