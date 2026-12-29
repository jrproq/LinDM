use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, FilterChange, Label, Orientation, Overlay, ToggleButton};
use lindm_client::{QueueCounts, QueueFilter};

use super::{UiController, NARROW_RAIL_BREAKPOINT, RAIL_COMPACT_WIDTH, RAIL_EXPANDED_WIDTH};

pub(super) const fn filter_icon_name(filter: QueueFilter) -> &'static str {
    match filter {
        QueueFilter::All => "folder-download-symbolic",
        QueueFilter::Active => "media-playback-start-symbolic",
        QueueFilter::Paused => "media-playback-pause-symbolic",
        QueueFilter::Completed => "object-select-symbolic",
        QueueFilter::Failed => "dialog-error-symbolic",
    }
}

pub(super) struct NavButtonWidgets {
    pub(super) button: ToggleButton,
    pub(super) inner_row: GtkBox,
    pub(super) label: Label,
    pub(super) count_label: Label,
}

pub(super) fn wrap_nav_button_with_pill(inner_row: &GtkBox) -> Overlay {
    let overlay = Overlay::new();
    overlay.set_child(Some(inner_row));
    let indicator = GtkBox::new(Orientation::Vertical, 0);
    indicator.set_size_request(3, 16);
    indicator.set_halign(Align::Start);
    indicator.set_valign(Align::Center);
    indicator.set_can_target(false);
    indicator.add_css_class("lindm-nav-indicator");
    indicator.set_accessible_role(gtk4::AccessibleRole::Presentation);
    overlay.add_overlay(&indicator);
    overlay
}

impl UiController {
    pub(super) fn set_rail_compact(&self, compact: bool) {
        if self.rail_is_compact.replace(compact) == compact {
            return;
        }
        let width = if compact {
            RAIL_COMPACT_WIDTH
        } else {
            RAIL_EXPANDED_WIDTH
        };
        self.rail_top.set_width_request(width);
        self.rail_box.set_width_request(width);
        if compact {
            self.window.add_css_class("lindm-rail-compact");
        } else {
            self.window.remove_css_class("lindm-rail-compact");
        }
        self.brand_icon.set_visible(!compact);
        self.brand_wordmark.set_visible(!compact);
        self.rail_toggle_btn.set_hexpand(compact);
        self.rail_toggle_btn
            .set_halign(if compact { Align::Center } else { Align::End });
        let toggle_label = if compact {
            "Expand sidebar"
        } else {
            "Collapse sidebar"
        };
        self.rail_toggle_btn.set_tooltip_text(Some(toggle_label));
        self.rail_toggle_btn
            .update_property(&[gtk4::accessible::Property::Label(toggle_label)]);
        let nav_row_align = if compact { Align::Center } else { Align::Fill };
        self.add_btn_label.set_visible(!compact);
        self.settings_nav_label.set_visible(!compact);
        self.settings_nav_inner.set_halign(nav_row_align);
        for nav in &self.nav_buttons {
            nav.label.set_visible(!compact);
            nav.inner_row.set_halign(nav_row_align);
            if compact {
                nav.count_label.set_visible(false);
            }
        }
        if !compact {
            self.refresh_queue_counts();
        }
    }

    pub(super) fn sync_rail_for_window_width(&self, width: i32) {
        if width <= 0 {
            return;
        }
        let auto_compact = width <= NARROW_RAIL_BREAKPOINT;
        let compact = self.rail_manual_compact.get().unwrap_or(auto_compact);
        self.set_rail_compact(compact);
    }

    pub(super) fn is_settings_open(&self) -> bool {
        self.workspace_stack.visible_child_name().as_deref() == Some("settings")
    }

    pub(super) fn set_queue_filter(&self, filter: QueueFilter) {
        if self.is_settings_open() {
            self.close_inline_settings();
        }
        if self.active_filter.replace(filter) != filter {
            self.custom_filter.changed(FilterChange::Different);
            self.selection_model.unselect_all();
        }
        self.view_title_label.set_text(filter.label());
        self.update_search_and_empty_state();
        self.sync_selected_ids_from_selection();
    }

    pub(super) fn refresh_queue_counts(&self) {
        let counts = QueueCounts::from_model(&self.model.borrow());
        let compact = self.rail_is_compact.get();
        for (idx, filter) in QueueFilter::ALL.iter().enumerate() {
            let n = counts.for_filter(*filter);
            let nav = &self.nav_buttons[idx];
            let text = n.to_string();
            if nav.count_label.text().as_str() != text {
                nav.count_label.set_text(&text);
            }
            // Omit zero count badges to keep the sidebar calm when idle.
            nav.count_label.set_visible(!compact && n > 0);
        }
        if !self.is_settings_open() {
            let active_count = counts.for_filter(self.active_filter.get());
            if active_count > 0 {
                self.view_count_pill.set_text(&active_count.to_string());
                self.view_count_pill.set_visible(true);
            } else {
                self.view_count_pill.set_visible(false);
            }
        }
    }
}
