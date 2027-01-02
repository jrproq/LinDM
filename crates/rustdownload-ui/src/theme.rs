use std::sync::{Arc, LazyLock};

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeColor, ThemeMode, ThemeTokens};
use gpui_kit::{px, rgb, App, FontFeatures, Hsla, Pixels, SharedString, WindowAppearance};
use rustdownload_client::UiTheme;
use rustdownload_core::{clamp_ui_scale_percent, UI_SCALE_AUTO};

pub const APP_FONT_FAMILY: &str = "Inter";
pub const BASE_FONT_SIZE_PX: f32 = 14.0;
pub const MIN_UI_SCALE_FACTOR: f32 = 0.90;
pub const MAX_UI_SCALE_FACTOR: f32 = 1.40;

// Midnight-slate + amber dark palette derived from rustdownload.png.
pub const DARK_BG: u32 = 0x0B101B;
pub const DARK_CHROME: u32 = 0x0F1624;
pub const DARK_SURFACE: u32 = 0x151E30;
pub const DARK_HOVER: u32 = 0x1C273D;
pub const DARK_ACTIVE: u32 = 0x24324D;
pub const DARK_BORDER: u32 = 0x222F46;
pub const DARK_FG: u32 = 0xF1F5F9;
pub const DARK_MUTED_FG: u32 = 0x8FA3BF;
pub const DARK_ICON_MUTED: u32 = 0x566A8A;
pub const DARK_ACCENT: u32 = 0xFB9815;
pub const DARK_ACCENT_HOVER: u32 = 0xFFA733;
pub const DARK_ACCENT_ACTIVE: u32 = 0xE0860F;
pub const DARK_ACCENT_FG: u32 = 0x080D18;
pub const DARK_SUCCESS: u32 = 0x34D399;
pub const DARK_WARNING: u32 = 0xFBBF24;
pub const DARK_DANGER: u32 = 0xF87171;
pub const DARK_DANGER_HOVER: u32 = 0xEF4444;
pub const DARK_DANGER_FG: u32 = 0x080D18;

// Cool slate + deep amber light palette derived from rustdownload.png.
pub const LIGHT_BG: u32 = 0xF6F8FB;
pub const LIGHT_CHROME: u32 = 0xEEF2F7;
pub const LIGHT_SURFACE: u32 = 0xFDFDFD;
pub const LIGHT_HOVER: u32 = 0xF1F5FA;
pub const LIGHT_ACTIVE: u32 = 0xE4ECF5;
pub const LIGHT_TRACK: u32 = 0xE3EAF3;
pub const LIGHT_BORDER: u32 = 0xD5DDE8;
pub const LIGHT_FG: u32 = 0x0C1B3D;
pub const LIGHT_MUTED_FG: u32 = 0x4B5E7B;
pub const LIGHT_ACCENT: u32 = 0xB45309;
pub const LIGHT_ACCENT_HOVER: u32 = 0x9A4506;
pub const LIGHT_ACCENT_ACTIVE: u32 = 0x7C3705;
pub const LIGHT_ACCENT_FG: u32 = 0xFDFDFD;
pub const LIGHT_SUCCESS: u32 = 0x15803D;
pub const LIGHT_WARNING: u32 = 0x9A4506;
pub const LIGHT_DANGER: u32 = 0xB91C1C;
pub const LIGHT_DANGER_HOVER: u32 = 0x991B1B;
pub const LIGHT_DANGER_FG: u32 = 0xFDFDFD;

static TABULAR_NUMS: LazyLock<FontFeatures> =
    LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".to_string(), 1)])));

pub fn tabular_nums() -> FontFeatures {
    TABULAR_NUMS.clone()
}

/// Subtle accent-tinted surface highlight for active navigation rows in the
/// sidebar and settings rail.
pub fn active_nav_bg(cx: &App) -> Hsla {
    let alpha = if cx.theme().mode.is_dark() {
        0.14
    } else {
        0.11
    };
    cx.theme().primary.opacity(alpha)
}

/// Muted icon color token aligned with the rustdownload slate ramp.
pub fn muted_icon_color(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        hex(DARK_ICON_MUTED)
    } else {
        cx.theme().muted_foreground
    }
}

fn hex(code: u32) -> Hsla {
    rgb(code).into()
}

fn hex_alpha(code: u32, alpha: f32) -> Hsla {
    let mut color: Hsla = rgb(code).into();
    color.a = alpha;
    color
}

pub fn build_dark_colors() -> ThemeColor {
    let mut c = *ThemeColor::dark();
    c.background = hex(DARK_BG);
    c.foreground = hex(DARK_FG);
    c.border = hex(DARK_BORDER);
    c.input = hex(DARK_BORDER);
    c.caret = hex(DARK_ACCENT);
    c.ring = hex(DARK_ACCENT);
    c.selection = hex_alpha(DARK_ACCENT, 0.28);

    c.title_bar = hex(DARK_CHROME);
    c.title_bar_border = hex(DARK_BORDER);
    c.status_bar = hex(DARK_CHROME);
    c.status_bar_border = hex(DARK_BORDER);

    c.sidebar = hex(DARK_CHROME);
    c.sidebar_foreground = hex(DARK_FG);
    c.sidebar_border = hex(DARK_BORDER);
    c.sidebar_accent = hex(DARK_HOVER);
    c.sidebar_accent_foreground = hex(DARK_FG);
    c.sidebar_primary = hex(DARK_ACCENT);
    c.sidebar_primary_foreground = hex(DARK_ACCENT_FG);

    c.list = hex(DARK_SURFACE);
    c.list_even = hex(DARK_SURFACE);
    c.list_head = hex(DARK_CHROME);
    c.list_hover = hex(DARK_HOVER);
    c.list_active = hex(DARK_ACTIVE);
    c.list_active_border = hex(DARK_ACCENT);

    c.group_box = hex(DARK_SURFACE);
    c.group_box_foreground = hex(DARK_FG);
    c.popover = hex(DARK_SURFACE);
    c.popover_foreground = hex(DARK_FG);

    c.muted = hex(DARK_HOVER);
    c.muted_foreground = hex(DARK_MUTED_FG);
    c.accent = hex(DARK_HOVER);
    c.accent_foreground = hex(DARK_FG);

    c.primary = hex(DARK_ACCENT);
    c.primary_hover = hex(DARK_ACCENT_HOVER);
    c.primary_active = hex(DARK_ACCENT_ACTIVE);
    c.primary_foreground = hex(DARK_ACCENT_FG);

    c.button = hex(DARK_SURFACE);
    c.button_hover = hex(DARK_HOVER);
    c.button_active = hex(DARK_ACTIVE);
    c.button_foreground = hex(DARK_FG);

    c.button_primary = hex(DARK_ACCENT);
    c.button_primary_hover = hex(DARK_ACCENT_HOVER);
    c.button_primary_active = hex(DARK_ACCENT_ACTIVE);
    c.button_primary_foreground = hex(DARK_ACCENT_FG);

    c.secondary = hex(DARK_SURFACE);
    c.secondary_hover = hex(DARK_HOVER);
    c.secondary_active = hex(DARK_ACTIVE);
    c.secondary_foreground = hex(DARK_FG);

    c.button_secondary = hex(DARK_SURFACE);
    c.button_secondary_hover = hex(DARK_HOVER);
    c.button_secondary_active = hex(DARK_ACTIVE);
    c.button_secondary_foreground = hex(DARK_FG);

    c.progress_bar = hex(DARK_ACCENT);
    c.success = hex(DARK_SUCCESS);
    c.success_foreground = hex(DARK_ACCENT_FG);
    c.warning = hex(DARK_WARNING);
    c.warning_foreground = hex(DARK_ACCENT_FG);

    c.danger = hex(DARK_DANGER);
    c.danger_hover = hex(DARK_DANGER_HOVER);
    c.danger_active = hex(DARK_DANGER_HOVER);
    c.danger_foreground = hex(DARK_DANGER_FG);
    c.button_danger = hex(DARK_DANGER);
    c.button_danger_hover = hex(DARK_DANGER_HOVER);
    c.button_danger_active = hex(DARK_DANGER_HOVER);
    c.button_danger_foreground = hex(DARK_DANGER_FG);

    c.scrollbar = hex_alpha(DARK_BG, 0.0);
    c.scrollbar_thumb = hex_alpha(DARK_ICON_MUTED, 0.45);
    c.scrollbar_thumb_hover = hex_alpha(DARK_MUTED_FG, 0.6);
    c.overlay = hex_alpha(0x02_06_19, 0.68);
    c.window_border = hex(DARK_BORDER);
    c
}

pub fn build_light_colors() -> ThemeColor {
    let mut c = *ThemeColor::light();
    c.background = hex(LIGHT_BG);
    c.foreground = hex(LIGHT_FG);
    c.border = hex(LIGHT_BORDER);
    c.input = hex(LIGHT_BORDER);
    c.caret = hex(LIGHT_ACCENT);
    c.ring = hex(LIGHT_ACCENT);
    c.selection = hex_alpha(LIGHT_ACCENT, 0.20);

    c.title_bar = hex(LIGHT_CHROME);
    c.title_bar_border = hex(LIGHT_BORDER);
    c.status_bar = hex(LIGHT_CHROME);
    c.status_bar_border = hex(LIGHT_BORDER);

    c.sidebar = hex(LIGHT_CHROME);
    c.sidebar_foreground = hex(LIGHT_FG);
    c.sidebar_border = hex(LIGHT_BORDER);
    c.sidebar_accent = hex(LIGHT_HOVER);
    c.sidebar_accent_foreground = hex(LIGHT_FG);
    c.sidebar_primary = hex(LIGHT_ACCENT);
    c.sidebar_primary_foreground = hex(LIGHT_ACCENT_FG);

    c.list = hex(LIGHT_SURFACE);
    c.list_even = hex(LIGHT_SURFACE);
    c.list_head = hex(LIGHT_CHROME);
    c.list_hover = hex(LIGHT_HOVER);
    c.list_active = hex(LIGHT_ACTIVE);
    c.list_active_border = hex(LIGHT_ACCENT);

    c.group_box = hex(LIGHT_SURFACE);
    c.group_box_foreground = hex(LIGHT_FG);
    c.popover = hex(LIGHT_SURFACE);
    c.popover_foreground = hex(LIGHT_FG);

    c.muted = hex(LIGHT_TRACK);
    c.muted_foreground = hex(LIGHT_MUTED_FG);
    c.accent = hex(LIGHT_HOVER);
    c.accent_foreground = hex(LIGHT_FG);

    c.primary = hex(LIGHT_ACCENT);
    c.primary_hover = hex(LIGHT_ACCENT_HOVER);
    c.primary_active = hex(LIGHT_ACCENT_ACTIVE);
    c.primary_foreground = hex(LIGHT_ACCENT_FG);

    c.button = hex(LIGHT_SURFACE);
    c.button_hover = hex(LIGHT_HOVER);
    c.button_active = hex(LIGHT_ACTIVE);
    c.button_foreground = hex(LIGHT_FG);

    c.button_primary = hex(LIGHT_ACCENT);
    c.button_primary_hover = hex(LIGHT_ACCENT_HOVER);
    c.button_primary_active = hex(LIGHT_ACCENT_ACTIVE);
    c.button_primary_foreground = hex(LIGHT_ACCENT_FG);

    c.secondary = hex(LIGHT_SURFACE);
    c.secondary_hover = hex(LIGHT_HOVER);
    c.secondary_active = hex(LIGHT_ACTIVE);
    c.secondary_foreground = hex(LIGHT_FG);

    c.button_secondary = hex(LIGHT_SURFACE);
    c.button_secondary_hover = hex(LIGHT_HOVER);
    c.button_secondary_active = hex(LIGHT_ACTIVE);
    c.button_secondary_foreground = hex(LIGHT_FG);

    c.progress_bar = hex(LIGHT_ACCENT);
    c.success = hex(LIGHT_SUCCESS);
    c.success_foreground = hex(LIGHT_ACCENT_FG);
    c.warning = hex(LIGHT_WARNING);
    c.warning_foreground = hex(LIGHT_ACCENT_FG);

    c.danger = hex(LIGHT_DANGER);
    c.danger_hover = hex(LIGHT_DANGER_HOVER);
    c.danger_active = hex(LIGHT_DANGER_HOVER);
    c.danger_foreground = hex(LIGHT_DANGER_FG);
    c.button_danger = hex(LIGHT_DANGER);
    c.button_danger_hover = hex(LIGHT_DANGER_HOVER);
    c.button_danger_active = hex(LIGHT_DANGER_HOVER);
    c.button_danger_foreground = hex(LIGHT_DANGER_FG);

    c.scrollbar = hex_alpha(LIGHT_BG, 0.0);
    c.scrollbar_thumb = hex_alpha(LIGHT_MUTED_FG, 0.30);
    c.scrollbar_thumb_hover = hex_alpha(LIGHT_MUTED_FG, 0.50);
    c.overlay = hex_alpha(0x0C_1B_3D, 0.38);
    c.window_border = hex(LIGHT_BORDER);
    c
}

pub fn resolve_theme_mode_with_override(
    pref: UiTheme,
    appearance: WindowAppearance,
    system_override: Option<ThemeMode>,
) -> ThemeMode {
    match pref {
        UiTheme::Dark => ThemeMode::Dark,
        UiTheme::Light => ThemeMode::Light,
        UiTheme::System => system_override.unwrap_or(match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeMode::Light,
        }),
    }
}

pub fn scaled_rem_size(scale_factor: f32) -> Pixels {
    let clamped = if scale_factor.is_finite() {
        scale_factor.clamp(MIN_UI_SCALE_FACTOR, MAX_UI_SCALE_FACTOR)
    } else {
        1.0
    };
    px(BASE_FONT_SIZE_PX * clamped)
}

pub fn effective_ui_scale(ui_scale_percent: u16, auto_scale: f32) -> f32 {
    let raw = if ui_scale_percent == UI_SCALE_AUTO {
        auto_scale
    } else {
        f32::from(clamp_ui_scale_percent(ui_scale_percent)) / 100.0
    };
    if raw.is_finite() {
        raw.clamp(MIN_UI_SCALE_FACTOR, MAX_UI_SCALE_FACTOR)
    } else {
        1.0
    }
}

pub fn effective_ui_scale_percent(ui_scale_percent: u16, auto_scale: f32) -> u16 {
    (effective_ui_scale(ui_scale_percent, auto_scale) * 100.0).round() as u16
}

#[cfg(any(target_os = "linux", test))]
fn is_wayland_session(wayland_display: Option<&str>, xdg_session_type: Option<&str>) -> bool {
    if wayland_display.is_some_and(|v| !v.trim().is_empty()) {
        return true;
    }
    xdg_session_type
        .map(str::trim)
        .is_some_and(|v| v.eq_ignore_ascii_case("wayland"))
}

#[cfg(any(target_os = "linux", test))]
fn parse_scale_factor(raw: &str) -> Option<f32> {
    let parsed = raw.trim().parse::<f32>().ok()?;
    if !parsed.is_finite() || parsed <= 0.0 {
        return None;
    }
    Some(parsed.clamp(MIN_UI_SCALE_FACTOR, MAX_UI_SCALE_FACTOR))
}

#[cfg(any(target_os = "linux", test))]
fn parse_gnome_color_scheme(raw: &str) -> Option<ThemeMode> {
    let cleaned = raw.trim().trim_matches(['\'', '"']).to_ascii_lowercase();
    match cleaned.as_str() {
        "prefer-dark" => Some(ThemeMode::Dark),
        "prefer-light" => Some(ThemeMode::Light),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_gtk_theme_mode(raw: &str) -> Option<ThemeMode> {
    let cleaned = raw.trim().trim_matches(['\'', '"']);
    if cleaned.is_empty() {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower.contains("dark") {
        Some(ThemeMode::Dark)
    } else {
        Some(ThemeMode::Light)
    }
}

#[cfg(target_os = "linux")]
fn run_command_with_timeout(program: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut output = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = stdout.read_to_string(&mut output);
                }
                return Some(output);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn read_gnome_text_scaling_factor() -> Option<f32> {
    let output = run_command_with_timeout(
        "gsettings",
        &["get", "org.gnome.desktop.interface", "text-scaling-factor"],
        250,
    )?;
    parse_scale_factor(&output)
}

/// Detects the OS dark/light preference on Linux desktops (GNOME/Zorin `color-scheme`
/// and `gtk-theme`, with Xfce `xfconf-query` fallback) before the first window opens.
/// Returns `None` on Windows/macOS where GPUI reads native `WindowAppearance` directly.
pub fn detect_startup_system_theme_mode() -> Option<ThemeMode> {
    #[cfg(target_os = "linux")]
    {
        if cfg!(test) || std::env::var_os("GPUI_KIT_DRIVER").is_some() {
            return None;
        }
        if let Some(raw) = run_command_with_timeout(
            "gsettings",
            &["get", "org.gnome.desktop.interface", "color-scheme"],
            150,
        ) {
            if let Some(mode) = parse_gnome_color_scheme(&raw) {
                return Some(mode);
            }
        }
        if let Some(raw) = run_command_with_timeout(
            "gsettings",
            &["get", "org.gnome.desktop.interface", "gtk-theme"],
            150,
        ) {
            if let Some(mode) = parse_gtk_theme_mode(&raw) {
                return Some(mode);
            }
        }
        if let Some(raw) = run_command_with_timeout(
            "xfconf-query",
            &["-c", "xsettings", "-p", "/Net/ThemeName"],
            150,
        ) {
            if let Some(mode) = parse_gtk_theme_mode(&raw) {
                return Some(mode);
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Detects the startup auto UI scale factor on Linux Wayland/GNOME without
/// double-scaling X11 `Xft.dpi`. Falls back safely to `1.0`.
pub fn detect_startup_auto_ui_scale() -> f32 {
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("GPUI_KIT_DRIVER").is_some() {
            return 1.0;
        }
        let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
        let xdg_session_type = std::env::var("XDG_SESSION_TYPE").ok();
        if !is_wayland_session(wayland_display.as_deref(), xdg_session_type.as_deref()) {
            return 1.0;
        }
        if let Ok(raw) = std::env::var("GDK_DPI_SCALE") {
            if let Some(scale) = parse_scale_factor(&raw) {
                return scale;
            }
        }
        read_gnome_text_scaling_factor().unwrap_or(1.0)
    }
    #[cfg(not(target_os = "linux"))]
    {
        1.0
    }
}

/// Updates the GPUI Kit `Theme` base font size so `Component Root`'s `prepare`
/// hook keeps `window.set_rem_size(cx.theme().font_size)` synchronized across windows.
pub fn apply_ui_scale_to_theme(scale_factor: f32, cx: &mut App) {
    let rem_size = scaled_rem_size(scale_factor);
    Theme::update(cx, |theme| {
        theme.font_size = rem_size;
    });
}

/// Apply rustdownload's semantic palette and bundled Inter typography through `Theme::update`.
pub fn apply_rustdownload_theme(mode: ThemeMode, scale_factor: f32, cx: &mut App) {
    Theme::change(mode, None, cx);
    let colors = if mode.is_dark() {
        build_dark_colors()
    } else {
        build_light_colors()
    };
    let tokens = ThemeTokens::from(&colors);
    let rem_size = scaled_rem_size(scale_factor);
    Theme::update(cx, |theme| {
        theme.colors = colors;
        theme.tokens = tokens;
        theme.font_family = SharedString::new_static(APP_FONT_FAMILY);
        theme.font_size = rem_size;
        theme.radius = px(6.0);
        theme.radius_lg = px(10.0);
        theme.shadow = false;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(hex_rgb: u32) -> f64 {
        let to_linear = |channel: u8| -> f64 {
            let s = f64::from(channel) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        let r = to_linear(((hex_rgb >> 16) & 0xFF) as u8);
        let g = to_linear(((hex_rgb >> 8) & 0xFF) as u8);
        let b = to_linear((hex_rgb & 0xFF) as u8);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    fn contrast_ratio(a: u32, b: u32) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn dark_and_light_palettes_meet_wcag_aa_text_contrast() {
        // Primary text on canvas and elevated surfaces >= 7.0 (AAA).
        assert!(contrast_ratio(DARK_FG, DARK_BG) >= 7.0);
        assert!(contrast_ratio(DARK_FG, DARK_SURFACE) >= 7.0);
        assert!(contrast_ratio(LIGHT_FG, LIGHT_BG) >= 7.0);
        assert!(contrast_ratio(LIGHT_FG, LIGHT_SURFACE) >= 7.0);

        // Muted secondary text on surfaces >= 4.5 (AA).
        assert!(contrast_ratio(DARK_MUTED_FG, DARK_BG) >= 4.5);
        assert!(contrast_ratio(DARK_MUTED_FG, DARK_SURFACE) >= 4.5);
        assert!(contrast_ratio(LIGHT_MUTED_FG, LIGHT_BG) >= 4.5);
        assert!(contrast_ratio(LIGHT_MUTED_FG, LIGHT_SURFACE) >= 4.5);

        // Dark primary CTA exceeds 8:1; light primary CTA passes WCAG AA (>= 4.5:1).
        assert!(contrast_ratio(DARK_ACCENT_FG, DARK_ACCENT) >= 8.0);
        assert!(contrast_ratio(LIGHT_ACCENT_FG, LIGHT_ACCENT) >= 4.5);

        // Status indicators on primary surfaces >= 4.5 (AA).
        assert!(contrast_ratio(DARK_SUCCESS, DARK_SURFACE) >= 4.5);
        assert!(contrast_ratio(DARK_DANGER, DARK_SURFACE) >= 4.5);
        assert!(contrast_ratio(LIGHT_SUCCESS, LIGHT_SURFACE) >= 4.5);
        assert!(contrast_ratio(LIGHT_DANGER, LIGHT_SURFACE) >= 4.5);
    }

    #[test]
    fn wayland_detection_and_scale_parsing_clamp_safely() {
        assert!(is_wayland_session(Some("wayland-0"), None));
        assert!(is_wayland_session(None, Some("wayland")));
        assert!(is_wayland_session(Some(" "), Some("Wayland")));
        assert!(!is_wayland_session(None, Some("x11")));
        assert!(!is_wayland_session(Some(""), Some("x11")));
        assert!(!is_wayland_session(None, None));

        assert_eq!(parse_scale_factor("1.25\n"), Some(1.25));
        assert_eq!(parse_scale_factor("0.5"), Some(MIN_UI_SCALE_FACTOR));
        assert_eq!(parse_scale_factor("0.85"), Some(0.90));
        assert_eq!(parse_scale_factor("1.50"), Some(1.40));
        assert_eq!(parse_scale_factor("2.5"), Some(MAX_UI_SCALE_FACTOR));
        assert_eq!(parse_scale_factor("0"), None);
        assert_eq!(parse_scale_factor("-1.0"), None);
        assert_eq!(parse_scale_factor("NaN"), None);
        assert_eq!(parse_scale_factor("bogus"), None);

        assert!((effective_ui_scale(0, 1.25) - 1.25).abs() < 1e-6);
        assert!((effective_ui_scale(110, 1.25) - 1.10).abs() < 1e-6);
        assert!((effective_ui_scale(85, 1.0) - 0.90).abs() < 1e-6);
        assert!((effective_ui_scale(150, 1.0) - 1.40).abs() < 1e-6);
        assert_eq!(effective_ui_scale_percent(0, 1.25), 125);
        assert_eq!(effective_ui_scale_percent(90, 1.25), 90);
        assert_eq!(scaled_rem_size(1.0), px(BASE_FONT_SIZE_PX));
        assert_eq!(scaled_rem_size(1.25), px(BASE_FONT_SIZE_PX * 1.25));
        assert_eq!(scaled_rem_size(f32::NAN), px(BASE_FONT_SIZE_PX));
    }

    #[test]
    fn linux_system_theme_parsers_handle_gnome_zorin_and_xfce() {
        assert_eq!(
            parse_gnome_color_scheme("'prefer-dark'\n"),
            Some(ThemeMode::Dark)
        );
        assert_eq!(
            parse_gnome_color_scheme("'prefer-light'\n"),
            Some(ThemeMode::Light)
        );
        assert_eq!(parse_gnome_color_scheme("'default'\n"), None);
        assert_eq!(parse_gnome_color_scheme(""), None);

        assert_eq!(
            parse_gtk_theme_mode("'ZorinBlue-Dark'\n"),
            Some(ThemeMode::Dark)
        );
        assert_eq!(parse_gtk_theme_mode("Adwaita-dark"), Some(ThemeMode::Dark));
        assert_eq!(
            parse_gtk_theme_mode("'ZorinBlue-Light'\n"),
            Some(ThemeMode::Light)
        );
        assert_eq!(parse_gtk_theme_mode("Greybird"), Some(ThemeMode::Light));
        assert_eq!(parse_gtk_theme_mode("  ''  "), None);

        assert_eq!(
            resolve_theme_mode_with_override(
                UiTheme::System,
                WindowAppearance::Light,
                Some(ThemeMode::Dark)
            ),
            ThemeMode::Dark
        );
        assert_eq!(
            resolve_theme_mode_with_override(
                UiTheme::Light,
                WindowAppearance::Dark,
                Some(ThemeMode::Dark)
            ),
            ThemeMode::Light
        );
    }
}
