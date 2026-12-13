//! Page 1 of a TIFF, through the `tiff` crate after checks of our own.
//!
//! The first directory is read and checked here before the crate sees the
//! file: the page's size against the pixel limit, its kind against the
//! supported list, every tag value, strip and JPEG frame against the file
//! (each tag's value count against what the page can use, before any memory
//! is reserved for the values), and the memory the decode needs against the
//! byte limit. The crate then decodes the strips into a buffer reserved here,
//! which is converted in place to 8-bit grey or RGB where it can be.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::Cursor;

use tiff::ColorType;
use tiff::decoder::{Decoder, Limits};

use crate::{
    Colour, DecodedPicture, PictureError, PictureLimits, broken, byte_count, check_pixels, filled,
    unless_opaque, unsupported,
};

const WIDTH: u16 = 256;
const HEIGHT: u16 = 257;
const BITS_PER_SAMPLE: u16 = 258;
const COMPRESSION: u16 = 259;
const PHOTOMETRIC: u16 = 262;
const FILL_ORDER: u16 = 266;
const STRIP_OFFSETS: u16 = 273;
const SAMPLES_PER_PIXEL: u16 = 277;
const ROWS_PER_STRIP: u16 = 278;
const STRIP_BYTE_COUNTS: u16 = 279;
const PLANAR_CONFIGURATION: u16 = 284;
const PREDICTOR: u16 = 317;
const COLOR_MAP: u16 = 320;
const TILE_TAGS: [u16; 4] = [322, 323, 324, 325];
const INK_SET: u16 = 332;
const NUMBER_OF_INKS: u16 = 334;
const EXTRA_SAMPLES: u16 = 338;
const SAMPLE_FORMAT: u16 = 339;
const JPEG_TABLES: u16 = 347;

const NONE: u64 = 1;
const GROUP4: u64 = 4;
const LZW: u64 = 5;
const JPEG: u64 = 7;
const DEFLATE: u64 = 8;
const PACKBITS: u64 = 32773;
const OLD_DEFLATE: u64 = 32946;

/// The most samples per pixel of any supported page, and so the most values
/// a per-sample tag (bits per sample, sample format, extra samples) can hold.
const MAX_SAMPLES_PER_PIXEL: usize = 5;
/// Red, green and blue values for every index of up to 16 bits.
const MAX_COLOUR_MAP: usize = 3 << 16;

// ---------------------------------------------------------------- the directory

/// One entry of the first directory; its value lies inside the file.
struct Entry {
    tag: u16,
    kind: u16,
    count: usize,
    /// Where the entry's 12 bytes start.
    position: usize,
    /// Where its value starts (inside the entry when it fits in 4 bytes).
    value: usize,
}

/// The first image directory of a classic TIFF.
struct Directory<'a> {
    bytes: &'a [u8],
    big_endian: bool,
    entries: Vec<Entry>,
}

impl<'a> Directory<'a> {
    fn read(bytes: &'a [u8]) -> Result<Self, PictureError> {
        let big_endian = match bytes.get(..2) {
            Some(b"II") => false,
            Some(b"MM") => true,
            _ => return Err(broken("not a TIFF file")),
        };
        let mut directory = Directory {
            bytes,
            big_endian,
            entries: Vec::new(),
        };
        match directory.u16_at(2) {
            Some(42) => {}
            Some(43) => return Err(unsupported("BigTIFF")),
            _ => return Err(broken("not a TIFF file")),
        }
        let start = directory
            .u32_at(4)
            .ok_or_else(|| broken("the TIFF header is cut short"))? as usize;
        let count = usize::from(
            directory
                .u16_at(start)
                .ok_or_else(|| broken("the TIFF's first directory lies outside the file"))?,
        );
        if count == 0 {
            return Err(broken("the TIFF's first directory is empty"));
        }
        if start + 2 + 12 * count > bytes.len() {
            return Err(broken("the TIFF's first directory is cut short"));
        }
        let mut seen = BTreeSet::new();
        for i in 0..count {
            let position = start + 2 + 12 * i;
            let tag = directory.u16_at(position).unwrap_or_default();
            let kind = directory.u16_at(position + 2).unwrap_or_default();
            let values = directory.u32_at(position + 4).unwrap_or_default();
            if !seen.insert(tag) {
                return Err(broken(format!("TIFF tag {tag} appears twice")));
            }
            let size: u64 = match kind {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                // Readers skip value types they do not know.
                _ => continue,
            };
            let len = u64::from(values) * size;
            let value = if len <= 4 {
                position + 8
            } else {
                let offset = u64::from(directory.u32_at(position + 8).unwrap_or_default());
                if offset + len > bytes.len() as u64 {
                    return Err(broken(format!("TIFF tag {tag} points outside the file")));
                }
                offset as usize
            };
            directory.entries.push(Entry {
                tag,
                kind,
                count: values as usize,
                position,
                value,
            });
        }
        Ok(directory)
    }

    fn u16_at(&self, at: usize) -> Option<u16> {
        let b = self.bytes.get(at..at.checked_add(2)?)?;
        Some(if self.big_endian {
            u16::from_be_bytes([b[0], b[1]])
        } else {
            u16::from_le_bytes([b[0], b[1]])
        })
    }

    fn u32_at(&self, at: usize) -> Option<u32> {
        let b = self.bytes.get(at..at.checked_add(4)?)?;
        Some(if self.big_endian {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        })
    }

    fn entry(&self, tag: u16) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.tag == tag)
    }

    fn has(&self, tag: u16) -> bool {
        self.entry(tag).is_some()
    }

    /// The tag's whole-number values (BYTE, SHORT or LONG). More than `max`
    /// values is refused before any memory is reserved for them.
    fn values(&self, tag: u16, max: usize) -> Result<Option<Vec<u64>>, PictureError> {
        let Some(entry) = self.entry(tag) else {
            return Ok(None);
        };
        let size = match entry.kind {
            1 => 1,
            3 => 2,
            4 => 4,
            kind => {
                return Err(broken(format!(
                    "TIFF tag {tag} holds values of type {kind}, not whole numbers"
                )));
            }
        };
        if entry.count > max {
            return Err(broken(format!(
                "TIFF tag {tag} holds {} values where the page uses at most {max}",
                entry.count
            )));
        }
        let mut values = Vec::new();
        values
            .try_reserve_exact(entry.count)
            .map_err(|_| PictureError::TooLarge)?;
        for i in 0..entry.count {
            let at = entry.value + i * size;
            let value = match size {
                1 => self.bytes.get(at).copied().map(u64::from),
                2 => self.u16_at(at).map(u64::from),
                _ => self.u32_at(at).map(u64::from),
            };
            values.push(value.ok_or_else(|| broken(format!("TIFF tag {tag} is cut short")))?);
        }
        Ok(Some(values))
    }

    /// A tag holding one whole number. A tag with several values is refused,
    /// as the `tiff` crate refuses the ones it reads.
    fn value(&self, tag: u16) -> Result<Option<u64>, PictureError> {
        match self.values(tag, 1)? {
            None => Ok(None),
            Some(values) => match values.first() {
                Some(&value) => Ok(Some(value)),
                None => Err(broken(format!("TIFF tag {tag} has no value"))),
            },
        }
    }

    fn page_size(&self) -> Result<(u32, u32), PictureError> {
        let width = self
            .value(WIDTH)?
            .ok_or_else(|| broken("the TIFF has no width"))?;
        let height = self
            .value(HEIGHT)?
            .ok_or_else(|| broken("the TIFF has no height"))?;
        if width == 0 || height == 0 {
            return Err(broken("the TIFF page is empty"));
        }
        // SHORT and LONG values fit in u32.
        Ok((width as u32, height as u32))
    }
}

/// The width and height of page 1, from its directory.
pub(crate) fn size(bytes: &[u8]) -> Result<(u32, u32), PictureError> {
    Directory::read(bytes)?.page_size()
}

// ---------------------------------------------------------------- what the page holds

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Alpha {
    Straight,
    Premultiplied,
}

/// The samples the `tiff` crate hands back, and so how they convert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Samples {
    /// Grey of `bits` (1, 2, 4, 8 or 16), with an alpha sample after each
    /// grey one when `alpha` is set (8 or 16 bits).
    Gray { bits: u8, alpha: Option<Alpha> },
    /// Indexes of `bits` (1, 2, 4 or 8) into the colour map.
    Palette { bits: u8 },
    /// Red, green and blue of 8 or 16 bits, with alpha when set.
    Rgb { bits: u8, alpha: Option<Alpha> },
    /// Cyan, magenta, yellow and black of 8 or 16 bits.
    Cmyk { bits: u8 },
    /// JPEG's luma and chroma, 8 bits.
    YCbCr,
}

impl Samples {
    /// Samples per pixel.
    fn channels(self) -> usize {
        match self {
            Samples::Gray { alpha, .. } => 1 + usize::from(alpha.is_some()),
            Samples::Palette { .. } => 1,
            Samples::Rgb { alpha, .. } => 3 + usize::from(alpha.is_some()),
            Samples::Cmyk { .. } => 4,
            Samples::YCbCr => 3,
        }
    }

    fn bits(self) -> u8 {
        match self {
            Samples::Gray { bits, .. }
            | Samples::Palette { bits }
            | Samples::Rgb { bits, .. }
            | Samples::Cmyk { bits } => bits,
            Samples::YCbCr => 8,
        }
    }

    /// The colour type the `tiff` crate reports for these samples (palette
    /// pages are handed to it as grey; see [`decode_tiff`]).
    fn colour_type(self) -> ColorType {
        match self {
            Samples::Gray { bits, alpha: None } | Samples::Palette { bits } => {
                ColorType::Gray(bits)
            }
            Samples::Gray {
                bits,
                alpha: Some(_),
            } => ColorType::Multiband {
                bit_depth: bits,
                num_samples: 2,
            },
            Samples::Rgb { bits, alpha: None } => ColorType::RGB(bits),
            Samples::Rgb {
                bits,
                alpha: Some(_),
            } => ColorType::RGBA(bits),
            Samples::Cmyk { bits } => ColorType::CMYK(bits),
            Samples::YCbCr => ColorType::YCbCr(8),
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Samples::Gray { bits: 1, .. } => "black and white",
            Samples::Gray { alpha: Some(_), .. } => "grey with alpha",
            Samples::Gray { .. } => "grey",
            Samples::Palette { .. } => "palette colour",
            Samples::Rgb { alpha: Some(_), .. } => "RGB with alpha",
            Samples::Rgb { .. } => "RGB",
            Samples::Cmyk { .. } => "CMYK",
            Samples::YCbCr => "YCbCr",
        }
    }
}

/// A page the checks accepted.
struct Page {
    width: u32,
    height: u32,
    samples: Samples,
    /// The colour map (red, then green, then blue values) of a palette page.
    colour_map: Vec<u64>,
    /// Bytes the strips decode into.
    raw_len: usize,
    /// Row length of the decoded strips in bytes.
    row_len: usize,
}

fn compression_name(compression: u64) -> String {
    match compression {
        2 => "CCITT modified Huffman TIFF (compression 2)".into(),
        3 => "CCITT Group 3 fax TIFF (compression 3)".into(),
        6 => "old-style JPEG TIFF (compression 6)".into(),
        34712 => "JPEG 2000 TIFF (compression 34712)".into(),
        34925 => "LZMA TIFF (compression 34925)".into(),
        50000 => "Zstandard TIFF (compression 50000)".into(),
        50001 => "WebP TIFF (compression 50001)".into(),
        50002 => "JPEG XL TIFF (compression 50002)".into(),
        other => format!("TIFF compression {other}"),
    }
}

fn photometric_name(photometric: u64) -> String {
    match photometric {
        4 => "TIFF transparency mask".into(),
        8..=10 => "CIE L*a*b* TIFF".into(),
        32803 => "raw camera (CFA) TIFF".into(),
        32844 | 32845 => "LogLuv TIFF".into(),
        34892 => "linear raw camera TIFF".into(),
        other => format!("TIFF photometric interpretation {other}"),
    }
}

/// Checks the page against the supported list. `Unsupported` names the
/// kind; `Broken` says what in the file is wrong.
fn classify(directory: &Directory<'_>, width: u32, height: u32) -> Result<Page, PictureError> {
    if TILE_TAGS.iter().any(|&tag| directory.has(tag)) {
        return Err(unsupported("tiled TIFF"));
    }
    let compression = directory.value(COMPRESSION)?.unwrap_or(NONE);
    if !matches!(
        compression,
        NONE | GROUP4 | LZW | JPEG | DEFLATE | PACKBITS | OLD_DEFLATE
    ) {
        return Err(unsupported(compression_name(compression)));
    }
    let samples_per_pixel = directory.value(SAMPLES_PER_PIXEL)?.unwrap_or(1);
    if samples_per_pixel == 0 {
        return Err(broken("the TIFF has no samples per pixel"));
    }
    if samples_per_pixel > MAX_SAMPLES_PER_PIXEL as u64 {
        return Err(unsupported(format!(
            "TIFF with {samples_per_pixel} samples per pixel"
        )));
    }
    let formats = directory
        .values(SAMPLE_FORMAT, MAX_SAMPLES_PER_PIXEL)?
        .unwrap_or_default();
    if let Some(&format) = formats.iter().find(|&&format| format != 1) {
        return Err(unsupported(match format {
            2 => "TIFF with signed integer samples".to_string(),
            3 => "TIFF with floating-point samples".to_string(),
            other => format!("TIFF sample format {other}"),
        }));
    }
    let bits_per_sample = directory
        .values(BITS_PER_SAMPLE, MAX_SAMPLES_PER_PIXEL)?
        .unwrap_or_else(|| vec![1]);
    let Some(&bits) = bits_per_sample.first() else {
        return Err(broken("the TIFF's bits per sample are missing"));
    };
    if bits_per_sample.iter().any(|&b| b != bits) {
        let list: Vec<String> = bits_per_sample.iter().map(u64::to_string).collect();
        return Err(unsupported(format!(
            "TIFF with mixed bits per sample ({})",
            list.join(", ")
        )));
    }
    if bits_per_sample.len() != 1 && bits_per_sample.len() as u64 != samples_per_pixel {
        return Err(broken(
            "the TIFF's bits per sample do not match its samples per pixel",
        ));
    }
    match directory.value(PLANAR_CONFIGURATION)?.unwrap_or(1) {
        1 => {}
        2 if samples_per_pixel > 1 => {
            return Err(unsupported(
                "TIFF with separate colour planes (PlanarConfiguration 2)",
            ));
        }
        2 => {}
        other => return Err(broken(format!("TIFF planar configuration {other}"))),
    }
    if directory.value(FILL_ORDER)?.unwrap_or(1) != 1 {
        return Err(unsupported("TIFF with reversed bit order (FillOrder 2)"));
    }
    let photometric = directory
        .value(PHOTOMETRIC)?
        .ok_or_else(|| broken("the TIFF has no photometric interpretation"))?;
    let extra = directory
        .values(EXTRA_SAMPLES, MAX_SAMPLES_PER_PIXEL)?
        .unwrap_or_default();
    let alpha = match extra.as_slice() {
        [] => None,
        [1] => Some(Alpha::Premultiplied),
        [2] => Some(Alpha::Straight),
        [0] => return Err(unsupported("TIFF with an unspecified extra channel")),
        [other] => return Err(broken(format!("TIFF extra sample type {other}"))),
        _ => return Err(unsupported("TIFF with several extra channels")),
    };
    let bits = u8::try_from(bits).unwrap_or(u8::MAX);
    let colour_samples = samples_per_pixel
        .checked_sub(extra.len() as u64)
        .ok_or_else(|| broken("the TIFF has more extra samples than samples"))?;

    let samples = match photometric {
        0 | 1 => {
            if colour_samples != 1 {
                return Err(unsupported(format!(
                    "grey TIFF with {samples_per_pixel} channels"
                )));
            }
            if photometric == 0 && alpha.is_some() {
                return Err(unsupported("white-is-zero grey TIFF with alpha"));
            }
            let fits = match alpha {
                None => matches!(bits, 1 | 2 | 4 | 8 | 16),
                Some(_) => matches!(bits, 8 | 16),
            };
            if !fits {
                return Err(unsupported(format!("grey TIFF with {bits}-bit samples")));
            }
            Samples::Gray { bits, alpha }
        }
        2 => {
            // A fourth sample with no ExtraSamples tag is read as alpha, as
            // the tiff crate reads it.
            let alpha = match (colour_samples, alpha) {
                (3, alpha) => alpha,
                (4, None) => Some(Alpha::Straight),
                _ => {
                    return Err(unsupported(format!(
                        "RGB TIFF with {samples_per_pixel} channels"
                    )));
                }
            };
            if !matches!(bits, 8 | 16) {
                return Err(unsupported(format!("RGB TIFF with {bits}-bit samples")));
            }
            Samples::Rgb { bits, alpha }
        }
        3 => {
            if samples_per_pixel != 1 {
                return Err(unsupported("palette TIFF with extra channels"));
            }
            if !matches!(bits, 1 | 2 | 4 | 8) {
                return Err(unsupported(format!("palette TIFF with {bits}-bit indexes")));
            }
            Samples::Palette { bits }
        }
        5 => {
            if directory.value(INK_SET)?.unwrap_or(1) != 1 {
                return Err(unsupported("TIFF separated into inks other than CMYK"));
            }
            if directory.value(NUMBER_OF_INKS)?.unwrap_or(4) != 4 || samples_per_pixel != 4 {
                return Err(unsupported(format!(
                    "separated TIFF with {samples_per_pixel} channels"
                )));
            }
            if !matches!(bits, 8 | 16) {
                return Err(unsupported(format!("CMYK TIFF with {bits}-bit samples")));
            }
            Samples::Cmyk { bits }
        }
        6 => {
            if compression != JPEG {
                return Err(unsupported("YCbCr TIFF without JPEG compression"));
            }
            if samples_per_pixel != 3 || bits != 8 {
                return Err(unsupported(format!(
                    "YCbCr TIFF with {samples_per_pixel} channels of {bits} bits"
                )));
            }
            Samples::YCbCr
        }
        other => return Err(unsupported(photometric_name(other))),
    };

    match compression {
        JPEG => {
            let fits = matches!(
                samples,
                Samples::Rgb {
                    bits: 8,
                    alpha: None
                } | Samples::Cmyk { bits: 8 }
                    | Samples::YCbCr
            ) || (photometric == 1
                && samples
                    == Samples::Gray {
                        bits: 8,
                        alpha: None,
                    });
            if !fits {
                return Err(unsupported(format!(
                    "JPEG-compressed TIFF in {}-bit {}{}",
                    bits,
                    if photometric == 0 {
                        "white-is-zero "
                    } else {
                        ""
                    },
                    samples.describe()
                )));
            }
        }
        GROUP4
            if samples
                != (Samples::Gray {
                    bits: 1,
                    alpha: None,
                }) =>
        {
            return Err(unsupported("Group 4 fax TIFF that is not black and white"));
        }
        _ => {}
    }
    match directory.value(PREDICTOR)?.unwrap_or(1) {
        1 => {}
        2 => {
            if !matches!(compression, LZW | DEFLATE | OLD_DEFLATE) {
                return Err(unsupported(
                    "TIFF with a predictor on data that is not LZW or Deflate",
                ));
            }
            if bits < 8 {
                return Err(unsupported(format!(
                    "TIFF with the horizontal predictor on {bits}-bit samples"
                )));
            }
        }
        3 => return Err(unsupported("TIFF with the floating-point predictor")),
        other => return Err(broken(format!("TIFF predictor {other}"))),
    }

    let colour_map = match samples {
        Samples::Palette { .. } => {
            let map = directory
                .values(COLOR_MAP, MAX_COLOUR_MAP)?
                .ok_or_else(|| broken("the palette TIFF has no colour map"))?;
            if map.is_empty() || map.len() % 3 != 0 {
                return Err(broken("the TIFF's colour map is not three equal parts"));
            }
            map
        }
        _ => Vec::new(),
    };
    let row_len = usize::try_from(
        (u64::from(width) * samples.channels() as u64 * u64::from(samples.bits())).div_ceil(8),
    )
    .map_err(|_| PictureError::TooLarge)?;
    let raw_len = row_len
        .checked_mul(height as usize)
        .ok_or(PictureError::TooLarge)?;
    Ok(Page {
        width,
        height,
        samples,
        colour_map,
        raw_len,
        row_len,
    })
}

// ---------------------------------------------------------------- strips and memory

/// A JPEG stream's frame header: (marker, precision, width, height, channels).
fn jpeg_frame(data: &[u8]) -> Option<(u8, u8, u16, u16, u8)> {
    if data.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut at = 2;
    loop {
        if *data.get(at)? != 0xFF {
            return None;
        }
        while *data.get(at)? == 0xFF {
            at += 1;
        }
        let marker = *data.get(at)?;
        at += 1;
        match marker {
            0x01 | 0xD0..=0xD7 => {}
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                let header = data.get(at + 2..at + 8)?;
                let height = u16::from_be_bytes([header[1], header[2]]);
                let width = u16::from_be_bytes([header[3], header[4]]);
                return Some((marker, header[0], width, height, header[5]));
            }
            0xD8..=0xDA => return None,
            _ => {
                let length = usize::from(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]));
                if length < 2 {
                    return None;
                }
                at += length;
            }
        }
    }
}

/// Checks every strip lies in the file and every JPEG strip holds a frame
/// no larger than the strip, and returns the most bytes decoding one strip
/// can take beyond the page buffer (the JPEG decoder's copy, output and
/// working space).
fn check_strips(
    directory: &Directory<'_>,
    page: &Page,
    compression: u64,
) -> Result<usize, PictureError> {
    let rows_per_strip = directory
        .value(ROWS_PER_STRIP)?
        .unwrap_or(u64::from(u32::MAX))
        .min(u64::from(page.height));
    if rows_per_strip == 0 {
        return Err(broken("the TIFF has no rows per strip"));
    }
    let strips = u64::from(page.height).div_ceil(rows_per_strip);
    // The tables hold one value per strip the page's height needs.
    let most = usize::try_from(strips).unwrap_or(usize::MAX);
    let offsets = directory
        .values(STRIP_OFFSETS, most)?
        .ok_or_else(|| broken("the TIFF has no strips"))?;
    let counts = directory
        .values(STRIP_BYTE_COUNTS, most)?
        .ok_or_else(|| broken("the TIFF has no strip byte counts"))?;
    if offsets.len() as u64 != strips || counts.len() as u64 != strips {
        return Err(broken(format!(
            "the TIFF lists {} strips where its height needs {strips}",
            offsets.len()
        )));
    }
    let tables = directory.entry(JPEG_TABLES).map_or(0, |entry| entry.count);
    let mut largest = 0usize;
    for (i, (&offset, &count)) in offsets.iter().zip(&counts).enumerate() {
        let end = offset.saturating_add(count);
        if end > directory.bytes.len() as u64 {
            return Err(broken(format!("TIFF strip {i} lies outside the file")));
        }
        if compression != JPEG {
            continue;
        }
        let data = &directory.bytes[offset as usize..end as usize];
        let Some((marker, precision, frame_width, frame_height, channels)) = jpeg_frame(data)
        else {
            return Err(broken(format!("JPEG strip {i} has no frame header")));
        };
        match marker {
            0xC0..=0xC2 => {}
            0xC3 => return Err(unsupported("lossless JPEG TIFF")),
            0xC5..=0xC7 => return Err(unsupported("hierarchical JPEG TIFF")),
            _ => return Err(unsupported("arithmetic-coded JPEG TIFF")),
        }
        if precision != 8
            || frame_width == 0
            || frame_height == 0
            || u32::from(frame_width) > page.width
            || u64::from(frame_height) > rows_per_strip
            || usize::from(channels) != page.samples.channels()
        {
            return Err(broken(format!(
                "JPEG strip {i} holds a {frame_width} x {frame_height} picture of {channels} \
                 {precision}-bit channels, which the TIFF does not describe"
            )));
        }
        // The decoder copies the tables and the strip, then decodes the
        // frame; four times the output covers its working space.
        let decoded = byte_count(
            u32::from(frame_width),
            u32::from(frame_height),
            usize::from(channels) * 4,
        )?;
        largest = largest.max(decoded + count as usize + tables);
    }
    // The tiff crate keeps its own copy of the strip offsets and byte counts.
    let strip_tables = 2 * offsets.len() * std::mem::size_of::<tiff::decoder::ifd::Value>();
    Ok(largest + strip_tables)
}

/// Bytes the conversion reserves beyond the page buffer it converts in place.
fn conversion_bytes(page: &Page) -> Result<usize, PictureError> {
    let (width, height) = (page.width, page.height);
    Ok(match page.samples {
        Samples::Gray { bits, alpha: None } if bits < 8 => byte_count(width, height, 1)?,
        Samples::Gray { alpha: None, .. }
        | Samples::Rgb { alpha: None, .. }
        | Samples::Cmyk { .. }
        | Samples::YCbCr => 0,
        Samples::Gray { alpha: Some(_), .. } | Samples::Rgb { alpha: Some(_), .. } => {
            byte_count(width, height, 1)?
        }
        Samples::Palette { .. } => byte_count(width, height, 3)?,
    })
}

fn tiff_error(err: tiff::TiffError) -> PictureError {
    match err {
        tiff::TiffError::UnsupportedError(what) => unsupported(format!("TIFF: {what}")),
        tiff::TiffError::LimitsExceeded => PictureError::TooLarge,
        other => broken(format!("TIFF: {other}")),
    }
}

// ---------------------------------------------------------------- decoding

/// Decodes page 1 of a TIFF to 8-bit grey or RGB, with an alpha mask when
/// the page has transparency. Later pages are not read.
pub fn decode_tiff(bytes: &[u8], limits: &PictureLimits) -> Result<DecodedPicture, PictureError> {
    let directory = Directory::read(bytes)?;
    let (width, height) = directory.page_size()?;
    check_pixels(width, height, limits)?;
    let compression = directory.value(COMPRESSION)?.unwrap_or(NONE);
    let page = classify(&directory, width, height)?;
    let strip_bytes = check_strips(&directory, &page, compression)?;

    // The tiff crate does not read palette pages, so a copy whose
    // photometric interpretation says grey hands it the indexes.
    let palette_copy = matches!(page.samples, Samples::Palette { .. });
    let needed = [
        page.raw_len,
        conversion_bytes(&page)?,
        strip_bytes,
        if palette_copy { bytes.len() } else { 0 },
    ]
    .iter()
    .try_fold(0usize, |total, &part| total.checked_add(part))
    .ok_or(PictureError::TooLarge)?;
    if needed > limits.max_bytes {
        return Err(PictureError::TooLarge);
    }

    let data: Cow<'_, [u8]> = if palette_copy {
        let entry = directory
            .entry(PHOTOMETRIC)
            .ok_or_else(|| broken("the TIFF has no photometric interpretation"))?;
        if entry.count != 1 || entry.value != entry.position + 8 {
            return Err(broken("the TIFF's photometric interpretation is malformed"));
        }
        let mut copy = Vec::new();
        copy.try_reserve_exact(bytes.len())
            .map_err(|_| PictureError::TooLarge)?;
        copy.extend_from_slice(bytes);
        let black_is_zero: [u8; 4] = match (entry.kind, directory.big_endian) {
            (3, false) => [1, 0, 0, 0],
            (3, true) => [0, 1, 0, 0],
            (4, false) => [1, 0, 0, 0],
            (4, true) => [0, 0, 0, 1],
            _ => return Err(broken("the TIFF's photometric interpretation is malformed")),
        };
        copy[entry.value..entry.value + 4].copy_from_slice(&black_is_zero);
        Cow::Owned(copy)
    } else {
        Cow::Borrowed(bytes)
    };

    let mut tiff_limits = Limits::default();
    tiff_limits.decoding_buffer_size = limits.max_bytes;
    tiff_limits.intermediate_buffer_size = limits.max_bytes;
    tiff_limits.ifd_value_size = limits.max_bytes;
    let mut decoder = Decoder::new(Cursor::new(data.as_ref()))
        .map_err(tiff_error)?
        .with_limits(tiff_limits);
    if decoder.dimensions().map_err(tiff_error)? != (width, height) {
        return Err(broken("the TIFF decoder reads another page size"));
    }
    let colour_type = decoder.colortype().map_err(tiff_error)?;
    if colour_type != page.samples.colour_type() {
        return Err(broken(format!(
            "the TIFF decoder reads the page as {colour_type:?}"
        )));
    }
    let layout = decoder.image_buffer_layout().map_err(tiff_error)?;
    if layout.len != page.raw_len
        || layout.row_stride.map(|stride| stride.get()) != Some(page.row_len)
    {
        return Err(broken("the TIFF decoder lays the page out differently"));
    }
    let mut raw = filled(page.raw_len, 0)?;
    decoder.read_image_bytes(&mut raw).map_err(tiff_error)?;
    drop(decoder);
    drop(data);
    convert(raw, &page)
}

/// The 8-bit value of the sample at `at`; 16-bit samples (in this
/// machine's byte order) keep their high byte.
fn sample(raw: &[u8], at: usize, wide: bool) -> u8 {
    if wide {
        (u16::from_ne_bytes([raw[at], raw[at + 1]]) >> 8) as u8
    } else {
        raw[at]
    }
}

/// Rewrites `raw` in place as `N` 8-bit samples per pixel made by `pixel`
/// from the pixel's `channels` samples, and returns the samples of channel
/// `alpha`, when given, as a mask.
fn repack<const N: usize>(
    raw: &mut Vec<u8>,
    pixels: usize,
    channels: usize,
    wide: bool,
    alpha: Option<usize>,
    pixel: impl Fn(&[u8]) -> [u8; N],
) -> Result<Option<Vec<u8>>, PictureError> {
    let size = if wide { 2 } else { 1 };
    let stride = channels * size;
    let mut mask = match alpha {
        Some(_) => Some(filled(pixels, 0)?),
        None => None,
    };
    let mut samples = [0u8; 5];
    for p in 0..pixels {
        // Every sample of pixel p is read before its output is written,
        // and the output ends where pixel p's samples end or earlier.
        for (c, slot) in samples.iter_mut().enumerate().take(channels) {
            *slot = sample(raw, p * stride + c * size, wide);
        }
        let out = pixel(&samples[..channels]);
        raw[p * N..p * N + N].copy_from_slice(&out);
        if let (Some(mask), Some(channel)) = (mask.as_mut(), alpha) {
            mask[p] = samples[channel];
        }
    }
    raw.truncate(pixels * N);
    raw.shrink_to_fit();
    Ok(mask)
}

/// A colour sample from its premultiplied value.
fn unpremultiply(value: u8, alpha: u8) -> u8 {
    if alpha == 0 {
        0
    } else {
        ((u32::from(value) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255) as u8
    }
}

/// CMYK to RGB with the plain formula, rounded: R = (255 - C)(255 - K) / 255.
fn cmyk_to_rgb(c: u8, m: u8, y: u8, k: u8) -> [u8; 3] {
    let white = 255 - u32::from(k);
    [c, m, y].map(|ink| (((255 - u32::from(ink)) * white + 127) / 255) as u8)
}

/// JPEG's full-range YCbCr (JFIF) to RGB.
fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let (y, cb, cr) = (i32::from(y), i32::from(cb) - 128, i32::from(cr) - 128);
    let r = y + ((91_881 * cr + 32_768) >> 16);
    let g = y + ((-22_554 * cb - 46_802 * cr + 32_768) >> 16);
    let b = y + ((116_130 * cb + 32_768) >> 16);
    [r, g, b].map(|v| v.clamp(0, 255) as u8)
}

/// The `x`th sample of `bits` (1, 2, 4 or 8) in a packed row.
fn packed(row: &[u8], x: usize, bits: u8) -> u8 {
    let bit = x * usize::from(bits);
    let shift = 8 - usize::from(bits) - bit % 8;
    (row[bit / 8] >> shift) & (0xFF >> (8 - bits))
}

fn convert(mut raw: Vec<u8>, page: &Page) -> Result<DecodedPicture, PictureError> {
    let (width, height) = (page.width as usize, page.height as usize);
    let pixels = width * height;
    let wide = page.samples.bits() == 16;
    let (colour, alpha) = match page.samples {
        Samples::Gray { bits, alpha: None } if bits < 8 => {
            let top = u16::from(0xFF_u8 >> (8 - bits));
            let mut gray = filled(pixels, 0)?;
            for (y, row) in raw.chunks_exact(page.row_len).take(height).enumerate() {
                for x in 0..width {
                    gray[y * width + x] = (u16::from(packed(row, x, bits)) * 255 / top) as u8;
                }
            }
            (Colour::Gray8(gray), None)
        }
        Samples::Gray { alpha: None, .. } => {
            if wide {
                repack(&mut raw, pixels, 1, true, None, |s| [s[0]])?;
            }
            (Colour::Gray8(raw), None)
        }
        Samples::Gray {
            alpha: Some(kind), ..
        } => {
            let mask = repack(&mut raw, pixels, 2, wide, Some(1), |s| match kind {
                Alpha::Straight => [s[0]],
                Alpha::Premultiplied => [unpremultiply(s[0], s[1])],
            })?;
            (Colour::Gray8(raw), mask)
        }
        Samples::Palette { bits } => {
            let entries = page.colour_map.len() / 3;
            // As libtiff does, a map whose values all fit in 8 bits is an
            // old-style 8-bit map; otherwise each value's high byte counts.
            let eight_bit = page.colour_map.iter().all(|&v| v < 256);
            let level = |v: u64| if eight_bit { v as u8 } else { (v >> 8) as u8 };
            let mut rgb = filled(pixels * 3, 0)?;
            for (y, row) in raw.chunks_exact(page.row_len).take(height).enumerate() {
                for x in 0..width {
                    let index = usize::from(packed(row, x, bits));
                    if index >= entries {
                        return Err(broken(format!(
                            "a TIFF pixel uses colour {index}, beyond its colour map"
                        )));
                    }
                    let at = (y * width + x) * 3;
                    rgb[at] = level(page.colour_map[index]);
                    rgb[at + 1] = level(page.colour_map[entries + index]);
                    rgb[at + 2] = level(page.colour_map[2 * entries + index]);
                }
            }
            (Colour::Rgb8(rgb), None)
        }
        Samples::Rgb { alpha: None, .. } => {
            if wide {
                repack(&mut raw, pixels, 3, true, None, |s| [s[0], s[1], s[2]])?;
            }
            (Colour::Rgb8(raw), None)
        }
        Samples::Rgb {
            alpha: Some(kind), ..
        } => {
            let mask = repack(&mut raw, pixels, 4, wide, Some(3), |s| match kind {
                Alpha::Straight => [s[0], s[1], s[2]],
                Alpha::Premultiplied => [s[0], s[1], s[2]].map(|v| unpremultiply(v, s[3])),
            })?;
            (Colour::Rgb8(raw), mask)
        }
        Samples::Cmyk { .. } => {
            repack(&mut raw, pixels, 4, wide, None, |s| {
                cmyk_to_rgb(s[0], s[1], s[2], s[3])
            })?;
            (Colour::Rgb8(raw), None)
        }
        Samples::YCbCr => {
            repack(&mut raw, pixels, 3, false, None, |s| {
                ycbcr_to_rgb(s[0], s[1], s[2])
            })?;
            (Colour::Rgb8(raw), None)
        }
    };
    Ok(DecodedPicture {
        width: page.width,
        height: page.height,
        colour,
        alpha: alpha.and_then(unless_opaque),
    })
}
