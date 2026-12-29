use std::path::{Path, PathBuf};

use lindm_client::{load_ui_theme, palette, save_ui_theme, UiTheme};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreference {
    #[default]
    Light,
    Dark,
    System,
}

impl ThemePreference {
    pub const fn resolve(self) -> ResolvedTheme {
        self.resolve_with_system(None)
    }

    pub const fn resolve_with_system(self, system: Option<ResolvedTheme>) -> ResolvedTheme {
        match self {
            Self::Light => ResolvedTheme::Light,
            Self::Dark => ResolvedTheme::Dark,
            Self::System => match system {
                Some(theme) => theme,
                None => ResolvedTheme::Light,
            },
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::System => "System",
        }
    }

    pub const fn to_ui_theme(self) -> UiTheme {
        match self {
            Self::Light => UiTheme::Light,
            Self::Dark => UiTheme::Dark,
            Self::System => UiTheme::System,
        }
    }

    pub const fn from_ui_theme(theme: UiTheme) -> Self {
        match theme {
            UiTheme::Light => Self::Light,
            UiTheme::Dark => Self::Dark,
            UiTheme::System => Self::System,
        }
    }
}

pub fn load_theme_preference(config_dir: &Path) -> ThemePreference {
    ThemePreference::from_ui_theme(load_ui_theme(config_dir))
}

pub fn save_theme_preference(config_dir: &Path, pref: ThemePreference) {
    let _ = save_ui_theme(config_dir, pref.to_ui_theme());
}

pub fn windows_font_candidates(windir: Option<&str>, filename: &str) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(2);
    if let Some(dir) = windir.map(str::trim).filter(|s| !s.is_empty()) {
        out.push(PathBuf::from(dir).join("Fonts").join(filename));
    }
    let fallback = PathBuf::from(r"C:\Windows\Fonts").join(filename);
    if !out.contains(&fallback) {
        out.push(fallback);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedTheme {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn from_hex(hex: u32) -> Self {
        let (r, g, b) = palette::hex_rgb_u8(hex);
        Self(r, g, b)
    }

    pub const fn to_color32(self) -> egui::Color32 {
        egui::Color32::from_rgb(self.0, self.1, self.2)
    }

    pub fn relative_luminance(self) -> f64 {
        fn linearize(channel: u8) -> f64 {
            let c = f64::from(channel) / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linearize(self.0) + 0.7152 * linearize(self.1) + 0.0722 * linearize(self.2)
    }
}

pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let l1 = a.relative_luminance();
    let l2 = b.relative_luminance();
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub canvas: Rgb,
    pub row_alt: Rgb,
    pub table_header: Rgb,
    pub chrome: Rgb,
    pub surface: Rgb,
    pub elevated: Rgb,
    pub surface_hover: Rgb,
    pub surface_active: Rgb,
    pub input_bg: Rgb,
    pub row_hover: Rgb,
    pub row_selected: Rgb,
    pub border: Rgb,
    pub border_subtle: Rgb,
    pub focus_ring: Rgb,
    pub text: Rgb,
    pub text_muted: Rgb,
    pub accent: Rgb,
    pub accent_hover: Rgb,
    pub accent_active: Rgb,
    pub accent_text: Rgb,
    pub accent_link: Rgb,
    pub accent_indicator: Rgb,
    pub toggle_on: Rgb,
    pub toggle_off: Rgb,
    pub toggle_thumb: Rgb,
    pub progress_track: Rgb,
    pub progress_track_selected: Rgb,
    pub progress_paused: Rgb,
    pub success: Rgb,
    pub warning_text: Rgb,
    pub error: Rgb,
    pub destructive: Rgb,
    pub destructive_text: Rgb,
    pub info_bg: Rgb,
}

impl ThemePalette {
    // Obsidian Slate & Signal Tangerine Workbench (WCAG AA verified across all surfaces).
    pub const DARK: Self = Self {
        canvas: Rgb::from_hex(palette::DARK_CANVAS),
        row_alt: Rgb(0x12, 0x17, 0x20),
        table_header: Rgb(0x0B, 0x0E, 0x13),
        chrome: Rgb(0x0B, 0x0E, 0x13),
        surface: Rgb(0x14, 0x19, 0x23),
        elevated: Rgb(0x18, 0x1E, 0x2A),
        surface_hover: Rgb(0x1A, 0x20, 0x2D),
        surface_active: Rgb(0x24, 0x2D, 0x40),
        input_bg: Rgb(0x0C, 0x10, 0x16),
        row_hover: Rgb(0x14, 0x19, 0x23),
        row_selected: Rgb(0x1E, 0x26, 0x36),
        border: Rgb(0x6D, 0x7A, 0x8E),
        border_subtle: Rgb(0x20, 0x27, 0x36),
        focus_ring: Rgb(0xCB, 0xD5, 0xE1),
        text: Rgb(0xED, 0xF1, 0xF7),
        text_muted: Rgb(0x9C, 0xA8, 0xBC),
        accent: Rgb::from_hex(palette::DARK_ACCENT),
        accent_hover: Rgb(0xF5, 0x9A, 0x47),
        accent_active: Rgb(0xD9, 0x75, 0x1E),
        accent_text: Rgb(0x0B, 0x0E, 0x13),
        accent_link: Rgb::from_hex(palette::DARK_ACCENT),
        accent_indicator: Rgb::from_hex(palette::DARK_ACCENT),
        toggle_on: Rgb(0x5E, 0x71, 0x8D),
        toggle_off: Rgb(0x20, 0x27, 0x36),
        toggle_thumb: Rgb(0xED, 0xF1, 0xF7),
        progress_track: Rgb::from_hex(palette::DARK_PROGRESS_TRACK),
        progress_track_selected: Rgb(0x11, 0x16, 0x21),
        progress_paused: Rgb::from_hex(palette::DARK_PROGRESS_PAUSED),
        success: Rgb::from_hex(palette::DARK_SUCCESS),
        warning_text: Rgb::from_hex(palette::DARK_WARNING),
        error: Rgb::from_hex(palette::DARK_ERROR),
        destructive: Rgb(0xC8, 0x23, 0x33),
        destructive_text: Rgb(0xFF, 0xFF, 0xFF),
        info_bg: Rgb(0x15, 0x1B, 0x26),
    };

    // Clean Paper & Obsidian Ink with WCAG-compliant deepened tangerine accent.
    pub const LIGHT: Self = Self {
        canvas: Rgb::from_hex(palette::LIGHT_CANVAS),
        row_alt: Rgb(0xFA, 0xFB, 0xFD),
        table_header: Rgb(0xF4, 0xF6, 0xF9),
        chrome: Rgb(0xF4, 0xF6, 0xF9),
        surface: Rgb(0xF6, 0xF8, 0xFB),
        elevated: Rgb(0xFF, 0xFF, 0xFF),
        surface_hover: Rgb(0xEC, 0xEF, 0xF5),
        surface_active: Rgb(0xDD, 0xE4, 0xEE),
        input_bg: Rgb(0xFF, 0xFF, 0xFF),
        row_hover: Rgb(0xF6, 0xF8, 0xFB),
        row_selected: Rgb(0xE6, 0xEC, 0xF4),
        border: Rgb(0x68, 0x74, 0x86),
        border_subtle: Rgb(0xE2, 0xE7, 0xEF),
        focus_ring: Rgb(0x33, 0x41, 0x55),
        text: Rgb(0x11, 0x16, 0x21),
        text_muted: Rgb(0x4E, 0x5B, 0x6E),
        accent: Rgb::from_hex(palette::LIGHT_ACCENT),
        accent_hover: Rgb(0x9E, 0x43, 0x03),
        accent_active: Rgb(0x86, 0x38, 0x02),
        accent_text: Rgb(0xFF, 0xFF, 0xFF),
        accent_link: Rgb(0xA8, 0x47, 0x04),
        accent_indicator: Rgb::from_hex(palette::LIGHT_ACCENT),
        toggle_on: Rgb(0x33, 0x41, 0x55),
        toggle_off: Rgb(0xCB, 0xD5, 0xE1),
        toggle_thumb: Rgb(0xFF, 0xFF, 0xFF),
        progress_track: Rgb::from_hex(palette::LIGHT_PROGRESS_TRACK),
        progress_track_selected: Rgb(0xCE, 0xD6, 0xE4),
        progress_paused: Rgb::from_hex(palette::LIGHT_PROGRESS_PAUSED),
        success: Rgb::from_hex(palette::LIGHT_SUCCESS),
        warning_text: Rgb::from_hex(palette::LIGHT_WARNING),
        error: Rgb::from_hex(palette::LIGHT_ERROR),
        destructive: Rgb::from_hex(palette::LIGHT_ERROR),
        destructive_text: Rgb(0xFF, 0xFF, 0xFF),
        info_bg: Rgb(0xFD, 0xF6, 0xEE),
    };

    pub const fn for_theme(theme: ResolvedTheme) -> Self {
        match theme {
            ResolvedTheme::Dark => Self::DARK,
            ResolvedTheme::Light => Self::LIGHT,
        }
    }
}

pub mod egui_theme {
    use std::fs;
    use std::sync::Arc;

    use egui::{
        self, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Margin, Shadow, Stroke,
        TextStyle,
    };

    use super::{windows_font_candidates, ResolvedTheme, Rgb, ThemePalette, ThemePreference};

    const CONTROL_RADIUS: u8 = 6;
    const GROUP_RADIUS: u8 = 8;
    const MODAL_RADIUS: u8 = 8;
    const BUTTON_MIN_HEIGHT: f32 = 28.0;
    const DEFAULT_ANIMATION_TIME: f32 = 0.14;

    pub fn set_reduced_motion(ctx: &egui::Context, reduced: bool) {
        let mut style = (*ctx.style()).clone();
        style.animation_time = if reduced { 0.0 } else { DEFAULT_ANIMATION_TIME };
        ctx.set_style(style);
    }

    pub fn is_reduced_motion(ctx: &egui::Context) -> bool {
        ctx.style().animation_time <= 0.001
    }

    pub fn motion_duration(ctx: &egui::Context, normal_secs: f32) -> f32 {
        if is_reduced_motion(ctx) {
            0.0
        } else {
            normal_secs
        }
    }

    pub fn animate_bool_motion(
        ctx: &egui::Context,
        id: egui::Id,
        value: bool,
        normal_secs: f32,
    ) -> f32 {
        let dur = motion_duration(ctx, normal_secs);
        if dur <= 0.0 {
            if value {
                1.0
            } else {
                0.0
            }
        } else {
            ctx.animate_bool_with_time(id, value, dur)
        }
    }

    pub fn animate_value_motion(
        ctx: &egui::Context,
        id: egui::Id,
        target: f32,
        normal_secs: f32,
    ) -> f32 {
        let dur = motion_duration(ctx, normal_secs);
        if dur <= 0.0 {
            target
        } else {
            ctx.animate_value_with_time(id, target, dur)
        }
    }

    pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
        let t = t.clamp(0.0, 1.0);
        let mix = |x: u8, y: u8| -> u8 {
            (f32::from(x) + (f32::from(y) - f32::from(x)) * t)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Color32::from_rgba_unmultiplied(
            mix(a.r(), b.r()),
            mix(a.g(), b.g()),
            mix(a.b(), b.b()),
            mix(a.a(), b.a()),
        )
    }

    fn load_first_font(windir: Option<&str>, names: &[&str]) -> Option<Vec<u8>> {
        for name in names {
            for candidate in windows_font_candidates(windir, name) {
                if let Ok(bytes) = fs::read(&candidate) {
                    return Some(bytes);
                }
            }
        }
        None
    }

    pub fn install_windows_fonts(ctx: &egui::Context) {
        let windir = std::env::var("WINDIR").ok();
        let windir_ref = windir.as_deref();
        let regular = load_first_font(windir_ref, &["segoeui.ttf"]);
        let mono = load_first_font(windir_ref, &["consola.ttf"]);

        if regular.is_none() && mono.is_none() {
            return;
        }

        let mut fonts = egui::FontDefinitions::default();
        if let Some(bytes) = regular {
            fonts.font_data.insert(
                "segoe_ui".to_string(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "segoe_ui".to_string());
        }
        if let Some(bytes) = mono {
            fonts.font_data.insert(
                "consolas".to_string(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .insert(0, "consolas".to_string());
        }
        ctx.set_fonts(fonts);
    }

    fn style_widget(
        target: &mut egui::style::WidgetVisuals,
        fill: Rgb,
        weak_fill: Rgb,
        stroke_w: f32,
        stroke_color: Color32,
        text: Color32,
        radius: CornerRadius,
    ) {
        target.bg_fill = fill.to_color32();
        target.weak_bg_fill = weak_fill.to_color32();
        target.bg_stroke = Stroke::new(stroke_w, stroke_color);
        target.fg_stroke = Stroke::new(1.0_f32, text);
        target.corner_radius = radius;
    }

    fn resolve_system_theme(ctx: &egui::Context) -> Option<ResolvedTheme> {
        ctx.system_theme().map(|t| match t {
            egui::Theme::Dark => ResolvedTheme::Dark,
            egui::Theme::Light => ResolvedTheme::Light,
        })
    }

    pub fn apply_theme(
        ctx: &egui::Context,
        pref: ThemePreference,
    ) -> (ResolvedTheme, ThemePalette) {
        let keep_reduced = is_reduced_motion(ctx);
        let resolved = pref.resolve_with_system(resolve_system_theme(ctx));
        ctx.set_theme(match resolved {
            ResolvedTheme::Dark => egui::Theme::Dark,
            ResolvedTheme::Light => egui::Theme::Light,
        });
        let palette = ThemePalette::for_theme(resolved);
        let mut visuals = match resolved {
            ResolvedTheme::Dark => egui::Visuals::dark(),
            ResolvedTheme::Light => egui::Visuals::light(),
        };

        let text = palette.text.to_color32();
        let border = palette.border.to_color32();
        let border_subtle = palette.border_subtle.to_color32();
        let focus_color = palette.focus_ring.to_color32();
        let radius_sm = CornerRadius::same(CONTROL_RADIUS);
        let radius_lg = CornerRadius::same(MODAL_RADIUS);

        visuals.override_text_color = None;
        visuals.panel_fill = palette.canvas.to_color32();
        visuals.window_fill = palette.elevated.to_color32();
        visuals.extreme_bg_color = palette.input_bg.to_color32();
        visuals.faint_bg_color = palette.row_alt.to_color32();
        visuals.code_bg_color = palette.chrome.to_color32();
        visuals.hyperlink_color = palette.accent_link.to_color32();
        visuals.error_fg_color = palette.error.to_color32();
        visuals.warn_fg_color = palette.warning_text.to_color32();
        visuals.window_stroke = Stroke::new(1.0_f32, border);
        visuals.window_corner_radius = radius_lg;
        visuals.menu_corner_radius = radius_sm;
        visuals.window_shadow = Shadow {
            offset: [0, 3],
            blur: 10,
            spread: 0,
            color: match resolved {
                ResolvedTheme::Dark => Color32::from_black_alpha(110),
                ResolvedTheme::Light => Color32::from_black_alpha(20),
            },
        };
        visuals.popup_shadow = Shadow {
            offset: [0, 2],
            blur: 8,
            spread: 0,
            color: match resolved {
                ResolvedTheme::Dark => Color32::from_black_alpha(96),
                ResolvedTheme::Light => Color32::from_black_alpha(16),
            },
        };

        visuals.selection.bg_fill = palette.row_selected.to_color32();
        visuals.selection.stroke = Stroke::new(1.5_f32, focus_color);

        style_widget(
            &mut visuals.widgets.noninteractive,
            palette.chrome,
            palette.chrome,
            1.0_f32,
            border_subtle,
            text,
            radius_sm,
        );
        style_widget(
            &mut visuals.widgets.inactive,
            palette.elevated,
            palette.elevated,
            1.0_f32,
            border,
            text,
            radius_sm,
        );
        style_widget(
            &mut visuals.widgets.hovered,
            palette.surface_hover,
            palette.surface_hover,
            1.0_f32,
            focus_color,
            text,
            radius_sm,
        );
        visuals.widgets.hovered.expansion = 0.0;
        style_widget(
            &mut visuals.widgets.active,
            palette.surface_active,
            palette.surface_active,
            1.5_f32,
            focus_color,
            text,
            radius_sm,
        );
        visuals.widgets.active.expansion = 0.0;
        style_widget(
            &mut visuals.widgets.open,
            palette.surface_hover,
            palette.surface_hover,
            1.0_f32,
            focus_color,
            text,
            radius_sm,
        );

        ctx.set_visuals(visuals);

        let mut style = (*ctx.style()).clone();
        style.text_styles = [
            (
                TextStyle::Heading,
                FontId::new(18.0, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(13.5, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(12.5, FontFamily::Monospace),
            ),
            (
                TextStyle::Small,
                FontId::new(11.5, FontFamily::Proportional),
            ),
        ]
        .into();
        style.animation_time = if keep_reduced {
            0.0
        } else {
            DEFAULT_ANIMATION_TIME
        };
        style.spacing.item_spacing = egui::vec2(6.0, 6.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size = egui::vec2(36.0, BUTTON_MIN_HEIGHT);
        style.spacing.window_margin = Margin::same(14);
        style.spacing.menu_margin = Margin::same(4);
        style.spacing.indent = 16.0;
        style.spacing.scroll.floating = false;
        style.interaction.selectable_labels = false;
        ctx.set_style(style);

        (resolved, palette)
    }

    pub fn sync_system_theme_if_needed(
        ctx: &egui::Context,
        pref: ThemePreference,
        resolved: &mut ResolvedTheme,
        palette: &mut ThemePalette,
    ) -> bool {
        if pref != ThemePreference::System {
            return false;
        }
        let next = pref.resolve_with_system(resolve_system_theme(ctx));
        if next == *resolved {
            return false;
        }
        let (applied_resolved, applied_palette) = apply_theme(ctx, pref);
        *resolved = applied_resolved;
        *palette = applied_palette;
        true
    }

    pub fn modal_width(ctx: &egui::Context, ideal_w: f32) -> f32 {
        (ctx.screen_rect().width() - 48.0).clamp(320.0, ideal_w)
    }

    pub fn rail_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.chrome.to_color32())
            .inner_margin(Margin::symmetric(10, 12))
    }

    pub fn workspace_header_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.canvas.to_color32())
            .inner_margin(Margin::symmetric(18, 10))
    }

    pub fn chrome_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.surface.to_color32())
            .inner_margin(Margin::symmetric(18, 8))
    }

    pub fn pref_group_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.surface.to_color32())
            .corner_radius(CornerRadius::same(GROUP_RADIUS))
            .inner_margin(Margin::ZERO)
    }

    pub fn status_bar_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.surface.to_color32())
            .inner_margin(Margin::symmetric(18, 8))
    }

    pub fn banner_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.info_bg.to_color32())
            .inner_margin(Margin::symmetric(18, 8))
    }

    pub fn disconnect_banner_frame(dark_mode: bool) -> egui::Frame {
        let fill = if dark_mode {
            Color32::from_rgb(0x1C, 0x15, 0x1A)
        } else {
            Color32::from_rgb(0xFE, 0xF2, 0xF2)
        };
        egui::Frame::NONE
            .fill(fill)
            .inner_margin(Margin::symmetric(18, 8))
    }

    pub fn pill_frame(fill: Color32) -> egui::Frame {
        egui::Frame::NONE
            .fill(fill)
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(8, 2))
    }

    pub fn paint_focus_ring(ui: &egui::Ui, resp: &egui::Response, radius: CornerRadius) {
        if resp.has_focus() {
            ui.painter().rect_stroke(
                resp.rect.expand(1.0),
                radius,
                Stroke::new(1.5_f32, ui.visuals().selection.stroke.color),
                egui::StrokeKind::Outside,
            );
        }
    }

    pub fn add_primary_button(
        ui: &mut egui::Ui,
        label: &str,
        palette: &ThemePalette,
    ) -> egui::Response {
        add_primary_button_enabled(ui, true, label, palette)
    }

    pub fn add_primary_button_enabled(
        ui: &mut egui::Ui,
        enabled: bool,
        label: &str,
        palette: &ThemePalette,
    ) -> egui::Response {
        add_primary_button_sized(
            ui,
            enabled,
            label,
            egui::vec2(0.0, BUTTON_MIN_HEIGHT),
            palette,
        )
    }

    pub fn add_primary_button_sized(
        ui: &mut egui::Ui,
        enabled: bool,
        label: &str,
        min_size: egui::Vec2,
        palette: &ThemePalette,
    ) -> egui::Response {
        let is_dark = ui.visuals().dark_mode;
        ui.scope(|ui| {
            let radius = CornerRadius::same(CONTROL_RADIUS);
            ui.spacing_mut().button_padding = egui::vec2(10.0, 5.0);
            let text = palette.accent_text.to_color32();
            let disabled_fill = if is_dark {
                palette.surface.to_color32()
            } else {
                palette.surface_hover.to_color32()
            };
            let disabled_text = palette.text_muted.to_color32();
            let rest_stroke = Stroke::new(1.0_f32, palette.accent.to_color32());
            let hover_stroke = Stroke::new(1.0_f32, palette.accent_hover.to_color32());
            let w = &mut ui.visuals_mut().widgets;
            w.noninteractive.weak_bg_fill = disabled_fill;
            w.noninteractive.bg_fill = disabled_fill;
            w.noninteractive.bg_stroke = Stroke::new(1.0_f32, palette.border_subtle.to_color32());
            w.noninteractive.fg_stroke = Stroke::new(1.0_f32, disabled_text);
            w.noninteractive.corner_radius = radius;

            w.inactive.weak_bg_fill = palette.accent.to_color32();
            w.inactive.bg_fill = palette.accent.to_color32();
            w.inactive.bg_stroke = rest_stroke;
            w.inactive.fg_stroke = Stroke::new(1.0_f32, text);
            w.inactive.corner_radius = radius;

            w.hovered.weak_bg_fill = palette.accent_hover.to_color32();
            w.hovered.bg_fill = palette.accent_hover.to_color32();
            w.hovered.bg_stroke = hover_stroke;
            w.hovered.fg_stroke = Stroke::new(1.0_f32, text);
            w.hovered.corner_radius = radius;

            w.active.weak_bg_fill = palette.accent_active.to_color32();
            w.active.bg_fill = palette.accent_active.to_color32();
            w.active.bg_stroke = hover_stroke;
            w.active.fg_stroke = Stroke::new(1.0_f32, text);
            w.active.corner_radius = radius;

            let rich = if enabled {
                egui::RichText::new(label).strong().color(text)
            } else {
                egui::RichText::new(label).color(disabled_text)
            };
            let resp = ui.add_enabled(
                enabled,
                egui::Button::new(rich)
                    .corner_radius(radius)
                    .min_size(min_size),
            );
            paint_focus_ring(ui, &resp, radius);
            resp
        })
        .inner
    }

    pub fn add_destructive_button(
        ui: &mut egui::Ui,
        label: &str,
        palette: &ThemePalette,
    ) -> egui::Response {
        let is_dark = ui.visuals().dark_mode;
        let hover_fill = if is_dark {
            Color32::from_rgb(0xD8, 0x32, 0x42)
        } else {
            Color32::from_rgb(0xA6, 0x1E, 0x1E)
        };
        let active_fill = if is_dark {
            Color32::from_rgb(0xAC, 0x1D, 0x2B)
        } else {
            Color32::from_rgb(0x8E, 0x19, 0x19)
        };
        let hover_stroke = if is_dark {
            Stroke::new(1.0_f32, palette.error.to_color32())
        } else {
            Stroke::NONE
        };
        ui.scope(|ui| {
            let radius = CornerRadius::same(CONTROL_RADIUS);
            let text = palette.destructive_text.to_color32();
            let w = &mut ui.visuals_mut().widgets;
            w.inactive.weak_bg_fill = palette.destructive.to_color32();
            w.inactive.bg_fill = palette.destructive.to_color32();
            w.inactive.bg_stroke = Stroke::NONE;
            w.inactive.fg_stroke = Stroke::new(1.0_f32, text);
            w.inactive.corner_radius = radius;

            w.hovered.weak_bg_fill = hover_fill;
            w.hovered.bg_fill = hover_fill;
            w.hovered.bg_stroke = hover_stroke;
            w.hovered.fg_stroke = Stroke::new(1.0_f32, text);
            w.hovered.corner_radius = radius;

            w.active.weak_bg_fill = active_fill;
            w.active.bg_fill = active_fill;
            w.active.bg_stroke = hover_stroke;
            w.active.fg_stroke = Stroke::new(1.0_f32, text);
            w.active.corner_radius = radius;

            let resp = ui.add(
                egui::Button::new(egui::RichText::new(label).strong())
                    .corner_radius(radius)
                    .min_size(egui::vec2(0.0, BUTTON_MIN_HEIGHT)),
            );
            paint_focus_ring(ui, &resp, radius);
            resp
        })
        .inner
    }

    pub fn add_subtle_danger_button(
        ui: &mut egui::Ui,
        enabled: bool,
        label: &str,
        palette: &ThemePalette,
    ) -> egui::Response {
        let is_dark = ui.visuals().dark_mode;
        let fg = palette.error.to_color32();
        let border = if is_dark {
            Color32::from_rgb(0x4A, 0x25, 0x2C)
        } else {
            Color32::from_rgb(0xE5, 0xB8, 0xB8)
        };
        let hover_fill = if is_dark {
            Color32::from_rgb(0x26, 0x16, 0x1B)
        } else {
            Color32::from_rgb(0xFE, 0xF2, 0xF2)
        };
        let active_fill = if is_dark {
            Color32::from_rgb(0x34, 0x1A, 0x21)
        } else {
            Color32::from_rgb(0xFE, 0xE2, 0xE2)
        };
        ui.scope(|ui| {
            let radius = CornerRadius::same(CONTROL_RADIUS);
            let w = &mut ui.visuals_mut().widgets;
            w.inactive.weak_bg_fill = Color32::TRANSPARENT;
            w.inactive.bg_fill = Color32::TRANSPARENT;
            w.inactive.bg_stroke = Stroke::new(1.0_f32, border);
            w.inactive.fg_stroke = Stroke::new(1.0_f32, fg);
            w.inactive.corner_radius = radius;

            w.hovered.weak_bg_fill = hover_fill;
            w.hovered.bg_fill = hover_fill;
            w.hovered.bg_stroke = Stroke::new(1.0_f32, fg);
            w.hovered.fg_stroke = Stroke::new(1.0_f32, fg);
            w.hovered.corner_radius = radius;

            w.active.weak_bg_fill = active_fill;
            w.active.bg_fill = active_fill;
            w.active.bg_stroke = Stroke::new(1.0_f32, fg);
            w.active.fg_stroke = Stroke::new(1.0_f32, fg);
            w.active.corner_radius = radius;

            let resp = ui.add_enabled(
                enabled,
                egui::Button::new(egui::RichText::new(label).color(fg))
                    .corner_radius(radius)
                    .min_size(egui::vec2(0.0, BUTTON_MIN_HEIGHT)),
            );
            paint_focus_ring(ui, &resp, radius);
            resp
        })
        .inner
    }

    pub fn dialog_callout_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.surface.to_color32())
            .stroke(Stroke::new(1.0_f32, palette.border_subtle.to_color32()))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 7))
    }

    pub fn dialog_notice_frame(palette: &ThemePalette, is_dark: bool, danger: bool) -> egui::Frame {
        let (fill, stroke) = if danger {
            if is_dark {
                (
                    Color32::from_rgb(0x1F, 0x15, 0x19),
                    Color32::from_rgb(0x4A, 0x25, 0x2C),
                )
            } else {
                (
                    Color32::from_rgb(0xFE, 0xF2, 0xF2),
                    Color32::from_rgb(0xFE, 0xCA, 0xCA),
                )
            }
        } else {
            (
                palette.surface.to_color32(),
                palette.border_subtle.to_color32(),
            )
        };
        egui::Frame::NONE
            .fill(fill)
            .stroke(Stroke::new(1.0_f32, stroke))
            .corner_radius(CornerRadius::same(7))
            .inner_margin(egui::Margin::symmetric(12, 9))
    }

    pub fn status_pill_colors(
        palette: &ThemePalette,
        is_dark: bool,
        status: lindm_core::PersistedStatus,
        verifying: bool,
    ) -> (Color32, Color32, &'static str) {
        if verifying {
            let bg = if is_dark {
                Color32::from_rgb(0x24, 0x1B, 0x14)
            } else {
                Color32::from_rgb(0xFD, 0xF1, 0xE6)
            };
            return (bg, palette.accent_link.to_color32(), "Verifying");
        }
        match status {
            lindm_core::PersistedStatus::Downloading => {
                let bg = if is_dark {
                    Color32::from_rgb(0x24, 0x1B, 0x14)
                } else {
                    Color32::from_rgb(0xFD, 0xF1, 0xE6)
                };
                (bg, palette.accent_link.to_color32(), "Downloading")
            }
            lindm_core::PersistedStatus::Queued => {
                let bg = if is_dark {
                    palette.elevated.to_color32()
                } else {
                    palette.surface_hover.to_color32()
                };
                (bg, palette.text_muted.to_color32(), "Queued")
            }
            lindm_core::PersistedStatus::Paused => {
                let bg = if is_dark {
                    palette.elevated.to_color32()
                } else {
                    palette.surface_hover.to_color32()
                };
                (bg, palette.text_muted.to_color32(), "Paused")
            }
            lindm_core::PersistedStatus::Completed => {
                let bg = if is_dark {
                    Color32::from_rgb(0x13, 0x26, 0x1C)
                } else {
                    Color32::from_rgb(0xE8, 0xF6, 0xEE)
                };
                (bg, palette.success.to_color32(), "Completed")
            }
            lindm_core::PersistedStatus::Failed => {
                let bg = if is_dark {
                    Color32::from_rgb(0x2A, 0x17, 0x1B)
                } else {
                    Color32::from_rgb(0xFC, 0xEC, 0xEC)
                };
                (bg, palette.error.to_color32(), "Failed")
            }
        }
    }

    pub fn add_toolbar_button(
        ui: &mut egui::Ui,
        label: &str,
        active: bool,
        palette: &ThemePalette,
    ) -> egui::Response {
        add_toolbar_button_enabled(ui, true, label, active, palette)
    }

    pub fn add_toolbar_button_enabled(
        ui: &mut egui::Ui,
        enabled: bool,
        label: &str,
        active: bool,
        palette: &ThemePalette,
    ) -> egui::Response {
        ui.scope(|ui| {
            let radius = CornerRadius::same(CONTROL_RADIUS);
            ui.spacing_mut().button_padding = egui::vec2(10.0, 5.0);
            let text_color = if active {
                palette.text.to_color32()
            } else {
                palette.text_muted.to_color32()
            };
            let rest_fill = if active {
                palette.row_selected.to_color32()
            } else {
                Color32::TRANSPARENT
            };
            let w = &mut ui.visuals_mut().widgets;
            w.noninteractive.weak_bg_fill = rest_fill;
            w.noninteractive.bg_fill = rest_fill;
            w.noninteractive.bg_stroke = Stroke::NONE;
            w.noninteractive.fg_stroke = Stroke::new(1.0_f32, palette.text_muted.to_color32());
            w.noninteractive.corner_radius = radius;

            w.inactive.weak_bg_fill = rest_fill;
            w.inactive.bg_fill = rest_fill;
            w.inactive.bg_stroke = Stroke::NONE;
            w.inactive.fg_stroke = Stroke::new(1.0_f32, text_color);
            w.inactive.corner_radius = radius;

            w.hovered.weak_bg_fill = palette.surface_hover.to_color32();
            w.hovered.bg_fill = palette.surface_hover.to_color32();
            w.hovered.bg_stroke = Stroke::NONE;
            w.hovered.fg_stroke = Stroke::new(1.0_f32, palette.text.to_color32());
            w.hovered.corner_radius = radius;

            w.active.weak_bg_fill = palette.surface_active.to_color32();
            w.active.bg_fill = palette.surface_active.to_color32();
            w.active.bg_stroke = Stroke::NONE;
            w.active.fg_stroke = Stroke::new(1.0_f32, palette.text.to_color32());
            w.active.corner_radius = radius;

            let rich = if active {
                egui::RichText::new(label).strong()
            } else {
                egui::RichText::new(label)
            };
            let resp = ui.add_enabled(
                enabled,
                egui::Button::new(rich)
                    .frame(true)
                    .corner_radius(radius)
                    .min_size(egui::vec2(0.0, BUTTON_MIN_HEIGHT)),
            );
            paint_focus_ring(ui, &resp, radius);
            resp
        })
        .inner
    }

    pub fn add_settings_tab_button(
        ui: &mut egui::Ui,
        label: &str,
        active: bool,
        palette: &ThemePalette,
    ) -> egui::Response {
        add_toolbar_button(ui, label, active, palette)
    }

    pub fn add_toggle_switch(
        ui: &mut egui::Ui,
        value: &mut bool,
        accessible_label: &str,
        enabled: bool,
        palette: &ThemePalette,
    ) -> egui::Response {
        let desired_size = egui::vec2(38.0, 22.0);
        let sense = if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        };
        let (rect, mut resp) = ui.allocate_exact_size(desired_size, sense);
        if enabled {
            resp = resp.on_hover_cursor(CursorIcon::PointingHand);
            if resp.clicked() {
                *value = !*value;
                resp.mark_changed();
            }
        }
        resp.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Checkbox,
                enabled,
                *value,
                accessible_label,
            )
        });

        let anim_t = animate_bool_motion(ui.ctx(), resp.id, *value, 0.13);
        let track_color = lerp_color(
            palette.toggle_off.to_color32(),
            palette.toggle_on.to_color32(),
            anim_t,
        );
        let border_color = if *value {
            palette.toggle_on.to_color32()
        } else {
            palette.border.to_color32()
        };
        let mut track = track_color;
        let mut thumb = palette.toggle_thumb.to_color32();
        if !enabled {
            track = track.linear_multiply(0.5);
            thumb = thumb.linear_multiply(0.6);
        }
        let radius = CornerRadius::same(11);
        ui.painter().rect_filled(rect, radius, track);
        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(1.0_f32, border_color),
            egui::StrokeKind::Inside,
        );
        let thumb_r = 7.5_f32;
        let cx = egui::lerp((rect.left() + 11.0)..=(rect.right() - 11.0), anim_t);
        ui.painter()
            .circle_filled(egui::pos2(cx, rect.center().y), thumb_r, thumb);
        paint_focus_ring(ui, &resp, radius);
        resp
    }

    pub fn add_segmented_theme_control(
        ui: &mut egui::Ui,
        current: ThemePreference,
        palette: &ThemePalette,
    ) -> Option<ThemePreference> {
        let mut next = None;
        let container_bg = if ui.visuals().dark_mode {
            palette.input_bg.to_color32()
        } else {
            palette.row_selected.to_color32()
        };
        egui::Frame::NONE
            .fill(container_bg)
            .corner_radius(CornerRadius::same(7))
            .inner_margin(Margin::same(2))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for pref in [
                        ThemePreference::System,
                        ThemePreference::Light,
                        ThemePreference::Dark,
                    ] {
                        let active = current == pref;
                        let resp = ui
                            .scope(|ui| {
                                let radius = CornerRadius::same(5);
                                ui.spacing_mut().button_padding = egui::vec2(10.0, 4.0);
                                let active_bg = if ui.visuals().dark_mode {
                                    palette.row_selected.to_color32()
                                } else {
                                    palette.elevated.to_color32()
                                };
                                let fill = if active {
                                    active_bg
                                } else {
                                    Color32::TRANSPARENT
                                };
                                let fg = if active {
                                    palette.text.to_color32()
                                } else {
                                    palette.text_muted.to_color32()
                                };
                                let w = &mut ui.visuals_mut().widgets;
                                w.inactive.weak_bg_fill = fill;
                                w.inactive.bg_fill = fill;
                                w.inactive.bg_stroke = Stroke::NONE;
                                w.inactive.fg_stroke = Stroke::new(1.0_f32, fg);
                                w.inactive.corner_radius = radius;

                                w.hovered.weak_bg_fill = if active {
                                    active_bg
                                } else {
                                    palette.surface_hover.to_color32()
                                };
                                w.hovered.bg_fill = w.hovered.weak_bg_fill;
                                w.hovered.bg_stroke = Stroke::NONE;
                                w.hovered.fg_stroke =
                                    Stroke::new(1.0_f32, palette.text.to_color32());
                                w.hovered.corner_radius = radius;

                                w.active.weak_bg_fill = palette.surface_active.to_color32();
                                w.active.bg_fill = palette.surface_active.to_color32();
                                w.active.bg_stroke = Stroke::NONE;
                                w.active.fg_stroke =
                                    Stroke::new(1.0_f32, palette.text.to_color32());
                                w.active.corner_radius = radius;

                                let text = if active {
                                    egui::RichText::new(pref.label()).strong()
                                } else {
                                    egui::RichText::new(pref.label())
                                };
                                let r = ui.add(
                                    egui::Button::new(text)
                                        .corner_radius(radius)
                                        .min_size(egui::vec2(56.0, 26.0)),
                                );
                                paint_focus_ring(ui, &r, radius);
                                r
                            })
                            .inner;
                        if resp.clicked() && !active {
                            next = Some(pref);
                        }
                    }
                });
            });
        next
    }

    pub fn add_about_link_row(
        ui: &mut egui::Ui,
        label: &str,
        url: &str,
        palette: &ThemePalette,
    ) -> egui::Response {
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 40.0), egui::Sense::click());
        let resp = resp
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(url);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, true, label));

        let hover_t = animate_bool_motion(ui.ctx(), resp.id, resp.hovered(), 0.12);
        if resp.is_pointer_button_down_on() {
            ui.painter()
                .rect_filled(rect, 0.0, palette.surface_active.to_color32());
        } else if hover_t > 0.0 {
            let bg = lerp_color(
                palette.surface.to_color32(),
                palette.surface_hover.to_color32(),
                hover_t,
            );
            ui.painter().rect_filled(rect, 0.0, bg);
        }
        paint_focus_ring(ui, &resp, CornerRadius::same(4));

        let body_font = TextStyle::Body.resolve(ui.style());
        let label_galley =
            ui.fonts(|f| f.layout_no_wrap(label.to_string(), body_font, palette.text.to_color32()));
        ui.painter().galley(
            egui::pos2(
                rect.left() + 14.0,
                rect.center().y - label_galley.size().y * 0.5,
            ),
            label_galley,
            palette.text.to_color32(),
        );

        let arrow_font = TextStyle::Body.resolve(ui.style());
        let arrow_color = palette.text_muted.to_color32();
        let arrow_galley = ui.fonts(|f| f.layout_no_wrap("↗".to_string(), arrow_font, arrow_color));
        ui.painter().galley(
            egui::pos2(
                rect.right() - 14.0 - arrow_galley.size().x,
                rect.center().y - arrow_galley.size().y * 0.5,
            ),
            arrow_galley,
            arrow_color,
        );
        resp
    }

    pub fn secondary_button(label: &str) -> egui::Button<'static> {
        egui::Button::new(label.to_string())
            .corner_radius(CornerRadius::same(CONTROL_RADIUS))
            .min_size(egui::vec2(0.0, BUTTON_MIN_HEIGHT))
    }

    pub fn ghost_action_button(label: &str, palette: &ThemePalette) -> egui::Button<'static> {
        egui::Button::new(egui::RichText::new(label.to_string()).color(palette.text.to_color32()))
            .fill(palette.surface.to_color32())
            .stroke(Stroke::new(1.0_f32, palette.border_subtle.to_color32()))
            .corner_radius(CornerRadius::same(CONTROL_RADIUS))
            .min_size(egui::vec2(0.0, 30.0))
    }

    pub fn hint_text(label: &str, palette: &ThemePalette) -> egui::RichText {
        egui::RichText::new(label).color(palette.text_muted.to_color32())
    }
}
