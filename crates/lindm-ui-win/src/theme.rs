use std::path::{Path, PathBuf};

use lindm_client::{load_ui_theme, save_ui_theme, UiTheme};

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
    pub surface_hover: Rgb,
    pub surface_active: Rgb,
    pub input_bg: Rgb,
    pub row_hover: Rgb,
    pub row_selected: Rgb,
    pub border: Rgb,
    pub border_subtle: Rgb,
    pub text: Rgb,
    pub text_muted: Rgb,
    pub accent: Rgb,
    pub accent_hover: Rgb,
    pub accent_active: Rgb,
    pub accent_text: Rgb,
    pub accent_link: Rgb,
    pub accent_indicator: Rgb,
    pub progress_track: Rgb,
    pub progress_track_selected: Rgb,
    pub progress_paused: Rgb,
    pub success: Rgb,
    pub warning_text: Rgb,
    pub error: Rgb,
    pub destructive: Rgb,
    pub destructive_text: Rgb,
    pub info_bg: Rgb,
    pub info_border: Rgb,
}

impl ThemePalette {
    // Midnight Navy Workbench derived from LinDM's Tux-and-arrow icon palette (#FFFFFF, #0E162B, #5C6A79, #000000, #F1892D).
    pub const DARK: Self = Self {
        canvas: Rgb(0x0A, 0x10, 0x20),
        row_alt: Rgb(0x0D, 0x14, 0x26),
        table_header: Rgb(0x0E, 0x16, 0x2B),
        chrome: Rgb(0x0E, 0x16, 0x2B),
        surface: Rgb(0x15, 0x20, 0x3B),
        surface_hover: Rgb(0x1B, 0x28, 0x47),
        surface_active: Rgb(0x22, 0x32, 0x56),
        input_bg: Rgb(0x08, 0x0D, 0x1B),
        row_hover: Rgb(0x13, 0x1D, 0x36),
        row_selected: Rgb(0x18, 0x26, 0x47),
        border: Rgb(0x6F, 0x7F, 0x96),
        border_subtle: Rgb(0x1E, 0x2B, 0x48),
        text: Rgb(0xF3, 0xF6, 0xFA),
        text_muted: Rgb(0x97, 0xA6, 0xB8),
        accent: Rgb(0xF1, 0x89, 0x2D),
        accent_hover: Rgb(0xF5, 0x9A, 0x47),
        accent_active: Rgb(0xD9, 0x75, 0x1E),
        accent_text: Rgb(0x0E, 0x16, 0x2B),
        accent_link: Rgb(0xF1, 0x89, 0x2D),
        accent_indicator: Rgb(0xF1, 0x89, 0x2D),
        progress_track: Rgb(0x22, 0x30, 0x4F),
        progress_track_selected: Rgb(0x0F, 0x1A, 0x33),
        progress_paused: Rgb(0x8F, 0xA0, 0xB3),
        success: Rgb(0x4A, 0xDE, 0x80),
        warning_text: Rgb(0xFB, 0xBF, 0x24),
        error: Rgb(0xF8, 0x71, 0x71),
        destructive: Rgb(0xC8, 0x23, 0x33),
        destructive_text: Rgb(0xFF, 0xFF, 0xFF),
        info_bg: Rgb(0x15, 0x21, 0x3C),
        info_border: Rgb(0xF1, 0x89, 0x2D),
    };

    // Arctic Paper & Midnight Ink derived from LinDM's Tux-and-arrow icon palette.
    pub const LIGHT: Self = Self {
        canvas: Rgb(0xFF, 0xFF, 0xFF),
        row_alt: Rgb(0xFA, 0xFB, 0xFC),
        table_header: Rgb(0xF3, 0xF5, 0xF9),
        chrome: Rgb(0xF3, 0xF5, 0xF9),
        surface: Rgb(0xFF, 0xFF, 0xFF),
        surface_hover: Rgb(0xEC, 0xEF, 0xF4),
        surface_active: Rgb(0xE4, 0xE9, 0xF0),
        input_bg: Rgb(0xFF, 0xFF, 0xFF),
        row_hover: Rgb(0xF5, 0xF7, 0xFA),
        row_selected: Rgb(0xEF, 0xF2, 0xF7),
        border: Rgb(0x5C, 0x6A, 0x79),
        border_subtle: Rgb(0xDC, 0xE2, 0xEC),
        text: Rgb(0x0E, 0x16, 0x2B),
        text_muted: Rgb(0x5C, 0x6A, 0x79),
        accent: Rgb(0x0E, 0x16, 0x2B),
        accent_hover: Rgb(0x1A, 0x27, 0x48),
        accent_active: Rgb(0x24, 0x35, 0x5E),
        accent_text: Rgb(0xFF, 0xFF, 0xFF),
        accent_link: Rgb(0xAD, 0x4C, 0x05),
        accent_indicator: Rgb(0xC4, 0x5A, 0x08),
        progress_track: Rgb(0xDC, 0xE2, 0xEC),
        progress_track_selected: Rgb(0xCF, 0xD8, 0xE6),
        progress_paused: Rgb(0x5C, 0x6A, 0x79),
        success: Rgb(0x13, 0x75, 0x38),
        warning_text: Rgb(0xA3, 0x4A, 0x08),
        error: Rgb(0xB9, 0x1C, 0x1C),
        destructive: Rgb(0xB9, 0x1C, 0x1C),
        destructive_text: Rgb(0xFF, 0xFF, 0xFF),
        info_bg: Rgb(0xFF, 0xF6, 0xEE),
        info_border: Rgb(0xC4, 0x5A, 0x08),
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
    const MODAL_RADIUS: u8 = 8;
    const BUTTON_MIN_HEIGHT: f32 = 28.0;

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
        let focus_color = palette.accent_indicator.to_color32();
        let radius_sm = CornerRadius::same(CONTROL_RADIUS);
        let radius_lg = CornerRadius::same(MODAL_RADIUS);

        visuals.override_text_color = None;
        visuals.panel_fill = palette.canvas.to_color32();
        visuals.window_fill = palette.surface.to_color32();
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
                ResolvedTheme::Dark => Color32::from_black_alpha(120),
                ResolvedTheme::Light => Color32::from_black_alpha(24),
            },
        };
        visuals.popup_shadow = Shadow {
            offset: [0, 2],
            blur: 8,
            spread: 0,
            color: match resolved {
                ResolvedTheme::Dark => Color32::from_black_alpha(104),
                ResolvedTheme::Light => Color32::from_black_alpha(18),
            },
        };

        visuals.selection.bg_fill = palette.row_selected.to_color32();
        visuals.selection.stroke = Stroke::new(2.0_f32, focus_color);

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
            palette.surface,
            palette.surface,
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
            .inner_margin(Margin::symmetric(16, 10))
    }

    pub fn chrome_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.chrome.to_color32())
            .inner_margin(Margin::symmetric(16, 8))
    }

    pub fn status_bar_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.canvas.to_color32())
            .inner_margin(Margin::symmetric(16, 8))
    }

    pub fn banner_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.info_bg.to_color32())
            .inner_margin(Margin::symmetric(16, 8))
    }

    pub fn pill_frame(fill: Color32) -> egui::Frame {
        egui::Frame::NONE
            .fill(fill)
            .corner_radius(CornerRadius::same(5))
            .inner_margin(Margin::symmetric(7, 2))
    }

    pub fn paint_focus_ring(ui: &egui::Ui, resp: &egui::Response, radius: CornerRadius) {
        if resp.has_focus() {
            ui.painter().rect_stroke(
                resp.rect.expand(1.0),
                radius,
                Stroke::new(2.0_f32, ui.visuals().selection.stroke.color),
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
            ui.spacing_mut().button_padding = egui::vec2(12.0, 6.0);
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
                palette.accent_link.to_color32()
            } else {
                palette.text.to_color32()
            };
            let rest_fill = if active {
                palette.surface_active.to_color32()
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
            w.hovered.fg_stroke = Stroke::new(1.0_f32, text_color);
            w.hovered.corner_radius = radius;

            w.active.weak_bg_fill = palette.surface_active.to_color32();
            w.active.bg_fill = palette.surface_active.to_color32();
            w.active.bg_stroke = Stroke::NONE;
            w.active.fg_stroke = Stroke::new(1.0_f32, text_color);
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
        let resp = add_toolbar_button(ui, label, active, palette);
        if active {
            let y = resp.rect.bottom() - 1.0;
            ui.painter().line_segment(
                [
                    egui::pos2(resp.rect.left() + 4.0, y),
                    egui::pos2(resp.rect.right() - 4.0, y),
                ],
                Stroke::new(2.0_f32, palette.accent_indicator.to_color32()),
            );
        }
        resp
    }

    pub fn styled_link(ui: &mut egui::Ui, label: &str, palette: &ThemePalette) -> egui::Response {
        ui.add(egui::Link::new(
            egui::RichText::new(label)
                .color(palette.accent_link.to_color32())
                .underline(),
        ))
        .on_hover_cursor(CursorIcon::PointingHand)
    }

    pub fn secondary_button(label: &str) -> egui::Button<'static> {
        egui::Button::new(label.to_string())
            .corner_radius(CornerRadius::same(CONTROL_RADIUS))
            .min_size(egui::vec2(0.0, BUTTON_MIN_HEIGHT))
    }

    pub fn hint_text(label: &str, palette: &ThemePalette) -> egui::RichText {
        egui::RichText::new(label).color(palette.text_muted.to_color32())
    }
}
