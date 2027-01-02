use gpui_kit::component::TitleBar;
#[cfg(any(target_os = "linux", test))]
use gpui_kit::point;
use gpui_kit::{
    px, size, App, Bounds, DisplayId, Pixels, Size, TitlebarOptions, Window, WindowBounds,
    WindowDecorations, WindowKind, WindowOptions,
};

use crate::theme::{MAX_UI_SCALE_FACTOR, MIN_UI_SCALE_FACTOR};

pub const WINDOW_APP_ID: &str = "rustdownload";

pub const MAIN_WINDOW_TARGET: (f32, f32) = (1120.0, 680.0);
pub const MAIN_WINDOW_MIN: (f32, f32) = (860.0, 560.0);

pub const PROGRESS_WINDOW_TARGET: (f32, f32) = (660.0, 412.0);
pub const PROGRESS_WINDOW_MIN: (f32, f32) = (560.0, 380.0);

pub const COMPLETION_WINDOW_TARGET: (f32, f32) = (520.0, 270.0);
pub const COMPLETION_WINDOW_MIN: (f32, f32) = (460.0, 240.0);

pub const MAX_WORKAREA_FRACTION: f32 = 0.85;

pub fn scaled_window_dimensions(
    target: (f32, f32),
    min_size: (f32, f32),
    ui_scale: f32,
) -> ((f32, f32), (f32, f32)) {
    let scale = if ui_scale.is_finite() {
        ui_scale.clamp(MIN_UI_SCALE_FACTOR, MAX_UI_SCALE_FACTOR)
    } else {
        1.0
    };
    let scaled_target = ((target.0 * scale).round(), (target.1 * scale).round());
    // Allow zooming below 100% to shrink the floor while keeping zoomed-in floors
    // bounded so smaller displays still clamp cleanly within 85% of the workarea.
    let min_scale = scale.min(1.0);
    let scaled_min = (
        (min_size.0 * min_scale).round(),
        (min_size.1 * min_scale).round(),
    );
    (scaled_target, scaled_min)
}

/// Computes centered window bounds within `workarea`, clamped to `<= max_fraction`
/// of the usable workarea while respecting the window's minimum size (bounded by
/// the workarea itself on tiny displays).
pub fn compute_centered_bounds(
    workarea: Bounds<Pixels>,
    target: Size<Pixels>,
    min_size: Size<Pixels>,
    max_fraction: f32,
) -> Bounds<Pixels> {
    let frac = max_fraction.clamp(0.2, 1.0);
    let max_w = (f32::from(workarea.size.width) * frac).max(1.0);
    let max_h = (f32::from(workarea.size.height) * frac).max(1.0);
    let full_w = f32::from(workarea.size.width).max(1.0);
    let full_h = f32::from(workarea.size.height).max(1.0);

    let floor_w = f32::from(min_size.width).min(full_w);
    let floor_h = f32::from(min_size.height).min(full_h);

    let width = f32::from(target.width).min(max_w).max(floor_w).min(full_w);
    let height = f32::from(target.height).min(max_h).max(floor_h).min(full_h);

    let clamped = size(px(width.round()), px(height.round()));
    let mut bounds = Bounds::centered_at(workarea.center(), clamped);

    // Keep the origin inside the workarea even on tight displays.
    if bounds.origin.x < workarea.origin.x {
        bounds.origin.x = workarea.origin.x;
    }
    if bounds.origin.y < workarea.origin.y {
        bounds.origin.y = workarea.origin.y;
    }
    bounds
}

/// Returns the non-empty intersection of two rectangles, used on X11 to clamp a
/// RandR monitor rectangle against `_NET_WORKAREA`.
#[cfg(any(target_os = "linux", test))]
pub fn intersect_bounds(a: Bounds<Pixels>, b: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let left = a.origin.x.max(b.origin.x);
    let top = a.origin.y.max(b.origin.y);
    let right = (a.origin.x + a.size.width).min(b.origin.x + b.size.width);
    let bottom = (a.origin.y + a.size.height).min(b.origin.y + b.size.height);
    if right > left && bottom > top {
        Some(Bounds::new(
            point(left, top),
            size(right - left, bottom - top),
        ))
    } else {
        None
    }
}

fn active_workarea(display_id: Option<DisplayId>, cx: &App) -> Option<Bounds<Pixels>> {
    display_id
        .and_then(|id| cx.find_display(id))
        .or_else(|| cx.primary_display())
        .map(|display| display.visible_bounds())
}

pub fn centered_window_bounds(
    display_id: Option<DisplayId>,
    target: Size<Pixels>,
    min_size: Size<Pixels>,
    cx: &App,
) -> WindowBounds {
    let bounds = match active_workarea(display_id, cx) {
        Some(workarea) => {
            compute_centered_bounds(workarea, target, min_size, MAX_WORKAREA_FRACTION)
        }
        None => Bounds::centered(display_id, target, cx),
    };
    WindowBounds::Windowed(bounds)
}

pub fn main_window_options(ui_scale: f32, cx: &App) -> WindowOptions {
    let (target_dims, min_dims) =
        scaled_window_dimensions(MAIN_WINDOW_TARGET, MAIN_WINDOW_MIN, ui_scale);
    let target = size(px(target_dims.0), px(target_dims.1));
    let min_size = size(px(min_dims.0), px(min_dims.1));
    let mut titlebar: TitlebarOptions = TitleBar::title_bar_options();
    titlebar.title = Some("rustdownload".into());
    titlebar.appears_transparent = true;

    WindowOptions {
        window_bounds: Some(centered_window_bounds(None, target, min_size, cx)),
        window_min_size: Some(min_size),
        window_decorations: Some(WindowDecorations::Client),
        titlebar: Some(titlebar),
        app_id: Some(WINDOW_APP_ID.to_string()),
        app_owns_titlebar_drag: true,
        is_resizable: true,
        is_minimizable: true,
        kind: WindowKind::Normal,
        ..Default::default()
    }
}

pub fn progress_window_options(
    title: String,
    display_id: Option<DisplayId>,
    ui_scale: f32,
    cx: &App,
) -> WindowOptions {
    let (target_dims, min_dims) =
        scaled_window_dimensions(PROGRESS_WINDOW_TARGET, PROGRESS_WINDOW_MIN, ui_scale);
    let target = size(px(target_dims.0), px(target_dims.1));
    let min_size = size(px(min_dims.0), px(min_dims.1));
    let mut titlebar: TitlebarOptions = TitleBar::title_bar_options();
    titlebar.title = Some(title.into());
    titlebar.appears_transparent = true;

    WindowOptions {
        window_bounds: Some(centered_window_bounds(display_id, target, min_size, cx)),
        window_min_size: Some(min_size),
        window_decorations: Some(WindowDecorations::Client),
        titlebar: Some(titlebar),
        app_id: Some(WINDOW_APP_ID.to_string()),
        app_owns_titlebar_drag: true,
        is_resizable: true,
        is_minimizable: true,
        kind: WindowKind::Normal,
        display_id,
        ..Default::default()
    }
}

pub fn completion_window_options(
    title: String,
    display_id: Option<DisplayId>,
    ui_scale: f32,
    cx: &App,
) -> WindowOptions {
    let (target_dims, min_dims) =
        scaled_window_dimensions(COMPLETION_WINDOW_TARGET, COMPLETION_WINDOW_MIN, ui_scale);
    let target = size(px(target_dims.0), px(target_dims.1));
    let min_size = size(px(min_dims.0), px(min_dims.1));
    let mut titlebar: TitlebarOptions = TitleBar::title_bar_options();
    titlebar.title = Some(title.into());
    titlebar.appears_transparent = true;

    WindowOptions {
        window_bounds: Some(centered_window_bounds(display_id, target, min_size, cx)),
        window_min_size: Some(min_size),
        window_decorations: Some(WindowDecorations::Client),
        titlebar: Some(titlebar),
        app_id: Some(WINDOW_APP_ID.to_string()),
        app_owns_titlebar_drag: true,
        is_resizable: true,
        is_minimizable: true,
        kind: WindowKind::Normal,
        display_id,
        ..Default::default()
    }
}

/// Works around upstream `gpui_platform_linux 0.3.0` omitting `PPosition`/`USPosition`
/// in `WM_NORMAL_HINTS`, which causes X11 window managers like `xfwm4` to discard the
/// initial centered coordinates and fall back to corner/smart placement.
///
/// No-op on Wayland, Windows, macOS, headless tests, and `GPUI_KIT_DRIVER` sessions.
pub fn center_x11_window_if_applicable(
    window: &mut Window,
    target: (f32, f32),
    min_size: (f32, f32),
    cx: &mut App,
) {
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("GPUI_KIT_DRIVER").is_some() {
            return;
        }
        let Some(x_window) = x11_window_id(window) else {
            return;
        };
        let scale = window.scale_factor().max(0.5);
        let _ = apply_x11_center(x_window, scale, target, min_size);

        // Re-apply once right after WM map/reparenting completes so xfwm4 cannot
        // override the initial position asynchronously.
        let handle = window.window_handle();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(40))
                .await;
            let _ = handle.update(cx, |_, win, _| {
                if let Some(win_id) = x11_window_id(win) {
                    let _ = apply_x11_center(win_id, win.scale_factor().max(0.5), target, min_size);
                }
            });
        })
        .detach();
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (window, target, min_size, cx);
    }
}

#[cfg(target_os = "linux")]
fn x11_window_id(window: &Window) -> Option<u32> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Xcb(h) => Some(h.window.get()),
        RawWindowHandle::Xlib(h) => u32::try_from(h.window).ok(),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn apply_x11_center(
    x_window: u32,
    scale_factor: f32,
    target: (f32, f32),
    min_size: (f32, f32),
) -> Option<()> {
    use x11rb::connection::Connection as _;
    use x11rb::properties::{WmSizeHints, WmSizeHintsSpecification};
    use x11rb::protocol::xproto::{
        AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, EventMask,
    };

    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let screen = conn.setup().roots.get(screen_num)?;
    let root = screen.root;

    let screen_bounds = Bounds::new(
        point(px(0.0), px(0.0)),
        size(
            px(f32::from(screen.width_in_pixels)),
            px(f32::from(screen.height_in_pixels)),
        ),
    );

    let net_workarea = query_x11_workarea(&conn, root);
    let monitor_bounds = query_x11_primary_monitor(&conn, root);

    let workarea = match (monitor_bounds, net_workarea) {
        (Some(mon), Some(wa)) => intersect_bounds(mon, wa).unwrap_or(mon),
        (Some(mon), None) => mon,
        (None, Some(wa)) => wa,
        (None, None) => screen_bounds,
    };

    let scaled_target = size(px(target.0 * scale_factor), px(target.1 * scale_factor));
    let scaled_min = size(px(min_size.0 * scale_factor), px(min_size.1 * scale_factor));
    let centered =
        compute_centered_bounds(workarea, scaled_target, scaled_min, MAX_WORKAREA_FRACTION);

    let x = f32::from(centered.origin.x).round() as i32;
    let y = f32::from(centered.origin.y).round() as i32;
    let w = (f32::from(centered.size.width).round() as u32).max(1);
    let h = (f32::from(centered.size.height).round() as u32).max(1);

    // Preserve GPUI's min/max hints and add ICCCM PPosition so WMs honor (x, y).
    let mut hints = WmSizeHints::get(&conn, x_window, AtomEnum::WM_NORMAL_HINTS)
        .ok()
        .and_then(|c| c.reply().ok())
        .flatten()
        .unwrap_or_default();
    hints.position = Some((WmSizeHintsSpecification::ProgramSpecified, x, y));
    let _ = hints.set_normal_hints(&conn, x_window);

    let _ = conn.configure_window(
        x_window,
        &ConfigureWindowAux::new().x(x).y(y).width(w).height(h),
    );

    // EWMH _NET_MOVERESIZE_WINDOW moves already-mapped windows cleanly under xfwm4/KWin/Mutter.
    if let Ok(atom_cookie) = conn.intern_atom(false, b"_NET_MOVERESIZE_WINDOW") {
        if let Ok(atom_reply) = atom_cookie.reply() {
            // NorthWestGravity (1) + X/Y/W/H present bits (8..11) + application source (1 << 12).
            let flags: u32 = 1 | (1 << 8) | (1 << 9) | (1 << 10) | (1 << 11) | (1 << 12);
            let msg = ClientMessageEvent::new(
                32,
                x_window,
                atom_reply.atom,
                [flags, x as u32, y as u32, w, h],
            );
            let _ = conn.send_event(
                false,
                root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                msg,
            );
        }
    }

    let _ = conn.flush();
    Some(())
}

#[cfg(target_os = "linux")]
fn query_x11_workarea(
    conn: &impl x11rb::connection::Connection,
    root: u32,
) -> Option<Bounds<Pixels>> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

    let current_desktop = conn
        .intern_atom(false, b"_NET_CURRENT_DESKTOP")
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|r| {
            conn.get_property(false, root, r.atom, AtomEnum::CARDINAL, 0, 1)
                .ok()?
                .reply()
                .ok()
        })
        .and_then(|prop| prop.value32()?.next())
        .unwrap_or(0) as usize;

    let workarea_atom = conn
        .intern_atom(false, b"_NET_WORKAREA")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let reply = conn
        .get_property(false, root, workarea_atom, AtomEnum::CARDINAL, 0, 64)
        .ok()?
        .reply()
        .ok()?;
    let values: Vec<u32> = reply.value32()?.collect();
    let offset = current_desktop.saturating_mul(4);
    let slice = values
        .get(offset..offset + 4)
        .or_else(|| values.get(0..4))?;
    let (x, y, w, h) = (slice[0], slice[1], slice[2], slice[3]);
    if w == 0 || h == 0 {
        return None;
    }
    Some(Bounds::new(
        point(px(x as f32), px(y as f32)),
        size(px(w as f32), px(h as f32)),
    ))
}

#[cfg(target_os = "linux")]
fn query_x11_primary_monitor(
    conn: &impl x11rb::connection::Connection,
    root: u32,
) -> Option<Bounds<Pixels>> {
    use x11rb::protocol::randr;
    use x11rb::protocol::xproto::ConnectionExt as _;

    let monitors = randr::get_monitors(conn, root, true)
        .ok()?
        .reply()
        .ok()?
        .monitors;
    if monitors.is_empty() {
        return None;
    }

    // Prefer the monitor under the pointer, falling back to primary then first active output.
    let ptr = conn.query_pointer(root).ok().and_then(|c| c.reply().ok());
    let chosen = ptr
        .and_then(|p| {
            monitors.iter().find(|m| {
                let x = i32::from(m.x);
                let y = i32::from(m.y);
                let w = i32::from(m.width);
                let h = i32::from(m.height);
                let px_i = i32::from(p.root_x);
                let py_i = i32::from(p.root_y);
                px_i >= x && px_i < x + w && py_i >= y && py_i < y + h
            })
        })
        .or_else(|| monitors.iter().find(|m| m.primary))
        .or_else(|| monitors.first())?;

    if chosen.width == 0 || chosen.height == 0 {
        return None;
    }
    Some(Bounds::new(
        point(px(f32::from(chosen.x)), px(f32::from(chosen.y))),
        size(px(f32::from(chosen.width)), px(f32::from(chosen.height))),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_window_centers_and_clamps_on_1080p_and_1366x768() {
        let target = size(px(MAIN_WINDOW_TARGET.0), px(MAIN_WINDOW_TARGET.1));
        let min_size = size(px(MAIN_WINDOW_MIN.0), px(MAIN_WINDOW_MIN.1));

        // 1920x1080 with 40px bottom taskbar -> workarea 1920x1040.
        let wa_1080 = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1040.0)));
        let b_1080 = compute_centered_bounds(wa_1080, target, min_size, MAX_WORKAREA_FRACTION);
        assert_eq!(b_1080.size.width, px(1120.0));
        assert_eq!(b_1080.size.height, px(680.0));
        assert_eq!(b_1080.origin.x, px(400.0));
        assert_eq!(b_1080.origin.y, px(180.0));
        assert!(b_1080.bottom() <= wa_1080.bottom());

        // 1366x768 with 38px panel -> workarea 1366x730. 85% height is 620.5px.
        let wa_768 = Bounds::new(point(px(0.0), px(0.0)), size(px(1366.0), px(730.0)));
        let b_768 = compute_centered_bounds(wa_768, target, min_size, MAX_WORKAREA_FRACTION);
        assert!(f32::from(b_768.size.width) <= 1366.0 * 0.85 + 1.0);
        assert!(f32::from(b_768.size.height) <= 730.0 * 0.85 + 1.0);
        assert!(b_768.size.width >= min_size.width);
        assert!(b_768.size.height >= min_size.height);
        assert!(b_768.origin.x > px(0.0));
        assert!(b_768.origin.y > px(0.0));
        assert!(b_768.bottom() <= wa_768.bottom());
    }

    #[test]
    fn progress_window_clamps_within_workarea_with_offset_panel() {
        let target = size(px(PROGRESS_WINDOW_TARGET.0), px(PROGRESS_WINDOW_TARGET.1));
        let min_size = size(px(PROGRESS_WINDOW_MIN.0), px(PROGRESS_WINDOW_MIN.1));

        // Top panel of 32px on 1280x720 monitor -> usable workarea starts at y=32, h=688.
        let wa = Bounds::new(point(px(0.0), px(32.0)), size(px(1280.0), px(688.0)));
        let b = compute_centered_bounds(wa, target, min_size, MAX_WORKAREA_FRACTION);
        assert_eq!(b.size.width, px(660.0));
        assert_eq!(b.size.height, px(412.0));
        assert!(b.origin.y >= wa.origin.y);
        assert!(b.bottom() <= wa.bottom());
    }

    #[test]
    fn intersect_bounds_clamps_monitor_against_workarea() {
        let mon = Bounds::new(point(px(1920.0), px(0.0)), size(px(1920.0), px(1080.0)));
        let wa = Bounds::new(point(px(0.0), px(32.0)), size(px(3840.0), px(1048.0)));
        let clipped = intersect_bounds(mon, wa).expect("overlap expected");
        assert_eq!(clipped.origin.x, px(1920.0));
        assert_eq!(clipped.origin.y, px(32.0));
        assert_eq!(clipped.size.width, px(1920.0));
        assert_eq!(clipped.size.height, px(1048.0));

        let disjoint = Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(100.0)));
        assert!(intersect_bounds(mon, disjoint).is_none());
    }

    #[test]
    fn scaled_bounds_grow_proportionally_and_clamp_to_85_percent_workarea() {
        assert_eq!(WINDOW_APP_ID, "rustdownload");

        let (t125, m125) = scaled_window_dimensions(MAIN_WINDOW_TARGET, MAIN_WINDOW_MIN, 1.25);
        assert_eq!(t125, (1400.0, 850.0));
        assert_eq!(m125, MAIN_WINDOW_MIN);

        let wa_1080 = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1040.0)));
        let b125 = compute_centered_bounds(
            wa_1080,
            size(px(t125.0), px(t125.1)),
            size(px(m125.0), px(m125.1)),
            MAX_WORKAREA_FRACTION,
        );
        assert_eq!(b125.size.width, px(1400.0));
        assert_eq!(b125.size.height, px(850.0));

        // At 140% on 1080p, 1120*1.4=1568 and 680*1.4=952 must clamp to <= 85% workarea.
        let (t140, m140) = scaled_window_dimensions(MAIN_WINDOW_TARGET, MAIN_WINDOW_MIN, 1.40);
        let b140 = compute_centered_bounds(
            wa_1080,
            size(px(t140.0), px(t140.1)),
            size(px(m140.0), px(m140.1)),
            MAX_WORKAREA_FRACTION,
        );
        assert!(f32::from(b140.size.width) <= 1920.0 * MAX_WORKAREA_FRACTION + 1.0);
        assert!(f32::from(b140.size.height) <= 1040.0 * MAX_WORKAREA_FRACTION + 1.0);
    }
}
