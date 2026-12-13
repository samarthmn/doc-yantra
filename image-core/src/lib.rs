//! GIF and TIFF pictures for DocYantra's Office and PDF engines (DK-22).
//!
//! The bytes decide the type ([`sniff`]). Each decoder reads the picture's
//! size from its header first and refuses a picture over
//! [`PictureLimits::max_pixels`] before it reserves any pixel memory. It then
//! works out the memory the decode needs and refuses it over
//! [`PictureLimits::max_bytes`], so the `gif` and `tiff` crates only ever
//! allocate within that bound. Kinds outside the supported list are refused
//! with [`PictureError::Unsupported`] naming the kind, malformed bytes with
//! [`PictureError::Broken`]. Nothing here panics on bad input.
//!
//! Supported: the first frame of a GIF (transparency kept as an alpha mask)
//! and page 1 of a TIFF that is uncompressed, LZW, Deflate, PackBits, JPEG or
//! CCITT Group 4, in black and white, grey (1 to 16 bits), palette colour,
//! RGB, RGBA (straight or premultiplied) or CMYK. CMYK becomes RGB through the
//! plain formula `R = (255 - C) * (255 - K) / 255`, without colour management.

mod gif_picture;
mod tiff_picture;

use std::fmt;

pub use crate::gif_picture::decode_gif;
pub use crate::tiff_picture::decode_tiff;

/// The most pixels a picture may have in the engines (the spec's 50 million).
pub const MAX_PICTURE_PIXELS: u64 = 50_000_000;

/// A picture file type, told by the file's first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureKind {
    /// `\x89PNG\r\n\x1a\n`.
    Png,
    /// `FF D8 FF`.
    Jpeg,
    /// `GIF87a` or `GIF89a`.
    Gif,
    /// `II*\0` or `MM\0*`, and BigTIFF's `II+\0` or `MM\0+`.
    Tiff,
    /// `RIFF....WEBP`.
    WebP,
}

/// Bounds a decode stays within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureLimits {
    /// The most pixels (width times height) a picture may have.
    pub max_pixels: u64,
    /// The most bytes the decode may reserve: the buffers it decodes into
    /// and the picture it returns.
    pub max_bytes: usize,
}

/// Decoded samples, 8 bits each, row by row from the top, without padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Colour {
    /// One grey sample per pixel: black and white, and grey of any depth.
    Gray8(Vec<u8>),
    /// Red, green and blue per pixel: palette, RGB, CMYK and YCbCr pictures.
    Rgb8(Vec<u8>),
}

/// A decoded picture: the first frame of a GIF, page 1 of a TIFF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPicture {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The colour samples.
    pub colour: Colour,
    /// One alpha sample per pixel (0 clear, 255 opaque; colours are not
    /// premultiplied), present when any pixel is less than opaque.
    pub alpha: Option<Vec<u8>>,
}

/// Why a picture was not decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PictureError {
    /// A kind outside the supported list; the text names it.
    Unsupported(String),
    /// The bytes are not a well-formed picture; the text says what is wrong.
    Broken(String),
    /// The header declares more pixels than [`PictureLimits::max_pixels`].
    TooManyPixels {
        /// Declared width in pixels.
        width: u32,
        /// Declared height in pixels.
        height: u32,
    },
    /// Decoding would reserve more than [`PictureLimits::max_bytes`].
    TooLarge,
}

impl fmt::Display for PictureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PictureError::Unsupported(kind) => write!(f, "unsupported picture: {kind}"),
            PictureError::Broken(why) => write!(f, "broken picture: {why}"),
            PictureError::TooManyPixels { width, height } => {
                write!(
                    f,
                    "the picture is {width} x {height} pixels, more than allowed"
                )
            }
            PictureError::TooLarge => {
                write!(f, "decoding the picture needs more memory than allowed")
            }
        }
    }
}

impl std::error::Error for PictureError {}

/// The picture type the bytes start with, whatever the file is called or
/// declared as.
pub fn sniff(bytes: &[u8]) -> Option<PictureKind> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(PictureKind::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(PictureKind::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(PictureKind::Gif)
    } else if [b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"]
        .iter()
        .any(|magic| bytes.starts_with(*magic))
    {
        Some(PictureKind::Tiff)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some(PictureKind::WebP)
    } else {
        None
    }
}

/// The width and height a GIF or TIFF header declares, read without
/// decoding any pixels (the GIF's screen, the TIFF's page 1).
pub fn picture_size(bytes: &[u8]) -> Result<(u32, u32), PictureError> {
    match sniff(bytes) {
        Some(PictureKind::Gif) => gif_picture::size(bytes),
        Some(PictureKind::Tiff) => tiff_picture::size(bytes),
        Some(kind) => Err(PictureError::Unsupported(format!(
            "picture_size reads GIF and TIFF headers, not {kind:?}"
        ))),
        None => Err(broken("not a GIF or TIFF file")),
    }
}

pub(crate) fn broken(why: impl Into<String>) -> PictureError {
    PictureError::Broken(why.into())
}

pub(crate) fn unsupported(kind: impl Into<String>) -> PictureError {
    PictureError::Unsupported(kind.into())
}

/// Refuses a picture with more pixels than the limits allow.
pub(crate) fn check_pixels(
    width: u32,
    height: u32,
    limits: &PictureLimits,
) -> Result<(), PictureError> {
    if u64::from(width) * u64::from(height) > limits.max_pixels {
        Err(PictureError::TooManyPixels { width, height })
    } else {
        Ok(())
    }
}

/// `width * height * per_pixel` bytes, or `TooLarge` when that does not fit
/// in memory at all.
pub(crate) fn byte_count(width: u32, height: u32, per_pixel: usize) -> Result<usize, PictureError> {
    usize::try_from(u64::from(width) * u64::from(height))
        .ok()
        .and_then(|pixels| pixels.checked_mul(per_pixel))
        .ok_or(PictureError::TooLarge)
}

/// A buffer of `len` bytes set to `value`; `TooLarge` if it cannot be had.
pub(crate) fn filled(len: usize, value: u8) -> Result<Vec<u8>, PictureError> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(len)
        .map_err(|_| PictureError::TooLarge)?;
    buffer.resize(len, value);
    Ok(buffer)
}

/// The alpha mask, or `None` when every pixel is opaque.
pub(crate) fn unless_opaque(alpha: Vec<u8>) -> Option<Vec<u8>> {
    alpha.iter().any(|&a| a != 255).then_some(alpha)
}
