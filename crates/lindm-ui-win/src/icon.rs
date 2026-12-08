pub const ICON_SIZE: u32 = 32;

pub fn generate_rgba_icon() -> Vec<u8> {
    let size = ICON_SIZE as usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let inside_badge = is_inside_rounded_box(x, y, size, 6);
            if !inside_badge {
                continue;
            }
            let is_shaft = (13..=18).contains(&x) && (6..=17).contains(&y);
            let is_head = (15..=22).contains(&y)
                && ((x as isize - 15).unsigned_abs() <= (22 - y)
                    || (x as isize - 16).unsigned_abs() <= (22 - y));
            let is_bar = (7..=24).contains(&x) && (24..=26).contains(&y);
            let pixel = if is_shaft || is_head || is_bar {
                [255u8, 255, 255, 255]
            } else {
                [13u8, 110, 110, 255]
            };
            let idx = (y * size + x) * 4;
            rgba[idx..idx + 4].copy_from_slice(&pixel);
        }
    }
    rgba
}

fn is_inside_rounded_box(x: usize, y: usize, size: usize, radius: usize) -> bool {
    let min = radius;
    let max = size.saturating_sub(radius + 1);
    let dx = if x < min {
        min - x
    } else {
        x.saturating_sub(max)
    };
    let dy = if y < min {
        min - y
    } else {
        y.saturating_sub(max)
    };
    dx * dx + dy * dy <= radius * radius
}
