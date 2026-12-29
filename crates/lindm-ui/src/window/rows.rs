use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, FilterChange, Image, Label, Orientation, ProgressBar,
    StringObject,
};
use lindm_client::{
    classify_filename, count_label, format_bytes, format_row_metadata, format_row_primary_metric,
    format_row_size_slot, segment_fraction, DownloadView, FileKind, QueueFilter, RowMetadataTone,
};
use lindm_core::{PersistedStatus, SegmentSnapshot};

use super::UiController;

#[derive(Clone)]
pub(super) struct BoundTransferRow {
    pub(super) row_id: Rc<RefCell<String>>,
    pub(super) file_icon: Image,
    pub(super) filename_label: Label,
    pub(super) size_label: Label,
    pub(super) progress_bar: ProgressBar,
    pub(super) meta_label: Label,
    pub(super) metric_label: Label,
    pub(super) primary_action_btn: Button,
}

pub(super) fn set_label_if_changed(label: &Label, text: &str) {
    if label.text().as_str() != text {
        label.set_text(text);
    }
}

pub(super) fn set_visible_if_changed(widget: &impl IsA<gtk4::Widget>, visible: bool) {
    if widget.is_visible() != visible {
        widget.set_visible(visible);
    }
}

pub(super) fn set_css_class_state(widget: &impl IsA<gtk4::Widget>, class: &str, enabled: bool) {
    if widget.has_css_class(class) != enabled {
        if enabled {
            widget.add_css_class(class);
        } else {
            widget.remove_css_class(class);
        }
    }
}

pub(super) fn set_fraction_if_changed(bar: &ProgressBar, frac: f64) {
    if (bar.fraction() - frac).abs() > f64::EPSILON {
        bar.set_fraction(frac);
    }
}

impl BoundTransferRow {
    pub(super) fn apply_view(&self, view: &DownloadView) {
        let icon_name = icon_name_for_filename(&view.item.filename);
        if self.file_icon.icon_name().as_deref() != Some(icon_name) {
            self.file_icon.set_icon_name(Some(icon_name));
        }
        set_label_if_changed(&self.filename_label, &view.item.filename);
        let dest = view.item.dest_path.to_string_lossy();
        if self.filename_label.tooltip_text().as_deref() != Some(dest.as_ref()) {
            self.filename_label.set_tooltip_text(Some(dest.as_ref()));
        }
        self.apply_progress_view(view);
        self.apply_primary_action(view);
    }

    fn apply_progress_view(&self, view: &DownloadView) {
        set_label_if_changed(&self.size_label, &format_row_size_slot(view));

        let (metric_text, metric_active) = format_row_primary_metric(view);
        set_label_if_changed(&self.metric_label, &metric_text);
        set_css_class_state(
            &self.metric_label,
            "lindm-status-downloading",
            metric_active,
        );
        set_css_class_state(&self.metric_label, "dim-label", !metric_active);

        if let Some(frac) = view.inline_progress_fraction() {
            set_css_class_state(
                &self.progress_bar,
                "lindm-inline-paused",
                view.item.status == PersistedStatus::Paused,
            );
            set_fraction_if_changed(&self.progress_bar, frac);
            set_visible_if_changed(&self.progress_bar, true);
        } else {
            reset_status_bar_widget(&self.progress_bar);
        }

        let (meta_text, meta_tone) = format_row_metadata(view);
        let meta_cls = row_metadata_css_class(meta_tone);
        set_label_if_changed(&self.meta_label, &meta_text);
        for cls in [
            "lindm-status-complete",
            "lindm-status-downloading",
            "lindm-status-warning",
            "lindm-status-error",
            "dim-label",
        ] {
            set_css_class_state(&self.meta_label, cls, cls == meta_cls);
        }
        let error_tip = (view.item.status == PersistedStatus::Failed)
            .then_some(view.item.last_error.as_deref())
            .flatten();
        if self.meta_label.tooltip_text().as_deref() != error_tip {
            self.meta_label.set_tooltip_text(error_tip);
        }
    }

    fn apply_primary_action(&self, view: &DownloadView) {
        match view.item.status {
            PersistedStatus::Downloading | PersistedStatus::Queued => {
                self.primary_action_btn
                    .set_icon_name("media-playback-pause-symbolic");
                self.primary_action_btn.set_tooltip_text(Some("Pause"));
                self.primary_action_btn
                    .update_property(&[gtk4::accessible::Property::Label("Pause")]);
                self.primary_action_btn.set_visible(true);
                self.primary_action_btn.set_sensitive(true);
            }
            PersistedStatus::Paused | PersistedStatus::Failed => {
                self.primary_action_btn
                    .set_icon_name("media-playback-start-symbolic");
                self.primary_action_btn.set_tooltip_text(Some("Resume"));
                self.primary_action_btn
                    .update_property(&[gtk4::accessible::Property::Label("Resume")]);
                self.primary_action_btn.set_visible(true);
                self.primary_action_btn.set_sensitive(true);
            }
            PersistedStatus::Completed => {
                self.primary_action_btn
                    .set_icon_name("folder-open-symbolic");
                self.primary_action_btn
                    .set_tooltip_text(Some("Open Folder"));
                self.primary_action_btn
                    .update_property(&[gtk4::accessible::Property::Label("Open Folder")]);
                self.primary_action_btn.set_visible(true);
                self.primary_action_btn
                    .set_sensitive(!view.item.file_missing);
            }
        }
    }
}

const fn row_metadata_css_class(tone: RowMetadataTone) -> &'static str {
    match tone {
        RowMetadataTone::Muted => "dim-label",
        RowMetadataTone::Complete => "lindm-status-complete",
        RowMetadataTone::Warning => "lindm-status-warning",
        RowMetadataTone::Error => "lindm-status-error",
    }
}

pub(super) struct SegmentRowWidgets {
    pub(super) container: GtkBox,
    id_label: Label,
    range_label: Label,
    progress_bar: ProgressBar,
    detail_label: Label,
}

impl UiController {
    pub(super) fn rebuild_or_update_table(&self) {
        let model_ids: HashSet<String> = self
            .model
            .borrow()
            .iter()
            .map(|v| v.item.id.clone())
            .collect();

        let n_items = self.list_store.n_items();
        let mut existing_ids = HashSet::with_capacity(n_items as usize);
        let mut remove_runs: Vec<(u32, u32)> = Vec::new();
        for pos in 0..n_items {
            if let Some(so) = self.list_store.item(pos).and_downcast::<StringObject>() {
                let id = so.string();
                if !model_ids.contains(id.as_str()) {
                    if let Some((_, len)) = remove_runs
                        .last_mut()
                        .filter(|(start, len)| *start + *len == pos)
                    {
                        *len += 1;
                    } else {
                        remove_runs.push((pos, 1));
                    }
                } else {
                    existing_ids.insert(id.to_string());
                }
            }
        }
        let mut structure_changed = !remove_runs.is_empty();
        let to_append: Vec<StringObject> = self
            .model
            .borrow()
            .iter()
            .filter(|v| !existing_ids.contains(&v.item.id))
            .map(|v| StringObject::new(&v.item.id))
            .collect();
        if remove_runs.len() > 16 {
            let mut replacement = Vec::with_capacity(existing_ids.len() + to_append.len());
            for pos in 0..n_items {
                if let Some(so) = self.list_store.item(pos).and_downcast::<StringObject>() {
                    if model_ids.contains(so.string().as_str()) {
                        replacement.push(so);
                    }
                }
            }
            replacement.extend(to_append);
            self.list_store.splice(0, n_items, &replacement);
        } else {
            for (start, len) in remove_runs.into_iter().rev() {
                self.list_store.splice(start, len, &[] as &[StringObject]);
            }
            if !to_append.is_empty() {
                structure_changed = true;
                self.list_store.extend_from_slice(&to_append);
            }
        }

        {
            let model = self.model.borrow();
            let bound = self.bound_rows.borrow();
            for (id, row) in bound.iter() {
                if let Some(view) = model.get(id) {
                    row.apply_view(view);
                }
            }
        }

        if structure_changed
            || !self.search_query.borrow().is_empty()
            || self.active_filter.get() != QueueFilter::All
        {
            self.custom_filter.changed(FilterChange::Different);
        }
        self.re_sort_table();
        self.update_search_and_empty_state();
        self.sync_selected_ids_from_selection();
        self.sync_tray_badge();
    }

    pub(super) fn update_single_row(&self, id: &str, status_changed: bool) {
        {
            let model = self.model.borrow();
            let Some(view) = model.get(id) else {
                return;
            };
            if let Some(row) = self.bound_rows.borrow().get(id) {
                if status_changed {
                    row.apply_view(view);
                } else {
                    row.apply_progress_view(view);
                }
            }
        }

        if status_changed {
            if self.active_filter.get() != QueueFilter::All {
                self.custom_filter.changed(FilterChange::Different);
            }
            self.re_sort_table();
            self.refresh_toolbar_sensitivity();
            self.refresh_status_counts();
        } else {
            self.refresh_footer_speed();
        }
        if self.selected_ids.borrow().iter().any(|s| s == id) {
            self.refresh_drawer();
        }
    }

    pub(super) fn remove_row_widget(&self, id: &str) {
        for pos in 0..self.list_store.n_items() {
            if let Some(so) = self.list_store.item(pos).and_downcast::<StringObject>() {
                if so.string() == id {
                    self.list_store.remove(pos);
                    break;
                }
            }
        }
        self.bound_rows.borrow_mut().remove(id);
        self.update_search_and_empty_state();
        self.sync_selected_ids_from_selection();
        self.sync_tray_badge();
    }

    pub(super) fn refresh_toolbar_sensitivity(&self) {
        let s = self.selection_summary();
        let has_sel = s.total > 0;
        self.selection_actions_box.set_visible(has_sel);
        let pause_txt = count_label("Pause", s.pausable, s.total);
        let resume_txt = count_label("Resume", s.resumable, s.total);
        let delete_txt = count_label("Delete", s.total, s.total);
        self.pause_btn_label.set_text(&pause_txt);
        self.resume_btn_label.set_text(&resume_txt);
        self.delete_btn_label.set_text(&delete_txt);
        self.pause_btn
            .update_property(&[gtk4::accessible::Property::Label(&pause_txt)]);
        self.resume_btn
            .update_property(&[gtk4::accessible::Property::Label(&resume_txt)]);
        self.delete_btn
            .update_property(&[gtk4::accessible::Property::Label(&delete_txt)]);
        self.pause_btn.set_sensitive(s.pausable > 0);
        self.pause_btn.set_visible(s.pausable > 0);
        self.resume_btn.set_sensitive(s.resumable > 0);
        self.resume_btn.set_visible(s.resumable > 0);
        self.delete_btn.set_sensitive(has_sel);
    }

    pub(super) fn refresh_drawer(&self) {
        if !self.drawer_revealer.reveals_child() {
            return;
        }

        let ids = self.selected_ids.borrow();
        if ids.len() > 1 {
            self.drawer_title.set_text("Connection Segments");
            self.drawer_subtitle.set_text(&format!(
                "{} downloads selected. Select a single download to inspect segments.",
                ids.len()
            ));
            self.clear_segment_rows();
            return;
        }
        let selected_id = ids.first().cloned();
        drop(ids);

        let model = self.model.borrow();
        let Some(view) = selected_id.as_deref().and_then(|id| model.get(id)) else {
            drop(model);
            self.drawer_title.set_text("Connection Segments");
            self.drawer_subtitle
                .set_text("Select a download to see active connections.");
            self.clear_segment_rows();
            return;
        };

        let seg_count = view.item.segments.len();
        set_label_if_changed(
            &self.drawer_title,
            &format!(
                "{} ({} segment{})",
                view.item.filename,
                seg_count,
                if seg_count == 1 { "" } else { "s" }
            ),
        );
        let subtitle = match (view.item.status, view.item.last_error.as_deref()) {
            (PersistedStatus::Failed, Some(err)) => format!("Error: {err}"),
            _ => format!("{}  ->  {}", view.item.url, view.item.dest_path.display()),
        };
        set_label_if_changed(&self.drawer_subtitle, &subtitle);

        let mut rows = self.segment_rows.borrow_mut();
        while rows.len() > seg_count {
            if let Some(extra) = rows.pop() {
                self.segment_box.remove(&extra.container);
            }
        }
        while rows.len() < seg_count {
            let seg_row = create_segment_row();
            self.segment_box.append(&seg_row.container);
            rows.push(seg_row);
        }

        for (widget, seg) in rows.iter().zip(view.item.segments.iter()) {
            apply_segment_to_row(widget, seg);
        }
    }

    pub(super) fn clear_segment_rows(&self) {
        let mut rows = self.segment_rows.borrow_mut();
        for seg_row in rows.drain(..) {
            self.segment_box.remove(&seg_row.container);
        }
    }

    pub(super) fn sync_tray_badge(&self) {
        let active = self.model.borrow().active_count();
        if let Some(tx) = self.tray_active_tx.borrow().as_ref() {
            tx.send_if_modified(|current| {
                if *current == active {
                    false
                } else {
                    *current = active;
                    true
                }
            });
        }
    }
}

pub(super) fn icon_name_for_filename(filename: &str) -> &'static str {
    match classify_filename(filename) {
        FileKind::DiskImage => "media-optical-symbolic",
        FileKind::Archive => "package-x-generic-symbolic",
        FileKind::Video => "video-x-generic-symbolic",
        FileKind::Audio => "audio-x-generic-symbolic",
        FileKind::Image => "image-x-generic-symbolic",
        FileKind::Document => "x-office-document-symbolic",
        FileKind::Executable => "application-x-executable-symbolic",
        FileKind::Generic => "text-x-generic-symbolic",
    }
}

pub(super) fn reset_status_bar_widget(bar: &ProgressBar) {
    bar.set_visible(false);
    bar.set_fraction(0.0);
    bar.remove_css_class("lindm-inline-paused");
}

pub(super) fn create_segment_row() -> SegmentRowWidgets {
    let container = GtkBox::new(Orientation::Horizontal, 8);
    container.set_valign(Align::Center);

    let id_label = Label::new(None);
    id_label.set_halign(Align::Start);
    id_label.set_width_chars(8);
    id_label.add_css_class("lindm-numeric");

    let range_label = Label::new(None);
    range_label.set_halign(Align::Start);
    range_label.set_width_chars(22);
    range_label.add_css_class("dim-label");
    range_label.add_css_class("lindm-numeric");

    let progress_bar = ProgressBar::new();
    progress_bar.set_hexpand(true);
    progress_bar.set_valign(Align::Center);
    progress_bar.add_css_class("lindm-seg-progress");
    progress_bar.add_css_class("lindm-inline-progress");

    let detail_label = Label::new(None);
    detail_label.set_halign(Align::End);
    detail_label.set_width_chars(16);
    detail_label.add_css_class("lindm-numeric");

    container.append(&id_label);
    container.append(&range_label);
    container.append(&progress_bar);
    container.append(&detail_label);

    SegmentRowWidgets {
        container,
        id_label,
        range_label,
        progress_bar,
        detail_label,
    }
}

pub(super) fn apply_segment_to_row(w: &SegmentRowWidgets, seg: &SegmentSnapshot) {
    set_label_if_changed(&w.id_label, &format!("Conn #{}", seg.segment_id + 1));

    let range_text = if seg.end_byte > seg.start_byte {
        format!(
            "{} - {}",
            format_bytes(seg.start_byte),
            format_bytes(seg.end_byte)
        )
    } else {
        format!("{} - stream", format_bytes(seg.start_byte))
    };
    set_label_if_changed(&w.range_label, &range_text);

    let frac = segment_fraction(seg);
    set_fraction_if_changed(&w.progress_bar, frac);

    let done = seg.written_byte.saturating_sub(seg.start_byte);
    let detail = if seg.completed {
        format!("{} · Done", format_bytes(done))
    } else if seg.end_byte > seg.start_byte {
        format!("{:.0}% ({})", frac * 100.0, format_bytes(done))
    } else {
        format!("{} · Active", format_bytes(done))
    };
    set_label_if_changed(&w.detail_label, &detail);
}
