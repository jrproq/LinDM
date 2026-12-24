use std::io::Cursor;

pub const ICON_SIZE: u32 = 64;

const CANONICAL_ICON_PNG: &[u8] =
    include_bytes!("../../../packaging/icons/hicolor/64x64/apps/lindm.png");

pub fn generate_rgba_icon() -> Vec<u8> {
    decode_rgba_icon(CANONICAL_ICON_PNG, ICON_SIZE)
        .unwrap_or_else(|| vec![0u8; (ICON_SIZE as usize) * (ICON_SIZE as usize) * 4])
}

fn decode_rgba_icon(png_bytes: &[u8], expected_size: u32) -> Option<Vec<u8>> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut raw = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut raw).ok()?;
    if info.width != expected_size || info.height != expected_size {
        return None;
    }

    let bytes = &raw[..info.buffer_size()];
    let pixel_count = usize::try_from(info.width)
        .ok()?
        .checked_mul(usize::try_from(info.height).ok()?)?;
    match info.color_type {
        png::ColorType::Rgba => {
            if bytes.len() == pixel_count.checked_mul(4)? {
                Some(bytes.to_vec())
            } else {
                None
            }
        }
        png::ColorType::Rgb => {
            let mut rgba = Vec::with_capacity(pixel_count.checked_mul(4)?);
            for px in bytes.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            if rgba.len() == pixel_count * 4 {
                Some(rgba)
            } else {
                None
            }
        }
        _ => None,
    }
}
