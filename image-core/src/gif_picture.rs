//! The first frame of a GIF, through the `gif` crate.

use std::io::Cursor;
use std::num::NonZeroU64;

use crate::{
    Colour, DecodedPicture, PictureError, PictureLimits, broken, byte_count, check_pixels, filled,
    unless_opaque,
};

/// The logical screen's width and height, from the header.
pub(crate) fn size(bytes: &[u8]) -> Result<(u32, u32), PictureError> {
    if !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Err(broken("not a GIF file"));
    }
    let screen = bytes
        .get(6..10)
        .ok_or_else(|| broken("the GIF header is cut short"))?;
    let width = u32::from(u16::from_le_bytes([screen[0], screen[1]]));
    let height = u32::from(u16::from_le_bytes([screen[2], screen[3]]));
    if width == 0 || height == 0 {
        return Err(broken("the GIF's screen is empty"));
    }
    Ok((width, height))
}

fn gif_error(err: gif::DecodingError) -> PictureError {
    match err {
        gif::DecodingError::OutOfMemory | gif::DecodingError::MemoryLimit => PictureError::TooLarge,
        other => broken(format!("GIF: {other}")),
    }
}

/// Decodes a GIF's first frame onto its screen: pixels the frame does not
/// cover, and the frame's transparent colour, become clear (alpha 0). Later
/// frames of an animation are not read.
pub fn decode_gif(bytes: &[u8], limits: &PictureLimits) -> Result<DecodedPicture, PictureError> {
    let (width, height) = size(bytes)?;
    check_pixels(width, height, limits)?;
    // The screen: three colour bytes and one alpha byte per pixel.
    let screen = byte_count(width, height, 4)?;
    let room = limits
        .max_bytes
        .checked_sub(screen)
        .and_then(|room| NonZeroU64::new(room as u64))
        .ok_or(PictureError::TooLarge)?;

    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::Indexed);
    options.set_memory_limit(gif::MemoryLimit::Bytes(room));
    let mut decoder = options.read_info(Cursor::new(bytes)).map_err(gif_error)?;
    let (left, top, frame_width, frame_height, clear, local_palette) = {
        let frame = decoder
            .next_frame_info()
            .map_err(gif_error)?
            .ok_or_else(|| broken("the GIF has no picture"))?;
        (
            u32::from(frame.left),
            u32::from(frame.top),
            u32::from(frame.width),
            u32::from(frame.height),
            frame.transparent,
            frame.palette.clone(),
        )
    };
    check_pixels(frame_width, frame_height, limits)?;
    let frame_len = byte_count(frame_width, frame_height, 1)?;
    if frame_len as u64 > room.get() {
        return Err(PictureError::TooLarge);
    }
    let palette = match local_palette {
        Some(palette) => palette,
        None => decoder
            .global_palette()
            .ok_or_else(|| broken("the GIF has no colour table"))?
            .to_vec(),
    };
    let mut indices = filled(frame_len, 0)?;
    decoder.read_into_buffer(&mut indices).map_err(gif_error)?;

    let mut rgb = filled(screen / 4 * 3, 255)?;
    let mut alpha = filled(screen / 4, 0)?;
    let screen_width = width as usize;
    for (y, row) in indices
        .chunks_exact(frame_width.max(1) as usize)
        .enumerate()
        .take(frame_height as usize)
    {
        let screen_y = top as usize + y;
        if screen_y >= height as usize {
            break;
        }
        for (x, &index) in row.iter().enumerate() {
            let screen_x = left as usize + x;
            if screen_x >= screen_width {
                break;
            }
            if Some(index) == clear {
                continue;
            }
            let at = screen_y * screen_width + screen_x;
            let colour = palette
                .get(usize::from(index) * 3..usize::from(index) * 3 + 3)
                .ok_or_else(|| {
                    broken(format!(
                        "a GIF pixel uses colour {index}, beyond its colour table"
                    ))
                })?;
            rgb[at * 3..at * 3 + 3].copy_from_slice(colour);
            alpha[at] = 255;
        }
    }
    Ok(DecodedPicture {
        width,
        height,
        colour: Colour::Rgb8(rgb),
        alpha: unless_opaque(alpha),
    })
}
