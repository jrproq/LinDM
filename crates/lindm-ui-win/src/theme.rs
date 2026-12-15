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
    pub chrome: Rgb,
    pub surface: Rgb,
    pub surface_hover: Rgb,
    pub surface_active: Rgb,
    pub input_bg: Rgb,
    pub row_alt: Rgb,
    pub row_hover: Rgb,
    pub row_selected: Rgb,
    pub border: Rgb,
    pub border_subtle: Rgb,
    pub text: Rgb,
    pub text_muted: Rgb,
    pub accent: Rgb,
    pub accent_text: Rgb,
    pub accent_link: Rgb,
    pub progress_track: Rgb,
    pub error: Rgb,
    pub success: Rgb,
    pub warning_bg: Rgb,
    pub warning_border: Rgb,
    pub warning_text: Rgb,
}

impl ThemePalette {
    pub const DARK: Self = Self {
        canvas: Rgb(26, 29, 35),
        chrome: Rgb(34, 38, 46),
        surface: Rgb(38, 43, 52),
        surface_hover: Rgb(49, 56, 68),
        surface_active: Rgb(59, 68, 84),
        input_bg: Rgb(29, 33, 40),
        row_alt: Rgb(30, 34, 41),
        row_hover: Rgb(40, 46, 56),
        row_selected: Rgb(36, 59, 87),
        border: Rgb(129, 141, 161),
        border_subtle: Rgb(52, 59, 71),
        text: Rgb(238, 241, 245),
        text_muted: Rgb(184, 194, 209),
        accent: Rgb(76, 144, 224),
        accent_text: Rgb(15, 20, 26),
        accent_link: Rgb(128, 188, 255),
        progress_track: Rgb(48, 55, 68),
        error: Rgb(245, 154, 146),
        success: Rgb(127, 209, 153),
        warning_bg: Rgb(34, 48, 68),
        warning_border: Rgb(76, 144, 224),
        warning_text: Rgb(240, 185, 102),
    };

    pub const LIGHT: Self = Self {
        canvas: Rgb(255, 255, 255),
        chrome: Rgb(245, 246, 248),
        surface: Rgb(255, 255, 255),
        surface_hover: Rgb(233, 237, 243),
        surface_active: Rgb(220, 227, 238),
        input_bg: Rgb(255, 255, 255),
        row_alt: Rgb(250, 251, 253),
        row_hover: Rgb(239, 244, 250),
        row_selected: Rgb(220, 232, 248),
        border: Rgb(133, 143, 158),
        border_subtle: Rgb(221, 226, 232),
        text: Rgb(27, 32, 40),
        text_muted: Rgb(74, 85, 102),
        accent: Rgb(30, 91, 184),
        accent_text: Rgb(255, 255, 255),
        accent_link: Rgb(27, 82, 166),
        progress_track: Rgb(226, 231, 239),
        error: Rgb(179, 38, 30),
        success: Rgb(26, 107, 58),
        warning_bg: Rgb(238, 244, 252),
        warning_border: Rgb(30, 91, 184),
        warning_text: Rgb(138, 75, 0),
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

    use egui::{self, Color32, CornerRadius, FontFamily, Margin, Shadow, Stroke};

    use super::{windows_font_candidates, ResolvedTheme, Rgb, ThemePalette, ThemePreference};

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
        let semibold = load_first_font(windir_ref, &["seguisb.ttf", "segoeuib.ttf"]);
        let mono = load_first_font(windir_ref, &["consola.ttf"]);

        if regular.is_none() && semibold.is_none() && mono.is_none() {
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
        if let Some(bytes) = semibold {
            fonts.font_data.insert(
                "segoe_ui_semibold".to_string(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            let mut strong_chain = vec!["segoe_ui_semibold".to_string()];
            if let Some(prop) = fonts.families.get(&FontFamily::Proportional) {
                strong_chain.extend(prop.iter().cloned());
            }
            fonts
                .families
                .insert(FontFamily::Name("semibold".into()), strong_chain);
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

    pub fn apply_theme(
        ctx: &egui::Context,
        pref: ThemePreference,
    ) -> (ResolvedTheme, ThemePalette) {
        let system = ctx.system_theme().map(|t| match t {
            egui::Theme::Dark => ResolvedTheme::Dark,
            egui::Theme::Light => ResolvedTheme::Light,
        });
        let resolved = pref.resolve_with_system(system);
        let palette = ThemePalette::for_theme(resolved);
        let mut visuals = match resolved {
            ResolvedTheme::Dark => egui::Visuals::dark(),
            ResolvedTheme::Light => egui::Visuals::light(),
        };

        let text = palette.text.to_color32();
        let border = palette.border.to_color32();
        let border_subtle = palette.border_subtle.to_color32();
        let accent = palette.accent.to_color32();
        let radius_sm = CornerRadius::same(3);
        let radius_lg = CornerRadius::same(4);

        visuals.override_text_color = Some(text);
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
                ResolvedTheme::Dark => Color32::from_black_alpha(110),
                ResolvedTheme::Light => Color32::from_black_alpha(26),
            },
        };
        visuals.popup_shadow = Shadow {
            offset: [0, 2],
            blur: 8,
            spread: 0,
            color: match resolved {
                ResolvedTheme::Dark => Color32::from_black_alpha(96),
                ResolvedTheme::Light => Color32::from_black_alpha(20),
            },
        };

        visuals.selection.bg_fill = palette.row_selected.to_color32();
        visuals.selection.stroke = Stroke::new(2.0_f32, accent);

        style_widget(
            &mut visuals.widgets.noninteractive,
            palette.chrome,
            palette.chrome,
            1.0,
            border_subtle,
            text,
            radius_sm,
        );
        style_widget(
            &mut visuals.widgets.inactive,
            palette.surface,
            palette.surface,
            1.0,
            border,
            text,
            radius_sm,
        );
        style_widget(
            &mut visuals.widgets.hovered,
            palette.surface_hover,
            palette.surface_hover,
            1.0,
            accent,
            text,
            radius_sm,
        );
        visuals.widgets.hovered.expansion = 0.0;
        style_widget(
            &mut visuals.widgets.active,
            palette.surface_active,
            palette.surface_active,
            1.5,
            accent,
            text,
            radius_sm,
        );
        visuals.widgets.active.expansion = 0.0;
        style_widget(
            &mut visuals.widgets.open,
            palette.surface_hover,
            palette.surface_hover,
            1.0,
            accent,
            text,
            radius_sm,
        );

        ctx.set_visuals(visuals);

        let mut style = (*ctx.style()).clone();
        style.spacing.item_spacing = egui::vec2(6.0, 5.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.interact_size = egui::vec2(36.0, 26.0);
        style.spacing.window_margin = Margin::same(12);
        style.spacing.menu_margin = Margin::same(4);
        style.spacing.indent = 16.0;
        style.interaction.selectable_labels = false;
        ctx.set_style(style);

        (resolved, palette)
    }

    pub fn chrome_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.chrome.to_color32())
            .inner_margin(Margin::symmetric(10, 6))
    }

    pub fn status_bar_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.chrome.to_color32())
            .inner_margin(Margin::symmetric(10, 5))
    }

    pub fn banner_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.warning_bg.to_color32())
            .inner_margin(Margin::symmetric(10, 6))
    }

    pub fn primary_button(label: &str, palette: &ThemePalette) -> egui::Button<'static> {
        egui::Button::new(
            egui::RichText::new(label.to_string())
                .color(palette.accent_text.to_color32())
                .strong(),
        )
        .fill(palette.accent.to_color32())
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(3))
        .min_size(egui::vec2(0.0, 28.0))
    }

    pub fn toolbar_button(
        label: &str,
        active: bool,
        palette: &ThemePalette,
    ) -> egui::Button<'static> {
        if active {
            egui::Button::new(
                egui::RichText::new(label.to_string())
                    .color(palette.accent_link.to_color32())
                    .strong(),
            )
            .fill(palette.row_selected.to_color32())
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(3))
            .min_size(egui::vec2(0.0, 28.0))
        } else {
            egui::Button::new(
                egui::RichText::new(label.to_string()).color(palette.text.to_color32()),
            )
            .frame(false)
            .corner_radius(CornerRadius::same(3))
            .min_size(egui::vec2(0.0, 28.0))
        }
    }

    pub fn secondary_button(label: &str) -> egui::Button<'static> {
        egui::Button::new(label.to_string())
            .corner_radius(CornerRadius::same(3))
            .min_size(egui::vec2(0.0, 28.0))
    }

    pub fn hint_text(label: &str, palette: &ThemePalette) -> egui::RichText {
        egui::RichText::new(label).color(palette.text_muted.to_color32())
    }
}
