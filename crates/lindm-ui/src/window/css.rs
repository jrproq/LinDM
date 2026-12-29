use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{CssProvider, Window};
use lindm_client::UiTheme;

use super::{animations_enabled, APP_ICON_NAME};

const COMPACT_CSS: &str = r#"
/* LinDM Obsidian Slate & Signal Tangerine Transfer Workbench (GTK4, Light/Dark/HighContrast) */

/* Base Light Theme (Clean Paper & Obsidian Ink) */
window.lindm-light:not(.lindm-hc) {
    background-color: #FFFFFF;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) .dim-label {
    color: #4E5B6E;
    opacity: 1.0;
}
window.lindm-light:not(.lindm-hc) separator {
    background-color: #E2E7EF;
    min-height: 1px;
    min-width: 1px;
}
window.lindm-light:not(.lindm-hc) entry,
window.lindm-light:not(.lindm-hc) passwordentry,
window.lindm-light:not(.lindm-hc) spinbutton {
    background-image: none;
    background-color: #FFFFFF;
    color: #111621;
    border: 1px solid #687486;
    border-radius: 6px;
    box-shadow: none;
    transition: border-color 120ms ease-out, box-shadow 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) entry:disabled,
window.lindm-light:not(.lindm-hc) passwordentry:disabled,
window.lindm-light:not(.lindm-hc) spinbutton:disabled {
    background-color: #F4F6F9;
    color: #4E5B6E;
    border-color: #CBD5E1;
}
window.lindm-light:not(.lindm-hc) entry placeholder,
window.lindm-light:not(.lindm-hc) passwordentry placeholder {
    color: #4E5B6E;
}
window.lindm-light:not(.lindm-hc) spinbutton > text {
    background-color: transparent;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) spinbutton > button {
    background-image: none;
    background-color: transparent;
    color: #111621;
    border: none;
    box-shadow: none;
    transition: background-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) spinbutton > button:hover {
    background-color: #ECEFF5;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link) {
    background-image: none;
    background-color: #F6F8FB;
    color: #111621;
    border: 1px solid #687486;
    border-radius: 6px;
    box-shadow: none;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:hover,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):hover {
    background-color: #ECEFF5;
    border-color: #111621;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:active,
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:checked,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):active {
    background-color: #DDE4EE;
    border-color: #111621;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:disabled,
window.lindm-light:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):disabled {
    background-color: #F4F6F9;
    color: #4E5B6E;
    border-color: #CBD5E1;
    opacity: 0.72;
}
window.lindm-light:not(.lindm-hc) popover > contents {
    background-image: none;
    background-color: #FFFFFF;
    color: #111621;
    border: 1px solid #687486;
    border-radius: 8px;
}
window.lindm-light:not(.lindm-hc) popover listview,
window.lindm-light:not(.lindm-hc) popover listview > row,
window.lindm-light:not(.lindm-hc) popover.menu modelbutton {
    background-color: transparent;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) popover listview > row:hover,
window.lindm-light:not(.lindm-hc) popover.menu modelbutton:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) popover.menu modelbutton:focus-visible {
    background-color: #ECEFF5;
    outline: 1.5px solid #334155;
    outline-offset: -2px;
}
window.lindm-light:not(.lindm-hc) popover.menu modelbutton:disabled {
    color: #4E5B6E;
    opacity: 0.48;
}
window.lindm-light:not(.lindm-hc) popover listview > row:selected,
window.lindm-light:not(.lindm-hc) popover listview > row:selected:hover {
    background-color: #E6ECF4;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) checkbutton > label {
    color: #111621;
}
window.lindm-light:not(.lindm-hc) checkbutton > check {
    background-image: none;
    background-color: #FFFFFF;
    border: 1.5px solid #687486;
    border-radius: 4px;
    color: transparent;
    box-shadow: none;
    min-width: 16px;
    min-height: 16px;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) checkbutton:hover > check {
    border-color: #111621;
    background-color: #F4F6F9;
}
window.lindm-light:not(.lindm-hc) checkbutton:checked > check {
    background-image: none;
    background-color: #334155;
    border-color: #334155;
    color: #FFFFFF;
    -gtk-icon-source: -gtk-icontheme("object-select-symbolic");
}
window.lindm-light:not(.lindm-hc) checkbutton:checked:hover > check {
    background-color: #1E293B;
    border-color: #1E293B;
    color: #FFFFFF;
}
window.lindm-light:not(.lindm-hc) checkbutton:disabled > check,
window.lindm-light:not(.lindm-hc) checkbutton:disabled > radio {
    opacity: 0.5;
}
window.lindm-light:not(.lindm-hc) checkbutton > radio {
    background-image: none;
    background-color: #FFFFFF;
    border: 1.5px solid #687486;
    border-radius: 999px;
    box-shadow: none;
    min-width: 16px;
    min-height: 16px;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) checkbutton:hover > radio {
    border-color: #111621;
    background-color: #F4F6F9;
}
window.lindm-light:not(.lindm-hc) checkbutton:checked > radio {
    background-image: none;
    background-color: #334155;
    border-color: #334155;
    color: #FFFFFF;
}
window.lindm-light:not(.lindm-hc) checkbutton:checked:hover > radio {
    background-color: #1E293B;
    border-color: #1E293B;
    color: #FFFFFF;
}
window.lindm-light:not(.lindm-hc) switch.lindm-switch {
    background-image: none;
    background-color: #CBD5E1;
    border: 1px solid #687486;
    border-radius: 999px;
    min-width: 38px;
    min-height: 22px;
    padding: 2px;
    box-shadow: none;
    color: transparent;
    transition: background-color 140ms ease-out, border-color 140ms ease-out;
}
window.lindm-light:not(.lindm-hc) switch.lindm-switch > slider {
    background-image: none;
    background-color: #FFFFFF;
    border: none;
    border-radius: 999px;
    min-width: 16px;
    min-height: 16px;
    box-shadow: 0 1px 2px rgba(17, 22, 33, 0.20);
    transition: transform 140ms ease-out, background-color 140ms ease-out;
}
window.lindm-light:not(.lindm-hc) switch.lindm-switch:checked {
    background-color: #334155;
    border-color: #334155;
}
window.lindm-light:not(.lindm-hc) switch.lindm-switch:disabled {
    opacity: 0.45;
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header windowcontrols > button {
    background-image: none;
    background-color: transparent;
    color: #4E5B6E;
    border: none;
    border-radius: 6px;
    box-shadow: none;
    min-width: 26px;
    min-height: 26px;
    padding: 2px;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header windowcontrols > button:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header windowcontrols > button.close:hover {
    background-color: #B91C1C;
    color: #FFFFFF;
}

/* Base Dark Theme (Obsidian Slate Workbench) */
window.lindm-dark:not(.lindm-hc) {
    background-color: #0F131A;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) .dim-label {
    color: #9CA8BC;
    opacity: 1.0;
}
window.lindm-dark:not(.lindm-hc) separator {
    background-color: #202736;
    min-height: 1px;
    min-width: 1px;
}
window.lindm-dark:not(.lindm-hc) entry,
window.lindm-dark:not(.lindm-hc) passwordentry,
window.lindm-dark:not(.lindm-hc) spinbutton {
    background-image: none;
    background-color: #0C1016;
    color: #EDF1F7;
    border: 1px solid #6D7A8E;
    border-radius: 6px;
    box-shadow: none;
    transition: border-color 120ms ease-out, box-shadow 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) entry:disabled,
window.lindm-dark:not(.lindm-hc) passwordentry:disabled,
window.lindm-dark:not(.lindm-hc) spinbutton:disabled {
    background-color: #141923;
    color: #9CA8BC;
    border-color: rgba(255, 255, 255, 0.12);
}
window.lindm-dark:not(.lindm-hc) entry placeholder,
window.lindm-dark:not(.lindm-hc) passwordentry placeholder {
    color: #9CA8BC;
}
window.lindm-dark:not(.lindm-hc) spinbutton > text {
    background-color: transparent;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) spinbutton > button {
    background-image: none;
    background-color: transparent;
    color: #EDF1F7;
    border: none;
    box-shadow: none;
    transition: background-color 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) spinbutton > button:hover {
    background-color: #1A202D;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link) {
    background-image: none;
    background-color: #181E2A;
    color: #EDF1F7;
    border: 1px solid #6D7A8E;
    border-radius: 6px;
    box-shadow: none;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:hover,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):hover {
    background-color: #1E2636;
    border-color: #9CA8BC;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:active,
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:checked,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):active {
    background-color: #242D40;
    border-color: #9CA8BC;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) dropdown:not(.lindm-sort-dropdown) > button:disabled,
window.lindm-dark:not(.lindm-hc) box > button:not(.flat):not(.suggested-action):not(.destructive-action):not(.lindm-danger-subtle):not(.link):disabled {
    background-color: #141923;
    color: #9CA8BC;
    border-color: rgba(255, 255, 255, 0.12);
    opacity: 0.72;
}
window.lindm-dark:not(.lindm-hc) popover > contents {
    background-image: none;
    background-color: #181E2A;
    color: #EDF1F7;
    border: 1px solid #6D7A8E;
    border-radius: 8px;
}
window.lindm-dark:not(.lindm-hc) popover listview,
window.lindm-dark:not(.lindm-hc) popover listview > row,
window.lindm-dark:not(.lindm-hc) popover.menu modelbutton {
    background-color: transparent;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) popover listview > row:hover,
window.lindm-dark:not(.lindm-hc) popover.menu modelbutton:hover {
    background-color: #1E2636;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) popover.menu modelbutton:focus-visible {
    background-color: #1E2636;
    outline: 1.5px solid #CBD5E1;
    outline-offset: -2px;
}
window.lindm-dark:not(.lindm-hc) popover.menu modelbutton:disabled {
    color: #9CA8BC;
    opacity: 0.48;
}
window.lindm-dark:not(.lindm-hc) popover listview > row:selected,
window.lindm-dark:not(.lindm-hc) popover listview > row:selected:hover {
    background-color: #242D40;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) checkbutton > label {
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) checkbutton > check {
    background-image: none;
    background-color: #0C1016;
    border: 1.5px solid #6D7A8E;
    border-radius: 4px;
    color: transparent;
    box-shadow: none;
    min-width: 16px;
    min-height: 16px;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) checkbutton:hover > check {
    border-color: #EDF1F7;
    background-color: #181E2A;
}
window.lindm-dark:not(.lindm-hc) checkbutton:checked > check {
    background-image: none;
    background-color: #5E718D;
    border-color: #5E718D;
    color: #EDF1F7;
    -gtk-icon-source: -gtk-icontheme("object-select-symbolic");
}
window.lindm-dark:not(.lindm-hc) checkbutton:checked:hover > check {
    background-color: #6E82A0;
    border-color: #6E82A0;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) checkbutton:disabled > check,
window.lindm-dark:not(.lindm-hc) checkbutton:disabled > radio {
    opacity: 0.5;
}
window.lindm-dark:not(.lindm-hc) checkbutton > radio {
    background-image: none;
    background-color: #0C1016;
    border: 1.5px solid #6D7A8E;
    border-radius: 999px;
    box-shadow: none;
    min-width: 16px;
    min-height: 16px;
    transition: background-color 120ms ease-out, border-color 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) checkbutton:hover > radio {
    border-color: #EDF1F7;
    background-color: #181E2A;
}
window.lindm-dark:not(.lindm-hc) checkbutton:checked > radio {
    background-image: none;
    background-color: #5E718D;
    border-color: #5E718D;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) checkbutton:checked:hover > radio {
    background-color: #6E82A0;
    border-color: #6E82A0;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) switch.lindm-switch {
    background-image: none;
    background-color: #202736;
    border: 1px solid #6D7A8E;
    border-radius: 999px;
    min-width: 38px;
    min-height: 22px;
    padding: 2px;
    box-shadow: none;
    color: transparent;
    transition: background-color 140ms ease-out, border-color 140ms ease-out;
}
window.lindm-dark:not(.lindm-hc) switch.lindm-switch > slider {
    background-image: none;
    background-color: #EDF1F7;
    border: none;
    border-radius: 999px;
    min-width: 16px;
    min-height: 16px;
    box-shadow: none;
    transition: transform 140ms ease-out, background-color 140ms ease-out;
}
window.lindm-dark:not(.lindm-hc) switch.lindm-switch:checked {
    background-color: #5E718D;
    border-color: #6D7A8E;
}
window.lindm-dark:not(.lindm-hc) switch.lindm-switch:disabled {
    opacity: 0.45;
}
window.lindm-dark:not(.lindm-hc) .lindm-workspace-header windowcontrols > button {
    background-image: none;
    background-color: transparent;
    color: #9CA8BC;
    border: none;
    border-radius: 6px;
    box-shadow: none;
    min-width: 26px;
    min-height: 26px;
    padding: 2px;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) .lindm-workspace-header windowcontrols > button:hover {
    background-color: #1A202D;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) .lindm-workspace-header windowcontrols > button.close:hover {
    background-color: #C82333;
    color: #FFFFFF;
}

/* Split Shell Titlebar + Left Navigation Rail */
.lindm-titlebar {
    padding: 0;
    margin: 0;
}
.lindm-rail-top,
.lindm-rail {
    border-right: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-rail-top,
window.lindm-light:not(.lindm-hc) .lindm-rail {
    background-color: #F4F6F9;
    border-right-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-rail-top,
window.lindm-dark:not(.lindm-hc) .lindm-rail {
    background-color: #0B0E13;
    border-right-color: #1C2230;
}
.lindm-rail-top {
    padding: 8px 12px;
    min-height: 46px;
}
.lindm-rail-compact .lindm-rail-top {
    padding: 0 10px;
}
.lindm-rail {
    padding: 8px 10px 10px 10px;
}
.lindm-rail-compact .lindm-rail {
    padding: 8px 6px 10px 6px;
}
.lindm-brand-wordmark {
    font-weight: 700;
    font-size: 1.02em;
    letter-spacing: -0.015em;
}
.lindm-rail-toggle-btn {
    min-width: 28px;
    min-height: 28px;
    padding: 2px;
    border-radius: 6px;
}

/* Workspace Header (open surface continuity, no harsh full-width bottom rule) */
.lindm-workspace-header {
    padding: 8px 18px;
    min-height: 46px;
}
window.lindm-light:not(.lindm-hc) .lindm-workspace-header {
    background-color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) .lindm-workspace-header {
    background-color: #0F131A;
}
.lindm-view-title {
    font-weight: 700;
    font-size: 1.10em;
    letter-spacing: -0.015em;
}
.lindm-count-pill {
    background-color: alpha(currentColor, 0.08);
    border-radius: 5px;
    padding: 1px 7px;
    font-size: 0.80em;
    font-weight: 600;
}
window.lindm-light:not(.lindm-hc) .lindm-count-pill {
    background-color: #ECEFF5;
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-count-pill {
    background-color: #181E2A;
    color: #9CA8BC;
}
.lindm-header-throughput {
    border-radius: 6px;
    padding: 3px 9px;
    font-size: 0.84em;
}
window.lindm-light:not(.lindm-hc) .lindm-header-throughput {
    background-color: #F6F8FB;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-throughput {
    background-color: #141923;
}

/* Primary CTA Button: Deepened Tangerine in Light, Signal Tangerine/Obsidian Ink in Dark */
button.suggested-action.lindm-primary-btn {
    border-radius: 6px;
    font-weight: 600;
    padding: 4px 10px;
    min-height: 30px;
    transition: background-color 110ms ease-out, border-color 110ms ease-out;
}
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn {
    background-image: none;
    background-color: #B54D04;
    color: #FFFFFF;
    border: 1px solid #B54D04;
}
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn:hover {
    background-color: #9E4303;
    border-color: #9E4303;
}
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn:active {
    background-color: #863802;
    border-color: #863802;
}
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn {
    background-image: none;
    background-color: #F1892D;
    color: #0B0E13;
    border: 1px solid #F1892D;
}
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn:hover {
    background-color: #F59A47;
    border-color: #F59A47;
}
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn:active {
    background-color: #D9751E;
    border-color: #D9751E;
}
button.suggested-action.lindm-primary-btn:disabled,
window.lindm-light:not(.lindm-hc) button.suggested-action.lindm-primary-btn:disabled,
window.lindm-dark:not(.lindm-hc) button.suggested-action.lindm-primary-btn:disabled {
    background-image: none;
    background-color: alpha(currentColor, 0.10);
    color: alpha(currentColor, 0.45);
    border-color: alpha(currentColor, 0.12);
}

/* Rail Navigation Buttons with Detached 3px x 16px Selection Pill */
.lindm-nav-btn {
    border-radius: 6px;
    padding: 0;
    min-height: 34px;
    -gtk-icon-palette: error currentColor, warning currentColor, success currentColor;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window:not(.lindm-hc) .lindm-nav-btn {
    border: none;
    box-shadow: none;
    background-image: none;
    background-color: transparent;
}
.lindm-nav-inner {
    padding: 6px 10px 6px 12px;
}
.lindm-rail-compact .lindm-nav-inner {
    padding: 6px;
}
.lindm-nav-indicator {
    min-width: 3px;
    min-height: 16px;
    border-radius: 2px;
    margin-left: 2px;
    background-color: transparent;
    opacity: 0.0;
    transition: opacity 130ms ease-out, background-color 130ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:checked .lindm-nav-indicator {
    background-color: #B54D04;
    opacity: 1.0;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:checked .lindm-nav-indicator {
    background-color: #F1892D;
    opacity: 1.0;
}
window.lindm-hc .lindm-nav-btn:checked .lindm-nav-indicator {
    background-color: currentColor;
    opacity: 1.0;
}
.lindm-rail.lindm-settings-open .lindm-nav-btn:checked:not(.lindm-settings-nav) .lindm-nav-indicator {
    opacity: 0.0;
}
window:not(.lindm-hc) .lindm-nav-btn:hover {
    background-color: alpha(currentColor, 0.06);
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn {
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn {
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:hover {
    background-color: #1A202D;
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:active {
    background-color: #DDE4EE;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:active {
    background-color: #242D40;
    color: #FFFFFF;
}
.lindm-nav-btn:checked {
    font-weight: 600;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:checked {
    background-color: #E6ECF4;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:checked {
    background-color: #1E2636;
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-nav-btn:focus-visible {
    outline: 1.5px solid #334155;
    outline-offset: -2px;
}
window.lindm-dark:not(.lindm-hc) .lindm-nav-btn:focus-visible {
    outline: 1.5px solid #CBD5E1;
    outline-offset: -2px;
}
window.lindm-light:not(.lindm-hc) .lindm-rail.lindm-settings-open .lindm-nav-btn:checked:not(.lindm-settings-nav),
window.lindm-dark:not(.lindm-hc) .lindm-rail.lindm-settings-open .lindm-nav-btn:checked:not(.lindm-settings-nav),
.lindm-rail.lindm-settings-open .lindm-nav-btn:checked:not(.lindm-settings-nav) {
    background-color: transparent;
    font-weight: 500;
}
window.lindm-dark:not(.lindm-hc) *:focus-visible {
    outline-color: #CBD5E1;
}
window.lindm-light:not(.lindm-hc) *:focus-visible {
    outline-color: #334155;
}
window.lindm-dark:not(.lindm-hc) entry:focus-within,
window.lindm-dark:not(.lindm-hc) passwordentry:focus-within,
window.lindm-dark:not(.lindm-hc) spinbutton:focus-within {
    border-color: #9CA8BC;
    box-shadow: inset 0 0 0 1px #9CA8BC;
}
window.lindm-light:not(.lindm-hc) entry:focus-within,
window.lindm-light:not(.lindm-hc) passwordentry:focus-within,
window.lindm-light:not(.lindm-hc) spinbutton:focus-within {
    border-color: #334155;
    box-shadow: inset 0 0 0 1px #334155;
}
.lindm-nav-count {
    font-size: 0.78em;
    font-weight: 600;
    padding: 1px 6px;
    border-radius: 4px;
    background-color: alpha(currentColor, 0.08);
}

/* Flat Header Controls (borderless at rest, hover wash only) */
.lindm-header-flat-btn {
    border-radius: 6px;
    min-height: 28px;
    padding: 3px 8px;
    border: none;
    background-image: none;
    background-color: transparent;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
.lindm-header-flat-btn:hover {
    background-color: alpha(currentColor, 0.07);
}
window.lindm-light:not(.lindm-hc) .lindm-header-flat-btn {
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn {
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-header-flat-btn:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn:hover {
    background-color: #1A202D;
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-header-flat-btn:active {
    background-color: #DDE4EE;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn:active {
    background-color: #242D40;
    color: #FFFFFF;
}
.lindm-header-flat-btn:disabled {
    opacity: 0.45;
}
.lindm-header-flat-btn:checked {
    background-color: alpha(currentColor, 0.12);
}
window.lindm-light:not(.lindm-hc) .lindm-header-flat-btn:checked {
    background-color: #E6ECF4;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-header-flat-btn:checked {
    background-color: #1E2636;
    color: #EDF1F7;
}
.lindm-icon-btn {
    min-width: 28px;
    min-height: 28px;
    padding: 2px 6px;
}
.lindm-sort-dropdown > button {
    min-height: 28px;
    padding: 2px 8px;
    border-radius: 6px;
    border: none;
    box-shadow: none;
    background-image: none;
    background-color: transparent;
    transition: background-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) dropdown.lindm-sort-dropdown > button {
    border: none;
    background-color: transparent;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) dropdown.lindm-sort-dropdown > button {
    border: none;
    background-color: transparent;
    color: #EDF1F7;
}
.lindm-sort-dropdown > button:hover {
    background-color: alpha(currentColor, 0.07);
}
window.lindm-light:not(.lindm-hc) dropdown.lindm-sort-dropdown > button:hover {
    background-color: #ECEFF5;
}
window.lindm-dark:not(.lindm-hc) dropdown.lindm-sort-dropdown > button:hover {
    background-color: #1A202D;
}

/* Search Bar */
.lindm-search-bar {
    padding: 8px 18px;
    border-bottom: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-search-bar {
    background-color: #F6F8FB;
    border-bottom-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-search-bar {
    background-color: #141923;
    border-bottom-color: #202736;
}

/* Transfer List (scannable dense rows, fixed slot geometry) */
window:not(.lindm-hc) listview.lindm-transfer-list {
    background-color: transparent;
}
listview.lindm-transfer-list > row {
    padding: 0;
    margin: 0;
    min-height: 88px;
    border-bottom: 1px solid alpha(currentColor, 0.07);
    transition: background-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row {
    background-color: transparent;
    border-bottom-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row {
    background-color: transparent;
    border-bottom-color: #1C2230;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:hover:not(:selected) {
    background-color: #F6F8FB;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:hover:not(:selected) {
    background-color: #141923;
}
window.lindm-hc.lindm-light listview.lindm-transfer-list > row:selected {
    background-color: #000000;
    color: #FFFFFF;
    box-shadow: inset 3px 0 0 #FFFFFF;
}
window.lindm-hc.lindm-dark listview.lindm-transfer-list > row:selected {
    background-color: #FFFFFF;
    color: #000000;
    box-shadow: inset 3px 0 0 #000000;
}
window.lindm-hc listview.lindm-transfer-list > row:selected .dim-label,
window.lindm-hc listview.lindm-transfer-list > row:selected .lindm-row-action-btn,
window.lindm-hc listview.lindm-transfer-list > row:selected .lindm-file-icon-box,
window.lindm-hc listview.lindm-transfer-list > row:selected .lindm-inline-progress {
    color: inherit;
    opacity: 1.0;
}
window.lindm-hc .lindm-inline-progress trough {
    background-color: alpha(currentColor, 0.28);
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected {
    background-color: #E6ECF4;
    color: #111621;
    box-shadow: inset 3px 0 0 #B54D04;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected {
    background-color: #1E2636;
    color: #EDF1F7;
    box-shadow: inset 3px 0 0 #F1892D;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:focus-visible {
    outline: 1.5px solid #334155;
    outline-offset: -2px;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:focus-visible {
    outline: 1.5px solid #CBD5E1;
    outline-offset: -2px;
}

.lindm-transfer-row {
    padding: 12px 18px;
}
.lindm-file-icon-box {
    min-width: 28px;
    min-height: 28px;
    border-radius: 6px;
    background-color: alpha(currentColor, 0.05);
}
window.lindm-light:not(.lindm-hc) .lindm-file-icon-box {
    background-color: #F0F3F8;
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-file-icon-box {
    background-color: #141923;
    color: #9CA8BC;
}
.lindm-filename-label {
    font-weight: 600;
    font-size: 0.96em;
}
.lindm-row-size {
    font-size: 0.85em;
    font-weight: 500;
}
.lindm-row-metric {
    font-size: 0.84em;
    font-weight: 600;
}
.lindm-row-meta {
    font-size: 0.84em;
}
.lindm-row-progress-slot {
    min-height: 8px;
}
.lindm-row-action-btn {
    min-width: 28px;
    min-height: 28px;
    padding: 4px;
    border-radius: 6px;
    border: none;
    background-image: none;
    background-color: transparent;
    transition: background-color 110ms ease-out, color 110ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-row-action-btn {
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-row-action-btn {
    color: #9CA8BC;
}
.lindm-row-action-btn:hover {
    background-color: alpha(currentColor, 0.10);
}
window.lindm-light:not(.lindm-hc) .lindm-row-action-btn:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-row-action-btn:hover {
    background-color: #242D40;
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-row-action-btn:active {
    background-color: #DDE4EE;
}
window.lindm-dark:not(.lindm-hc) .lindm-row-action-btn:active {
    background-color: #2A3449;
}
.lindm-row-action-btn:disabled {
    opacity: 0.4;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-row-action-btn,
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-file-icon-box {
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-row-action-btn,
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-file-icon-box {
    color: #EDF1F7;
}

/* Inline Progress Track (4px sleek horizontal bar, exact P3 semantics) */
.lindm-inline-progress {
    min-width: 0;
    min-height: 4px;
    margin: 2px 0;
    padding: 0;
}
.lindm-inline-progress trough {
    min-width: 0;
    min-height: 4px;
    margin: 0;
    padding: 0;
    border-radius: 2px;
    background-color: alpha(currentColor, 0.14);
    border: none;
}
window.lindm-light:not(.lindm-hc) .lindm-inline-progress trough {
    background-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-inline-progress trough {
    background-color: #222938;
}
.lindm-inline-progress progress {
    min-width: 0;
    min-height: 4px;
    margin: 0;
    padding: 0;
    border-radius: 2px;
    background-color: currentColor;
    border: none;
    transition: background-color 140ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-inline-progress progress {
    background-color: #B54D04;
}
window.lindm-dark:not(.lindm-hc) .lindm-inline-progress progress {
    background-color: #F1892D;
}
window.lindm-light:not(.lindm-hc) .lindm-inline-progress.lindm-inline-paused progress {
    background-color: #5A677A;
}
window.lindm-dark:not(.lindm-hc) .lindm-inline-progress.lindm-inline-paused progress {
    background-color: #909EB2;
}
window.lindm-light:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-inline-progress trough {
    background-color: #CED6E4;
}
window.lindm-dark:not(.lindm-hc) listview.lindm-transfer-list > row:selected .lindm-inline-progress trough {
    background-color: #111621;
}

/* Semantic Status Colors (WCAG AA Verified on Canvas, Rail, and Selected Row) */
.lindm-numeric {
    font-variant-numeric: tabular-nums;
}
window.lindm-light:not(.lindm-hc) .lindm-status-complete {
    color: #137538;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-complete {
    color: #4ADE80;
}
window.lindm-light:not(.lindm-hc) .lindm-status-downloading {
    color: #A84704;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-downloading {
    color: #F1892D;
}
window.lindm-light:not(.lindm-hc) .lindm-status-warning {
    color: #9A4506;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-warning {
    color: #FBBF24;
}
window.lindm-light:not(.lindm-hc) .lindm-status-error {
    color: #B91C1C;
}
window.lindm-dark:not(.lindm-hc) .lindm-status-error {
    color: #F87171;
}
window.lindm-dark:not(.lindm-hc) button.destructive-action.flat {
    color: #F87171;
}

/* Modern Inline Settings & Tonal Preference Groups */
.lindm-settings-header {
    padding: 4px 16px 8px 16px;
}
.lindm-tab-btn {
    border-radius: 6px;
    padding: 6px 12px;
    min-height: 30px;
    border: none;
    background-image: none;
    background-color: transparent;
    font-weight: 500;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-tab-btn {
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-tab-btn {
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-tab-btn:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-tab-btn:hover {
    background-color: #1A202D;
    color: #EDF1F7;
}
.lindm-tab-btn:checked {
    font-weight: 600;
}
window.lindm-light:not(.lindm-hc) .lindm-tab-btn:checked {
    background-color: #E6ECF4;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-tab-btn:checked {
    background-color: #1E2636;
    color: #EDF1F7;
}
.lindm-pref-group {
    border-radius: 8px;
}
window.lindm-light:not(.lindm-hc) .lindm-pref-group {
    background-color: #F6F8FB;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.70);
}
window.lindm-dark:not(.lindm-hc) .lindm-pref-group {
    background-color: #141923;
    box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.05);
}
.lindm-pref-row {
    padding: 12px 14px;
    min-height: 44px;
}
.lindm-pref-title {
    font-weight: 500;
    font-size: 0.94em;
}
.lindm-pref-desc {
    font-size: 0.82em;
}
.lindm-pref-sep {
    margin: 0 14px;
}
window.lindm-light:not(.lindm-hc) .lindm-pref-sep {
    background-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-pref-sep {
    background-color: #202736;
}

/* Segmented Theme Control (System | Light | Dark) */
.lindm-segmented {
    border-radius: 7px;
    padding: 2px;
}
window.lindm-light:not(.lindm-hc) .lindm-segmented {
    background-color: #E6ECF4;
}
window.lindm-dark:not(.lindm-hc) .lindm-segmented {
    background-color: #0C1016;
}
.lindm-seg-btn {
    border-radius: 5px;
    padding: 4px 12px;
    min-height: 26px;
    border: none;
    box-shadow: none;
    background-image: none;
    background-color: transparent;
    font-size: 0.88em;
    font-weight: 500;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-seg-btn {
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-seg-btn {
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-seg-btn:hover {
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-seg-btn:hover {
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-seg-btn:checked {
    background-color: #FFFFFF;
    color: #111621;
    font-weight: 600;
    box-shadow: 0 1px 2px rgba(17, 22, 33, 0.08);
}
window.lindm-dark:not(.lindm-hc) .lindm-seg-btn:checked {
    background-color: #1E2636;
    color: #EDF1F7;
    font-weight: 600;
}

/* Conditional Unsaved-Changes Settings Footer */
.lindm-settings-footer {
    padding: 10px 16px;
    border-top: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-settings-footer {
    background-color: #F4F6F9;
    border-top-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-settings-footer {
    background-color: #141923;
    border-top-color: #202736;
}
.lindm-plain-list {
    background-color: transparent;
}
.lindm-plain-list > row {
    padding: 0;
    border-bottom: 1px solid alpha(currentColor, 0.08);
    background-color: transparent;
}
.lindm-plain-list > row:last-child {
    border-bottom: none;
}

/* About Page Identity & Clickable Link Rows */
.lindm-about-hero {
    padding: 8px 0 16px 0;
}
.lindm-about-title {
    font-weight: 700;
    font-size: 1.32em;
    letter-spacing: -0.02em;
}
.lindm-version-pill {
    border-radius: 999px;
    padding: 3px 10px;
    font-size: 0.82em;
    font-weight: 600;
}
window.lindm-light:not(.lindm-hc) .lindm-version-pill {
    background-color: #E6ECF4;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-version-pill {
    background-color: #181E2A;
    color: #EDF1F7;
}
.lindm-link-row {
    border-radius: 0;
    padding: 11px 14px;
    min-height: 40px;
    border: none;
    background-image: none;
    background-color: transparent;
    transition: background-color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-link-row {
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) .lindm-link-row {
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) .lindm-link-row:hover {
    background-color: #ECEFF5;
}
window.lindm-dark:not(.lindm-hc) .lindm-link-row:hover {
    background-color: #1A202D;
}
window.lindm-light:not(.lindm-hc) .lindm-link-row:active {
    background-color: #DDE4EE;
}
window.lindm-dark:not(.lindm-hc) .lindm-link-row:active {
    background-color: #242D40;
}
.lindm-link-arrow {
    font-size: 0.92em;
}

/* Segments Drawer & Progress Strip */
.lindm-seg-progress trough,
.lindm-seg-progress progress {
    min-height: 6px;
    margin: 0;
    border-radius: 3px;
}
.lindm-drawer {
    border-top: 1px solid alpha(currentColor, 0.08);
    padding: 12px 18px;
}
window.lindm-light:not(.lindm-hc) .lindm-drawer {
    background-color: #F6F8FB;
    border-top-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-drawer {
    background-color: #141923;
    border-top-color: #202736;
}

/* Contextual Connection Warning & Transient Toast Bars (hidden when idle & healthy) */
.lindm-conn-bar {
    padding: 8px 18px;
    border-bottom: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-conn-bar {
    background-color: #FEF2F2;
    border-bottom-color: #FECACA;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-bar {
    background-color: #1C151A;
    border-bottom-color: #3B232B;
}
.lindm-toast-bar {
    padding: 8px 18px;
    border-top: 1px solid alpha(currentColor, 0.08);
    font-size: 0.86em;
}
window.lindm-light:not(.lindm-hc) .lindm-toast-bar {
    background-color: #F6F8FB;
    border-top-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-toast-bar {
    background-color: #141923;
    border-top-color: #202736;
}
.lindm-speed-badge {
    font-weight: 700;
}
.lindm-status-dot {
    min-width: 7px;
    min-height: 7px;
    border-radius: 999px;
}
.lindm-dot-connecting {
    background-color: #9A4506;
}
window.lindm-dark:not(.lindm-hc) .lindm-dot-connecting {
    background-color: #FBBF24;
}
.lindm-dot-error {
    background-color: #B91C1C;
}
window.lindm-dark:not(.lindm-hc) .lindm-dot-error {
    background-color: #F87171;
}

/* Restrained Unboxed Empty State */
.lindm-empty-box {
    padding: 28px 32px;
}
.lindm-empty-icon {
    opacity: 0.65;
}
.lindm-empty-icon.lindm-empty-icon-error {
    color: #B91C1C;
    opacity: 1.0;
}
window.lindm-dark:not(.lindm-hc) .lindm-empty-icon.lindm-empty-icon-error {
    color: #F87171;
}
.lindm-empty-title {
    font-weight: 700;
    font-size: 1.15em;
    letter-spacing: -0.015em;
}
.lindm-kbd {
    font-family: monospace;
    font-size: 0.82em;
    font-weight: 600;
    padding: 2px 6px;
    border-radius: 4px;
}
window.lindm-light:not(.lindm-hc) .lindm-kbd {
    background-color: #ECEFF5;
    color: #111621;
    border: 1px solid #D5DCE6;
}
window.lindm-dark:not(.lindm-hc) .lindm-kbd {
    background-color: #181E2A;
    color: #EDF1F7;
    border: 1px solid #2A3449;
}
.lindm-empty-action-btn {
    border-radius: 6px;
    padding: 5px 12px;
    min-height: 30px;
    font-weight: 500;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-empty-action-btn {
    background-color: #F0F3F8;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) .lindm-empty-action-btn:hover {
    background-color: #E6ECF4;
}
window.lindm-dark:not(.lindm-hc) .lindm-empty-action-btn {
    background-color: #181E2A;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) .lindm-empty-action-btn:hover {
    background-color: #1E2636;
}

/* Pairing & Update Banners (3px Signal Tangerine Left Rail) */
.lindm-pair-bar,
.lindm-update-bar {
    padding: 8px 18px;
    border-bottom: 1px solid alpha(currentColor, 0.08);
    box-shadow: inset 3px 0 0 #B54D04;
}
window.lindm-light:not(.lindm-hc) .lindm-pair-bar,
window.lindm-light:not(.lindm-hc) .lindm-update-bar {
    background-color: #FDF6EE;
    border-bottom-color: #F2D7BF;
    box-shadow: inset 3px 0 0 #B54D04;
}
window.lindm-dark:not(.lindm-hc) .lindm-pair-bar,
window.lindm-dark:not(.lindm-hc) .lindm-update-bar {
    background-color: #151B26;
    border-bottom-color: #202736;
    box-shadow: inset 3px 0 0 #F1892D;
}
.lindm-pair-code {
    font-family: monospace;
    font-weight: 700;
    font-variant-numeric: tabular-nums;
    letter-spacing: 0.10em;
    background-color: alpha(currentColor, 0.08);
    border-radius: 4px;
    padding: 2px 8px;
    color: #A84704;
}
window.lindm-dark:not(.lindm-hc) .lindm-pair-code {
    background-color: #0C1016;
    color: #F1892D;
}

/* Shared Typography & Dividers */
.lindm-kv-key {
    font-weight: 600;
}
.lindm-mono {
    font-family: monospace;
    font-variant-numeric: tabular-nums;
}
.lindm-prop-title {
    font-weight: 700;
    font-size: 1.10em;
    letter-spacing: -0.01em;
}
.lindm-section-heading {
    font-weight: 600;
    font-size: 0.88em;
    letter-spacing: 0.01em;
    opacity: 0.86;
}

/* Semantic Destructive Buttons (solid for irreversible confirms, subtle for first-step cancel) */
button.destructive-action:not(.flat) {
    border-radius: 6px;
    font-weight: 600;
    padding: 4px 12px;
    min-height: 30px;
    transition: background-color 110ms ease-out, border-color 110ms ease-out;
}
window.lindm-light:not(.lindm-hc) button.destructive-action:not(.flat) {
    background-image: none;
    background-color: #B91C1C;
    color: #FFFFFF;
    border: 1px solid #B91C1C;
}
window.lindm-light:not(.lindm-hc) button.destructive-action:not(.flat):hover {
    background-color: #991B1B;
    border-color: #991B1B;
}
window.lindm-light:not(.lindm-hc) button.destructive-action:not(.flat):active {
    background-color: #7F1D1D;
    border-color: #7F1D1D;
}
window.lindm-dark:not(.lindm-hc) button.destructive-action:not(.flat) {
    background-image: none;
    background-color: #C82333;
    color: #FFFFFF;
    border: 1px solid #C82333;
}
window.lindm-dark:not(.lindm-hc) button.destructive-action:not(.flat):hover {
    background-color: #B21E2D;
    border-color: #B21E2D;
}
window.lindm-dark:not(.lindm-hc) button.destructive-action:not(.flat):active {
    background-color: #991926;
    border-color: #991926;
}
button.destructive-action:not(.flat):disabled {
    opacity: 0.45;
}
button.lindm-danger-subtle {
    border-radius: 6px;
    font-weight: 500;
    padding: 4px 10px;
    min-height: 30px;
    transition: background-color 110ms ease-out, border-color 110ms ease-out, color 110ms ease-out;
}
window.lindm-light:not(.lindm-hc) button.lindm-danger-subtle {
    background-image: none;
    background-color: transparent;
    color: #B91C1C;
    border: 1px solid #E5B8B8;
}
window.lindm-light:not(.lindm-hc) button.lindm-danger-subtle:hover {
    background-color: #FEF2F2;
    border-color: #B91C1C;
}
window.lindm-light:not(.lindm-hc) button.lindm-danger-subtle:active {
    background-color: #FEE2E2;
    border-color: #991B1B;
}
window.lindm-dark:not(.lindm-hc) button.lindm-danger-subtle {
    background-image: none;
    background-color: transparent;
    color: #F87171;
    border: 1px solid #4A252C;
}
window.lindm-dark:not(.lindm-hc) button.lindm-danger-subtle:hover {
    background-color: #26161B;
    border-color: #F87171;
}
window.lindm-dark:not(.lindm-hc) button.lindm-danger-subtle:active {
    background-color: #341A21;
    border-color: #F87171;
}
button.lindm-danger-subtle:disabled {
    opacity: 0.45;
}

/* Download Progress Window Surfaces & Typography */
headerbar.lindm-progress-titlebar {
    min-height: 38px;
    padding: 2px 10px;
    box-shadow: none;
    border-bottom: none;
}
window.lindm-light:not(.lindm-hc) headerbar.lindm-progress-titlebar {
    background-image: none;
    background-color: #F4F6F9;
    color: #111621;
}
window.lindm-dark:not(.lindm-hc) headerbar.lindm-progress-titlebar {
    background-image: none;
    background-color: #0B0E13;
    color: #EDF1F7;
}
window.lindm-light:not(.lindm-hc) headerbar.lindm-progress-titlebar windowcontrols > button {
    background-image: none;
    background-color: transparent;
    color: #4E5B6E;
    border: none;
    border-radius: 6px;
    box-shadow: none;
    min-width: 26px;
    min-height: 26px;
    padding: 2px;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-light:not(.lindm-hc) headerbar.lindm-progress-titlebar windowcontrols > button:hover {
    background-color: #ECEFF5;
    color: #111621;
}
window.lindm-light:not(.lindm-hc) headerbar.lindm-progress-titlebar windowcontrols > button.close:hover {
    background-color: #B91C1C;
    color: #FFFFFF;
}
window.lindm-dark:not(.lindm-hc) headerbar.lindm-progress-titlebar windowcontrols > button {
    background-image: none;
    background-color: transparent;
    color: #9CA8BC;
    border: none;
    border-radius: 6px;
    box-shadow: none;
    min-width: 26px;
    min-height: 26px;
    padding: 2px;
    transition: background-color 120ms ease-out, color 120ms ease-out;
}
window.lindm-dark:not(.lindm-hc) headerbar.lindm-progress-titlebar windowcontrols > button:hover {
    background-color: #1A202D;
    color: #EDF1F7;
}
window.lindm-dark:not(.lindm-hc) headerbar.lindm-progress-titlebar windowcontrols > button.close:hover {
    background-color: #C82333;
    color: #FFFFFF;
}
.lindm-progress-header {
    padding: 10px 22px;
    border-bottom: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-progress-header {
    background-color: #F4F6F9;
    border-bottom-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-header {
    background-color: #0B0E13;
    border-bottom-color: #1C2230;
}
.lindm-progress-title {
    font-weight: 700;
    font-size: 1.10em;
    letter-spacing: -0.015em;
}
.lindm-status-pill {
    border-radius: 999px;
    padding: 2px 9px;
    font-size: 0.78em;
    font-weight: 600;
}
window.lindm-light:not(.lindm-hc) .lindm-pill-downloading {
    background-color: #FDF1E6;
    color: #A84704;
}
window.lindm-dark:not(.lindm-hc) .lindm-pill-downloading {
    background-color: #241B14;
    color: #F1892D;
}
window.lindm-light:not(.lindm-hc) .lindm-pill-neutral {
    background-color: #ECEFF5;
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-pill-neutral {
    background-color: #181E2A;
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-pill-complete {
    background-color: #E8F6EE;
    color: #137538;
}
window.lindm-dark:not(.lindm-hc) .lindm-pill-complete {
    background-color: #13261C;
    color: #4ADE80;
}
window.lindm-light:not(.lindm-hc) .lindm-pill-error {
    background-color: #FCECEC;
    color: #B91C1C;
}
window.lindm-dark:not(.lindm-hc) .lindm-pill-error {
    background-color: #2A171B;
    color: #F87171;
}
.lindm-progress-divider {
    min-height: 1px;
    background-color: alpha(currentColor, 0.12);
}
window.lindm-light:not(.lindm-hc) .lindm-progress-divider {
    background-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-divider {
    background-color: #202736;
}
.lindm-progress-opt-row {
    padding: 5px 0;
}
.lindm-progress-main {
    min-width: 0;
    min-height: 12px;
    margin: 0;
    padding: 0;
}
.lindm-progress-main trough {
    min-width: 0;
    min-height: 12px;
    margin: 0;
    padding: 0;
    border-radius: 6px;
    background-color: alpha(currentColor, 0.14);
    border: none;
}
window.lindm-light:not(.lindm-hc) .lindm-progress-main trough {
    background-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-main trough {
    background-color: #222938;
}
.lindm-progress-main progress {
    min-width: 0;
    min-height: 12px;
    margin: 0;
    padding: 0;
    border-radius: 6px;
    background-color: currentColor;
    border: none;
    transition: background-color 140ms ease-out;
}
window.lindm-light:not(.lindm-hc) .lindm-progress-main progress {
    background-color: #B54D04;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-main progress {
    background-color: #F1892D;
}
window.lindm-light:not(.lindm-hc) .lindm-progress-main.lindm-inline-paused progress {
    background-color: #5A677A;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-main.lindm-inline-paused progress {
    background-color: #909EB2;
}
window.lindm-light:not(.lindm-hc) .lindm-progress-main.lindm-inline-complete progress {
    background-color: #137538;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-main.lindm-inline-complete progress {
    background-color: #4ADE80;
}
.lindm-metric-primary {
    font-size: 0.98em;
    font-weight: 600;
}
.lindm-metric-pct {
    font-size: 0.98em;
    font-weight: 700;
}
.lindm-metric-label {
    font-size: 0.78em;
}
.lindm-metric-value {
    font-size: 0.92em;
    font-weight: 600;
}
.lindm-adaptive-notice {
    border-radius: 6px;
    padding: 6px 10px;
    font-size: 0.84em;
}
window.lindm-light:not(.lindm-hc) .lindm-adaptive-notice {
    background-color: #FDF6EE;
    border: 1px solid #E8C49B;
    color: #9A4506;
}
window.lindm-dark:not(.lindm-hc) .lindm-adaptive-notice {
    background-color: #211B14;
    border: 1px solid #593E1F;
    color: #FBBF24;
}
.lindm-conn-table {
    border-top: 1px solid alpha(currentColor, 0.10);
}
window.lindm-light:not(.lindm-hc) .lindm-conn-table {
    border-top-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-table {
    border-top-color: #202736;
}
.lindm-conn-header {
    padding: 6px 8px;
    font-size: 0.78em;
    font-weight: 600;
    border-bottom: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-conn-header {
    background-color: #F4F6F9;
    color: #4E5B6E;
    border-bottom-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-header {
    background-color: #0B0E13;
    color: #9CA8BC;
    border-bottom-color: #1C2230;
}
.lindm-conn-row {
    padding: 6px 8px;
    border-bottom: 1px solid alpha(currentColor, 0.05);
}
window.lindm-light:not(.lindm-hc) .lindm-conn-row {
    border-bottom-color: #E8EDF4;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-row {
    border-bottom-color: #1B2230;
}
.lindm-conn-progress {
    min-width: 0;
    min-height: 6px;
}
.lindm-conn-progress trough {
    min-width: 0;
    min-height: 6px;
    border-radius: 3px;
}
.lindm-conn-progress progress {
    min-width: 0;
    min-height: 6px;
    border-radius: 3px;
}
window.lindm-light:not(.lindm-hc) .lindm-conn-progress trough {
    background-color: #DCE2EC;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-progress trough {
    background-color: #222938;
}
window.lindm-light:not(.lindm-hc) .lindm-conn-progress progress {
    background-color: #2563EB;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-progress progress {
    background-color: #60A5FA;
}
window.lindm-light:not(.lindm-hc) .lindm-conn-progress.lindm-conn-done progress {
    background-color: #137538;
}
window.lindm-dark:not(.lindm-hc) .lindm-conn-progress.lindm-conn-done progress {
    background-color: #4ADE80;
}
.lindm-progress-footer {
    padding: 12px 22px;
    border-top: 1px solid alpha(currentColor, 0.08);
}
window.lindm-light:not(.lindm-hc) .lindm-progress-footer {
    background-color: #F4F6F9;
    border-top-color: #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-progress-footer {
    background-color: #0B0E13;
    border-top-color: #1C2230;
}

/* Confirmation Dialog Callout & Consequence Notice */
.lindm-dialog-callout {
    border-radius: 8px;
    padding: 10px 12px;
}
window.lindm-light:not(.lindm-hc) .lindm-dialog-callout {
    background-color: #F6F8FB;
    border: 1px solid #E2E7EF;
}
window.lindm-dark:not(.lindm-hc) .lindm-dialog-callout {
    background-color: #141923;
    border: 1px solid #202736;
}
.lindm-dialog-notice {
    border-radius: 7px;
    padding: 9px 12px;
    font-size: 0.88em;
}
window.lindm-light:not(.lindm-hc) .lindm-dialog-notice {
    background-color: #F6F8FB;
    border: 1px solid #E2E7EF;
    color: #4E5B6E;
}
window.lindm-dark:not(.lindm-hc) .lindm-dialog-notice {
    background-color: #141923;
    border: 1px solid #202736;
    color: #9CA8BC;
}
window.lindm-light:not(.lindm-hc) .lindm-dialog-notice.lindm-dialog-notice-danger {
    background-color: #FEF2F2;
    border-color: #FECACA;
    color: #B91C1C;
}
window.lindm-dark:not(.lindm-hc) .lindm-dialog-notice.lindm-dialog-notice-danger {
    background-color: #1F1519;
    border-color: #4A252C;
    color: #F87171;
}
.lindm-radio-row {
    padding: 8px 12px;
    min-height: 36px;
}

/* Reduced Motion Override (synced with gtk-enable-animations=false) */
window.lindm-reduced-motion * {
    transition: none;
}
"#;

pub fn app_css() -> &'static str {
    COMPACT_CSS
}

fn is_high_contrast_active() -> bool {
    if let Ok(env_theme) = std::env::var("GTK_THEME") {
        let lower = env_theme.to_ascii_lowercase();
        if lower.contains("highcontrast") || lower.ends_with(":hc") || lower.contains(":hc-") {
            return true;
        }
    }
    let Some(settings) = gtk4::Settings::default() else {
        return false;
    };
    if let Some(name) = settings.gtk_theme_name() {
        let lower = name.as_str().to_ascii_lowercase();
        if lower.contains("highcontrast") || lower.ends_with(":hc") || lower.contains(":hc-") {
            return true;
        }
    }
    if settings.find_property("gtk-interface-contrast").is_some() {
        let current = settings.property_value("gtk-interface-contrast");
        if let Some((_, val)) = glib::EnumValue::from_value(&current) {
            if matches!(val.nick(), "more" | "high") {
                return true;
            }
        }
    }
    false
}

thread_local! {
    static ACTIVE_UI_THEME: Cell<Option<UiTheme>> = const { Cell::new(None) };
}

pub(super) fn explicit_gtk_dark_preference(settings: &gtk4::Settings) -> Option<bool> {
    if settings
        .find_property("gtk-interface-color-scheme")
        .is_some()
    {
        let current = settings.property_value("gtk-interface-color-scheme");
        if let Some((_, val)) = glib::EnumValue::from_value(&current) {
            match val.nick() {
                "dark" => return Some(true),
                "light" => return Some(false),
                _ => {}
            }
        }
    }
    if settings.is_gtk_application_prefer_dark_theme() {
        return Some(true);
    }
    let theme_name = std::env::var("GTK_THEME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| settings.gtk_theme_name().map(|s| s.to_string()));
    if let Some(name) = theme_name {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(":dark") || lower.ends_with("-dark") {
            return Some(true);
        }
        if lower.ends_with(":light") || lower.ends_with("-light") {
            return Some(false);
        }
    }
    None
}

pub(super) fn resolve_dark_mode(widget: &gtk4::Widget) -> bool {
    match ACTIVE_UI_THEME.with(|c| c.get()) {
        Some(UiTheme::Dark) => return true,
        Some(UiTheme::Light) => return false,
        Some(UiTheme::System) | None => {}
    }
    if let Some(settings) = gtk4::Settings::default() {
        if let Some(explicit) = explicit_gtk_dark_preference(&settings) {
            return explicit;
        }
    }
    // Never sample our own .lindm-dark/.lindm-light text color when resolving System mode.
    if widget.has_css_class("lindm-dark") || widget.has_css_class("lindm-light") {
        return false;
    }
    let fg = widget.color();
    (0.2126 * fg.red() + 0.7152 * fg.green() + 0.0722 * fg.blue()) > 0.5
}

fn sync_theme_classes_from_widget(widget: &gtk4::Widget) {
    let is_hc = is_high_contrast_active();
    let is_dark = resolve_dark_mode(widget);
    let reduced_motion = !animations_enabled();

    let set_cls = |cls: &str, active: bool| {
        if active {
            if !widget.has_css_class(cls) {
                widget.add_css_class(cls);
            }
        } else if widget.has_css_class(cls) {
            widget.remove_css_class(cls);
        }
    };
    set_cls("lindm-hc", is_hc);
    set_cls("lindm-dark", is_dark);
    set_cls("lindm-light", !is_dark);
    set_cls("lindm-reduced-motion", reduced_motion);
}

fn sync_all_toplevel_theme_classes() {
    for widget in Window::list_toplevels() {
        sync_theme_classes_from_widget(&widget);
    }
}

pub(crate) fn attach_dark_class_sync(widget: &impl IsA<gtk4::Widget>) {
    let w: &gtk4::Widget = widget.upcast_ref();
    sync_theme_classes_from_widget(w);
    w.connect_realize(sync_theme_classes_from_widget);
    if let Some(settings) = gtk4::Settings::default() {
        let schedule_sync = |weak: glib::WeakRef<gtk4::Widget>| {
            if let Some(widget) = weak.upgrade() {
                sync_theme_classes_from_widget(&widget);
                let idle_w = widget.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(widget) = idle_w.upgrade() {
                        sync_theme_classes_from_widget(&widget);
                    }
                });
            }
        };
        let mut handler_ids = Vec::with_capacity(4);
        let w_dark = w.downgrade();
        handler_ids.push(
            settings.connect_gtk_application_prefer_dark_theme_notify(move |_| {
                schedule_sync(w_dark.clone());
            }),
        );
        let w_theme = w.downgrade();
        handler_ids.push(settings.connect_gtk_theme_name_notify(move |_| {
            schedule_sync(w_theme.clone());
        }));
        if settings
            .find_property("gtk-interface-color-scheme")
            .is_some()
        {
            let w_scheme = w.downgrade();
            handler_ids.push(settings.connect_notify_local(
                Some("gtk-interface-color-scheme"),
                move |_, _| {
                    schedule_sync(w_scheme.clone());
                },
            ));
        }
        if settings.find_property("gtk-interface-contrast").is_some() {
            let w_contrast = w.downgrade();
            handler_ids.push(settings.connect_notify_local(
                Some("gtk-interface-contrast"),
                move |_, _| {
                    schedule_sync(w_contrast.clone());
                },
            ));
        }
        let w_anim = w.downgrade();
        handler_ids.push(settings.connect_gtk_enable_animations_notify(move |_| {
            schedule_sync(w_anim.clone());
        }));
        let ids = RefCell::new(Some((settings, handler_ids)));
        w.connect_destroy(move |_| {
            if let Some((s, ids)) = ids.borrow_mut().take() {
                for id in ids {
                    s.disconnect(id);
                }
            }
        });
    }
}

fn gtk_theme_exists(name: &str) -> bool {
    if name.eq_ignore_ascii_case("Adwaita") {
        return true;
    }
    let mut dirs = vec![
        PathBuf::from("/usr/share/themes"),
        PathBuf::from("/usr/local/share/themes"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        let home = PathBuf::from(home);
        dirs.push(home.join(".themes"));
        dirs.push(home.join(".local/share/themes"));
    }
    dirs.into_iter()
        .any(|root| root.join(name).join("gtk-4.0").is_dir())
}

pub(super) fn resolve_light_theme_fallback(theme_name: &str) -> Option<String> {
    let base = theme_name
        .strip_suffix("-dark")
        .or_else(|| theme_name.strip_suffix("-Dark"))
        .or_else(|| theme_name.strip_suffix("-DARK"))?;
    for candidate in [
        base.to_string(),
        format!("{base}-Light"),
        format!("{base}-light"),
    ] {
        if !candidate.is_empty() && gtk_theme_exists(&candidate) {
            return Some(candidate);
        }
    }
    Some("Adwaita".to_string())
}

fn apply_gtk_color_scheme_property(settings: &gtk4::Settings, theme: UiTheme) -> bool {
    let Some(pspec) = settings.find_property("gtk-interface-color-scheme") else {
        return false;
    };
    let Some(enum_class) = glib::EnumClass::with_type(pspec.value_type()) else {
        return false;
    };
    match theme {
        UiTheme::Light => {
            if let Some(val) = enum_class.value_by_nick("light") {
                settings.set_property_from_value(
                    "gtk-interface-color-scheme",
                    &val.to_value(&enum_class),
                );
                return true;
            }
        }
        UiTheme::Dark => {
            if let Some(val) = enum_class.value_by_nick("dark") {
                settings.set_property_from_value(
                    "gtk-interface-color-scheme",
                    &val.to_value(&enum_class),
                );
                return true;
            }
        }
        UiTheme::System => {
            settings.reset_property("gtk-interface-color-scheme");
            return true;
        }
    }
    false
}

pub fn is_gtk_dark_requested(settings: &gtk4::Settings) -> bool {
    if settings
        .find_property("gtk-interface-color-scheme")
        .is_some()
    {
        let current = settings.property_value("gtk-interface-color-scheme");
        if let Some((_, val)) = glib::EnumValue::from_value(&current) {
            match val.nick() {
                "dark" => return true,
                "light" => return false,
                _ => {}
            }
        }
    }
    settings.is_gtk_application_prefer_dark_theme()
}

pub fn apply_gtk_theme(theme: UiTheme) {
    ACTIVE_UI_THEME.with(|c| c.set(Some(theme)));
    if let Some(settings) = gtk4::Settings::default() {
        let used_color_scheme = apply_gtk_color_scheme_property(&settings, theme);
        let preserve_hc = is_high_contrast_active();
        match theme {
            UiTheme::Light => {
                if !used_color_scheme {
                    settings.set_gtk_application_prefer_dark_theme(false);
                }
                if !preserve_hc {
                    if let Some(current) = settings.gtk_theme_name() {
                        if let Some(fallback) = resolve_light_theme_fallback(current.as_str()) {
                            settings.set_gtk_theme_name(Some(&fallback));
                        }
                    }
                }
            }
            UiTheme::Dark => {
                if !preserve_hc {
                    settings.reset_property("gtk-theme-name");
                }
                if !used_color_scheme {
                    settings.set_gtk_application_prefer_dark_theme(true);
                }
            }
            UiTheme::System => {
                if !preserve_hc {
                    settings.reset_property("gtk-theme-name");
                }
                if !used_color_scheme {
                    settings.reset_property("gtk-application-prefer-dark-theme");
                }
            }
        }
    }
    sync_all_toplevel_theme_classes();
}

pub fn configure_app_icon() {
    Window::set_default_icon_name(APP_ICON_NAME);
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let theme = gtk4::IconTheme::for_display(&display);
    if !theme.has_icon(APP_ICON_NAME) {
        if let Some(icon_dir) = dev_icon_search_path() {
            theme.add_search_path(&icon_dir);
        }
    }
}

fn dev_icon_search_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    let manifest_icons = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/icons");
    candidates.push(manifest_icons);
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("packaging/icons"));
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(5) {
            candidates.push(ancestor.join("packaging/icons"));
        }
    }
    candidates.into_iter().find(|dir| {
        dir.join("hicolor/48x48/apps/lindm.png").is_file()
            || dir.join("hicolor/scalable/apps/lindm.svg").is_file()
    })
}

pub(super) fn install_css() {
    let provider = CssProvider::new();
    provider.load_from_data(COMPACT_CSS);
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}
