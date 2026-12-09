#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreference {
    #[default]
    System,
    Dark,
    Light,
}

impl ThemePreference {
    pub fn resolve(self, system_is_dark: bool) -> ResolvedTheme {
        match self {
            Self::System => {
                if system_is_dark {
                    ResolvedTheme::Dark
                } else {
                    ResolvedTheme::Light
                }
            }
            Self::Dark => ResolvedTheme::Dark,
            Self::Light => ResolvedTheme::Light,
        }
    }

    pub fn toggle(self, current: ResolvedTheme) -> Self {
        match current {
            ResolvedTheme::Dark => Self::Light,
            ResolvedTheme::Light => Self::Dark,
        }
    }

    pub fn label(self, current: ResolvedTheme) -> &'static str {
        match (self, current) {
            (Self::System, ResolvedTheme::Dark) => "Dark",
            (Self::System, ResolvedTheme::Light) => "Light",
            (Self::Dark, _) => "Dark",
            (Self::Light, _) => "Light",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedTheme {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    #[cfg(windows)]
    pub const fn to_color32(self) -> eframe::egui::Color32 {
        eframe::egui::Color32::from_rgb(self.0, self.1, self.2)
    }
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
    pub accent_hover: Rgb,
    pub accent_text: Rgb,
    pub accent_link: Rgb,
    pub progress_track: Rgb,
    pub error: Rgb,
    pub success: Rgb,
    pub warning_bg: Rgb,
    pub warning_border: Rgb,
}

impl ThemePalette {
    pub const DARK: Self = Self {
        canvas: Rgb(24, 27, 32),
        chrome: Rgb(32, 36, 43),
        surface: Rgb(37, 42, 51),
        surface_hover: Rgb(47, 54, 65),
        surface_active: Rgb(56, 64, 77),
        input_bg: Rgb(28, 32, 39),
        row_alt: Rgb(29, 33, 40),
        row_hover: Rgb(38, 44, 54),
        row_selected: Rgb(34, 54, 76),
        border: Rgb(100, 112, 132),
        border_subtle: Rgb(52, 59, 71),
        text: Rgb(243, 245, 248),
        text_muted: Rgb(168, 178, 193),
        accent: Rgb(70, 136, 189),
        accent_hover: Rgb(131, 215, 234),
        accent_text: Rgb(15, 20, 26),
        accent_link: Rgb(131, 215, 234),
        progress_track: Rgb(46, 53, 64),
        error: Rgb(242, 139, 130),
        success: Rgb(129, 201, 149),
        warning_bg: Rgb(34, 48, 66),
        warning_border: Rgb(70, 136, 189),
    };

    pub const LIGHT: Self = Self {
        canvas: Rgb(245, 247, 250),
        chrome: Rgb(255, 255, 255),
        surface: Rgb(255, 255, 255),
        surface_hover: Rgb(238, 242, 248),
        surface_active: Rgb(225, 232, 242),
        input_bg: Rgb(255, 255, 255),
        row_alt: Rgb(249, 250, 252),
        row_hover: Rgb(236, 242, 250),
        row_selected: Rgb(220, 232, 246),
        border: Rgb(118, 131, 150),
        border_subtle: Rgb(216, 222, 231),
        text: Rgb(26, 31, 41),
        text_muted: Rgb(82, 93, 110),
        accent: Rgb(48, 75, 142),
        accent_hover: Rgb(61, 93, 171),
        accent_text: Rgb(255, 255, 255),
        accent_link: Rgb(48, 75, 142),
        progress_track: Rgb(222, 228, 237),
        error: Rgb(179, 38, 30),
        success: Rgb(30, 111, 61),
        warning_bg: Rgb(234, 241, 251),
        warning_border: Rgb(48, 75, 142),
    };

    pub const fn for_theme(theme: ResolvedTheme) -> Self {
        match theme {
            ResolvedTheme::Dark => Self::DARK,
            ResolvedTheme::Light => Self::LIGHT,
        }
    }
}

#[cfg(windows)]
pub mod egui_theme {
    use eframe::egui::{self, Color32, CornerRadius, Margin, Shadow, Stroke};

    use super::{ResolvedTheme, ThemePalette, ThemePreference};

    pub fn resolve_system_dark(ctx: &egui::Context) -> bool {
        !matches!(ctx.system_theme(), Some(egui::Theme::Light))
    }

    pub fn apply_theme(
        ctx: &egui::Context,
        pref: ThemePreference,
    ) -> (ResolvedTheme, ThemePalette) {
        let resolved = pref.resolve(resolve_system_dark(ctx));
        let palette = ThemePalette::for_theme(resolved);
        let mut visuals = match resolved {
            ResolvedTheme::Dark => egui::Visuals::dark(),
            ResolvedTheme::Light => egui::Visuals::light(),
        };

        let text = palette.text.to_color32();
        let border = palette.border.to_color32();
        let border_subtle = palette.border_subtle.to_color32();
        let accent = palette.accent.to_color32();
        let radius_sm = CornerRadius::same(6);
        let radius_lg = CornerRadius::same(8);

        visuals.override_text_color = Some(text);
        visuals.panel_fill = palette.canvas.to_color32();
        visuals.window_fill = palette.surface.to_color32();
        visuals.extreme_bg_color = palette.input_bg.to_color32();
        visuals.faint_bg_color = palette.row_alt.to_color32();
        visuals.code_bg_color = palette.chrome.to_color32();
        visuals.hyperlink_color = palette.accent_link.to_color32();
        visuals.error_fg_color = palette.error.to_color32();
        visuals.warn_fg_color = palette.accent_link.to_color32();
        visuals.window_stroke = Stroke::new(1.0_f32, border_subtle);
        visuals.window_corner_radius = radius_lg;
        visuals.menu_corner_radius = radius_sm;
        visuals.window_shadow = Shadow {
            offset: [0, 4],
            blur: 14,
            spread: 0,
            color: match resolved {
                ResolvedTheme::Dark => Color32::from_black_alpha(110),
                ResolvedTheme::Light => Color32::from_black_alpha(28),
            },
        };
        visuals.popup_shadow = Shadow {
            offset: [0, 3],
            blur: 10,
            spread: 0,
            color: match resolved {
                ResolvedTheme::Dark => Color32::from_black_alpha(96),
                ResolvedTheme::Light => Color32::from_black_alpha(22),
            },
        };

        visuals.selection.bg_fill = palette.row_selected.to_color32();
        visuals.selection.stroke = Stroke::new(1.5_f32, accent);

        visuals.widgets.noninteractive.bg_fill = palette.chrome.to_color32();
        visuals.widgets.noninteractive.weak_bg_fill = palette.chrome.to_color32();
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, border_subtle);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, text);
        visuals.widgets.noninteractive.corner_radius = radius_sm;

        visuals.widgets.inactive.bg_fill = palette.surface.to_color32();
        visuals.widgets.inactive.weak_bg_fill = palette.surface.to_color32();
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, border);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, text);
        visuals.widgets.inactive.corner_radius = radius_sm;

        visuals.widgets.hovered.bg_fill = palette.surface_hover.to_color32();
        visuals.widgets.hovered.weak_bg_fill = palette.surface_hover.to_color32();
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, accent);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, text);
        visuals.widgets.hovered.corner_radius = radius_sm;
        visuals.widgets.hovered.expansion = 0.0;

        visuals.widgets.active.bg_fill = palette.surface_active.to_color32();
        visuals.widgets.active.weak_bg_fill = palette.surface_active.to_color32();
        visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, text);
        visuals.widgets.active.corner_radius = radius_sm;
        visuals.widgets.active.expansion = 0.0;

        visuals.widgets.open.bg_fill = palette.surface_hover.to_color32();
        visuals.widgets.open.weak_bg_fill = palette.surface_hover.to_color32();
        visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, accent);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, text);
        visuals.widgets.open.corner_radius = radius_sm;

        ctx.set_visuals(visuals);

        let mut style = (*ctx.style()).clone();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size = egui::vec2(44.0, 28.0);
        style.spacing.window_margin = Margin::same(12);
        style.spacing.menu_margin = Margin::same(6);
        style.spacing.indent = 16.0;
        style.interaction.selectable_labels = false;
        ctx.set_style(style);

        (resolved, palette)
    }

    pub fn chrome_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.chrome.to_color32())
            .inner_margin(Margin::symmetric(12, 8))
            .stroke(Stroke::new(1.0_f32, palette.border_subtle.to_color32()))
    }

    pub fn status_bar_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.chrome.to_color32())
            .inner_margin(Margin::symmetric(12, 6))
            .stroke(Stroke::new(1.0_f32, palette.border_subtle.to_color32()))
    }

    pub fn banner_frame(palette: &ThemePalette) -> egui::Frame {
        egui::Frame::NONE
            .fill(palette.warning_bg.to_color32())
            .inner_margin(Margin::symmetric(12, 8))
            .stroke(Stroke::new(1.0_f32, palette.warning_border.to_color32()))
    }

    pub fn primary_button(label: &str, palette: &ThemePalette) -> egui::Button<'static> {
        egui::Button::new(
            egui::RichText::new(label.to_string())
                .color(palette.accent_text.to_color32())
                .strong(),
        )
        .fill(palette.accent.to_color32())
        .stroke(Stroke::new(1.0_f32, palette.accent.to_color32()))
        .corner_radius(CornerRadius::same(6))
        .min_size(egui::vec2(0.0, 30.0))
    }

    pub fn secondary_button(label: &str) -> egui::Button<'static> {
        egui::Button::new(label.to_string())
            .corner_radius(CornerRadius::same(6))
            .min_size(egui::vec2(0.0, 30.0))
    }

    pub fn tab_button(label: &str, active: bool, palette: &ThemePalette) -> egui::Button<'static> {
        if active {
            primary_button(label, palette)
        } else {
            egui::Button::new(
                egui::RichText::new(label.to_string()).color(palette.text.to_color32()),
            )
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, Color32::TRANSPARENT))
            .corner_radius(CornerRadius::same(6))
            .min_size(egui::vec2(0.0, 28.0))
        }
    }
}
