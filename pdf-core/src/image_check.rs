//! Checks that a viewer can draw a picture completely. The viewer library
//! reports no error for a broken scan: it draws a white, black or half page.
//!
//! No picture is drawn here. For each one the check asks:
//!
//! - Is its format in [`KNOWN_FORMATS`]? If not, it is `unsupported`.
//! - How large is it really? JPEG, JPEG 2000 and JBIG2 say so in their own
//!   data; the other formats have only the picture's dictionary (and fax its
//!   parameters). More than [`MAX_DRAWN_PIXELS`] is `too_complex`.
//! - Is the data all there? Less than 99% of the rows is `damaged`. Some
//!   writers leave out the last few rows, and every viewer shows such files.
//!
//! Fax and LZW data is decoded only to count its rows. JPEG, JPEG 2000 and
//! JBIG2 are not decoded: their parts are followed to the end, so damage
//! inside a part that keeps its length is not noticed. Memory never grows with
//! the size a picture claims.
//!
//! The stream behind `/SMask` or `/Mask` is checked the same way, because the
//! picture cannot be drawn completely without it.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::convert::Infallible;

use fax::decoder::{DecodeError, DecodeStatus, Group4Decoder};
use fax::{BitReader, ByteReader, maps};
use flate2::{Decompress, FlushDecompress, Status};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use weezl::{BitOrder, LzwStatus};

use crate::page_images::{
    apply_predictor, ascii_85, ascii_hex, filter_list, get, is_image_mask, positive_u32,
};
use crate::page_reason::PageReadReason;

/// Most pixels a picture may have to be drawn.
pub(crate) const MAX_DRAWN_PIXELS: u64 = 50_000_000;
/// Most pixels checked in one call, masks included.
pub(crate) const MAX_PIXELS_PER_CALL: u64 = 400_000_000;
/// Most bytes one filter may hand to the next.
const MAX_STAGE_BYTES: usize = 64 * 1024 * 1024;
/// Most bytes the samples of one picture may take.
const MAX_SAMPLE_BYTES: u64 = 8 * MAX_DRAWN_PIXELS;
/// Bytes decoded at a time where the output is only counted.
const CHUNK_BYTES: usize = 32 * 1024;

/// Most segments, symbols in one dictionary and symbols placed by one text
/// region of a JBIG2 picture. A scanned page has a few thousand symbols.
const MAX_JBIG2_SEGMENTS: usize = 65_536;
const MAX_JBIG2_SYMBOLS: u32 = 1_000_000;
const MAX_JBIG2_PLACED_SYMBOLS: u32 = 4_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Jpeg,
    Jpeg2000,
    Fax,
    Lzw,
    Jbig2,
    Flate,
    RunLength,
    AsciiHex,
    Ascii85,
}

/// The formats a viewer draws. To refuse a format that turns out not to draw
/// well, take its lines out: its pictures then become `unsupported`.
const KNOWN_FORMATS: &[(&[u8], Format)] = &[
    (b"DCTDecode", Format::Jpeg),
    (b"DCT", Format::Jpeg),
    (b"JPXDecode", Format::Jpeg2000),
    (b"CCITTFaxDecode", Format::Fax),
    (b"CCF", Format::Fax),
    (b"LZWDecode", Format::Lzw),
    (b"LZW", Format::Lzw),
    (b"JBIG2Decode", Format::Jbig2),
    (b"FlateDecode", Format::Flate),
    (b"Fl", Format::Flate),
    (b"RunLengthDecode", Format::RunLength),
    (b"RL", Format::RunLength),
    (b"ASCIIHexDecode", Format::AsciiHex),
    (b"AHx", Format::AsciiHex),
    (b"ASCII85Decode", Format::Ascii85),
    (b"A85", Format::Ascii85),
];

type Check<T = ()> = std::result::Result<T, PageReadReason>;

const DAMAGED: PageReadReason = PageReadReason::Damaged;
const TOO_COMPLEX: PageReadReason = PageReadReason::TooComplex;
const UNSUPPORTED: PageReadReason = PageReadReason::Unsupported;

/// The pixels one call may still work on. Bytes decoded beyond the samples of
/// a picture count as pixels too.
pub(crate) struct PixelBudget {
    left: u64,
    exceeded: bool,
}

impl PixelBudget {
    pub(crate) fn new() -> Self {
        Self {
            left: MAX_PIXELS_PER_CALL,
            exceeded: false,
        }
    }

    /// Takes from the budget; `false` once it is used up.
    pub(crate) fn take(&mut self, pixels: u64) -> bool {
        match self.left.checked_sub(pixels) {
            Some(left) => self.left = left,
            None => {
                self.left = 0;
                self.exceeded = true;
            }
        }
        !self.exceeded
    }

    /// Whether more was asked for than the budget had. What was decoded after
    /// that is not reliable, so the call has to fail.
    pub(crate) fn exceeded(&self) -> bool {
        self.exceeded
    }
}

/// The picture checks of one call.
pub(crate) struct PictureChecks<'a> {
    document: &'a Document,
    pub(crate) budget: PixelBudget,
    /// The answer for each mask object already checked.
    masks: BTreeMap<ObjectId, Check>,
}

impl<'a> PictureChecks<'a> {
    pub(crate) fn new(document: &'a Document) -> Self {
        Self {
            document,
            budget: PixelBudget::new(),
            masks: BTreeMap::new(),
        }
    }

    /// Why a viewer cannot draw this picture completely: damaged, too complex
    /// or unsupported. `None` when it can.
    ///
    /// The caller takes the picture's own pixels from the budget. With
    /// `samples_complete` it has already decoded all of its samples, and they
    /// are not decoded again.
    pub(crate) fn draw_refusal(
        &mut self,
        stream: &Stream,
        samples_complete: bool,
    ) -> Option<PageReadReason> {
        self.check_data(stream, samples_complete)
            .and_then(|()| self.check_mask(&stream.dict))
            .err()
    }

    /// Checks the stream that masks the picture. A soft mask replaces `/Mask`.
    fn check_mask(&mut self, dict: &Dictionary) -> Check {
        let document = self.document;
        if is_image_mask(document, dict) {
            return Ok(());
        }
        for key in [b"SMask".as_slice(), b"Mask"] {
            let Some((id, Object::Stream(mask))) = dict
                .get(key)
                .ok()
                .and_then(|object| document.dereference(object).ok())
            else {
                continue;
            };
            if let Some(known) = id.and_then(|id| self.masks.get(&id)) {
                return *known;
            }
            let result = match pixel_size(document, &mask.dict) {
                Ok((width, height)) => {
                    self.budget.take(u64::from(width) * u64::from(height));
                    self.check_data(mask, false)
                }
                Err(reason) => Err(reason),
            };
            if let Some(id) = id {
                self.masks.insert(id, result);
            }
            return result;
        }
        Ok(())
    }

    fn check_data(&mut self, stream: &Stream, samples_complete: bool) -> Check {
        let document = self.document;
        let dict = &stream.dict;
        let (width, height) = pixel_size(document, dict)?;
        let stages = known_stages(document, dict)?;
        if samples_complete {
            return Ok(());
        }
        let Some(((format, parms), before)) = stages.split_last() else {
            let needed = self.sample_bytes(dict, width, height)?;
            return whole(stream.content.len() as u64, needed);
        };
        let data = self.run_stages(&stream.content, before)?;
        match format {
            Format::Jpeg => check_jpeg(&data),
            Format::Jpeg2000 => check_jpeg_2000(&data),
            Format::Jbig2 => {
                let globals = self.jbig2_globals(*parms)?;
                check_jbig2(globals.as_deref(), &data, width, height)
            }
            Format::Fax => {
                let needed = self.sample_bytes(dict, width, height)?;
                self.check_fax(&data, *parms, height, needed)
            }
            Format::Lzw
            | Format::Flate
            | Format::RunLength
            | Format::AsciiHex
            | Format::Ascii85 => {
                let needed = self.sample_bytes(dict, width, height)?;
                let mut count = SampleCount::new(document, *format, *parms, needed)?;
                run_stage(document, *format, *parms, &data, &mut |chunk| {
                    count.add(chunk)
                })?;
                whole(count.samples(), needed)
            }
        }
    }

    /// Runs the filters before the last one.
    fn run_stages<'d>(
        &mut self,
        input: &'d [u8],
        stages: &[(Format, Option<&Dictionary>)],
    ) -> Check<Cow<'d, [u8]>> {
        let document = self.document;
        let mut data = Cow::Borrowed(input);
        for (format, parms) in stages {
            let mut output: Vec<u8> = Vec::new();
            let mut too_long = false;
            run_stage(document, *format, *parms, &data, &mut |chunk| {
                if output.len() + chunk.len() > MAX_STAGE_BYTES {
                    too_long = true;
                    return false;
                }
                output.extend_from_slice(chunk);
                true
            })?;
            if !self.budget.take(output.len() as u64) || too_long {
                return Err(TOO_COMPLEX);
            }
            if let Some(parms) = parms
                && matches!(format, Format::Flate | Format::Lzw)
            {
                output = apply_predictor(document, output, parms, usize::MAX)
                    .map_err(|_| UNSUPPORTED)?;
            }
            data = Cow::Owned(output);
        }
        Ok(data)
    }

    /// Bytes the samples of a picture take, by its dictionary.
    fn sample_bytes(&mut self, dict: &Dictionary, width: u32, height: u32) -> Check<u64> {
        let document = self.document;
        let bits_per_pixel = if is_image_mask(document, dict) {
            1
        } else {
            let bits = get(document, dict, b"BitsPerComponent", b"BPC")
                .and_then(|object| object.as_i64().ok())
                .filter(|bits| matches!(bits, 1 | 2 | 4 | 8 | 16))
                .ok_or(DAMAGED)?;
            let space = get(document, dict, b"ColorSpace", b"CS").ok_or(DAMAGED)?;
            bits as u64 * color_components(document, space, 0)
        };
        let bytes = (u64::from(width) * bits_per_pixel).div_ceil(8) * u64::from(height);
        if bytes > MAX_SAMPLE_BYTES {
            return Err(TOO_COMPLEX);
        }
        // A pixel stands for up to four bytes.
        let pixels = u64::from(width) * u64::from(height);
        if !self.budget.take((bytes / 4).saturating_sub(pixels)) {
            return Err(TOO_COMPLEX);
        }
        Ok(bytes)
    }

    fn jbig2_globals<'d>(&mut self, parms: Option<&'d Dictionary>) -> Check<Option<Cow<'d, [u8]>>>
    where
        'a: 'd,
    {
        let document = self.document;
        let Some(Object::Stream(globals)) =
            parms.and_then(|parms| get(document, parms, b"JBIG2Globals", b"JBIG2Globals"))
        else {
            return Ok(None);
        };
        let stages = known_stages(document, &globals.dict)?;
        // Every picture that names them reads them again.
        self.budget.take(globals.content.len() as u64);
        self.run_stages(&globals.content, &stages).map(Some)
    }

    /// Counts the rows of fax data. Data the `fax` crate cannot follow counts
    /// as complete.
    fn check_fax(
        &mut self,
        data: &[u8],
        parms: Option<&Dictionary>,
        height: u32,
        needed: u64,
    ) -> Check {
        let document = self.document;
        let number = |key: &[u8]| {
            parms
                .and_then(|parms| get(document, parms, key, key))
                .and_then(|object| object.as_i64().ok())
        };
        let flag = |key: &[u8]| {
            parms
                .and_then(|parms| get(document, parms, key, key))
                .and_then(|object| object.as_bool().ok())
        };
        let k = number(b"K").unwrap_or(0);
        let columns = match number(b"Columns") {
            None | Some(0) => 1728,
            Some(columns) => u64::try_from(columns).map_err(|_| DAMAGED)?,
        };
        if columns.saturating_mul(u64::from(height)) > MAX_DRAWN_PIXELS {
            return Err(TOO_COMPLEX);
        }
        let byte_align = flag(b"EncodedByteAlign").unwrap_or(false);
        let line_ends = flag(b"EndOfLine").unwrap_or(false);
        // The data itself can hold more rows than the picture has.
        let max_rows = MAX_DRAWN_PIXELS / columns;
        let rows = if k < 0 {
            match u16::try_from(columns) {
                Ok(columns) if !byte_align => group_4_rows(data, columns, max_rows),
                _ => None,
            }
        } else if k == 0 {
            // Where line ends are there but not promised, a byte boundary can
            // fall inside one, and only counting them finds every row.
            let followed = group_3_rows(data, columns, byte_align && !line_ends, max_rows);
            let counted = rows_between_line_ends(data, line_ends, max_rows);
            Some(followed.max(counted.unwrap_or(0)))
        } else {
            rows_between_line_ends(data, line_ends, max_rows)
        };
        let Some(mut rows) = rows else {
            return Ok(());
        };
        if rows > max_rows {
            return Err(TOO_COMPLEX);
        }
        let surplus = (rows * columns).saturating_sub(columns * u64::from(height));
        if !self.budget.take(surplus) {
            return Err(TOO_COMPLEX);
        }
        // Without an end-of-block pattern the data stops at /Rows.
        if flag(b"EndOfBlock") == Some(false)
            && let Some(limit) = number(b"Rows").and_then(|rows| u64::try_from(rows).ok())
            && limit > 0
        {
            rows = rows.min(limit);
        }
        whole(rows * columns.div_ceil(8), needed)
    }
}

/// The filters of a stream, in order, with their parameters.
fn known_stages<'a>(
    document: &'a Document,
    dict: &'a Dictionary,
) -> Check<Vec<(Format, Option<&'a Dictionary>)>> {
    filter_list(document, dict)
        .map_err(|_| UNSUPPORTED)?
        .into_iter()
        .map(|(name, _, parms)| {
            KNOWN_FORMATS
                .iter()
                .find(|(known, _)| *known == name.as_slice())
                .map(|(_, format)| (*format, parms))
                .ok_or(UNSUPPORTED)
        })
        .collect()
}

/// Width and height by the dictionary, which every picture must have.
fn pixel_size(document: &Document, dict: &Dictionary) -> Check<(u32, u32)> {
    let width = positive_u32(get(document, dict, b"Width", b"W")).ok_or(DAMAGED)?;
    let height = positive_u32(get(document, dict, b"Height", b"H")).ok_or(DAMAGED)?;
    drawable(u64::from(width), u64::from(height))?;
    Ok((width, height))
}

fn drawable(width: u64, height: u64) -> Check {
    if width == 0 || height == 0 {
        Err(DAMAGED)
    } else if width.saturating_mul(height) > MAX_DRAWN_PIXELS {
        Err(TOO_COMPLEX)
    } else {
        Ok(())
    }
}

/// At least 99% must be there.
fn whole(have: u64, needed: u64) -> Check {
    if have.saturating_mul(100) >= needed.saturating_mul(99) {
        Ok(())
    } else {
        Err(DAMAGED)
    }
}

/// Components of a colour space. One that is not known counts as one, so that
/// a picture is not called damaged because of it.
fn color_components(document: &Document, object: &Object, depth: usize) -> u64 {
    let resolve = |object| document.dereference(object).ok().map(|(_, object)| object);
    let object = resolve(object);
    let (name, items): (&[u8], &[Object]) = match object {
        Some(Object::Name(name)) => (name, &[]),
        Some(Object::Array(items)) => match items.first().and_then(resolve).map(Object::as_name) {
            Some(Ok(name)) => (name, items),
            _ => return 1,
        },
        _ => return 1,
    };
    match name {
        b"DeviceRGB" | b"RGB" | b"CalRGB" | b"Lab" => 3,
        b"DeviceCMYK" | b"CMYK" => 4,
        b"ICCBased" => {
            let Some(Object::Stream(profile)) = items.get(1).and_then(resolve) else {
                return 1;
            };
            match get(document, &profile.dict, b"N", b"N").and_then(|n| n.as_i64().ok()) {
                Some(components @ 1..=4) => components as u64,
                _ if depth < 4 => profile
                    .dict
                    .get(b"Alternate")
                    .map_or(1, |space| color_components(document, space, depth + 1)),
                _ => 1,
            }
        }
        b"DeviceN" => match items.get(1).and_then(resolve) {
            Some(Object::Array(names)) => names.len().clamp(1, 32) as u64,
            _ => 1,
        },
        _ => 1,
    }
}

// ---------------------------------------------------------------------------
// Data that decodes to samples
// ---------------------------------------------------------------------------

/// Decodes one filter and hands the output on in pieces, until `sink` answers
/// `false`. Data that breaks off gives what there is up to that point.
fn run_stage(
    document: &Document,
    format: Format,
    parms: Option<&Dictionary>,
    input: &[u8],
    sink: &mut dyn FnMut(&[u8]) -> bool,
) -> Check {
    match format {
        Format::Flate => inflate(input, sink),
        Format::Lzw => {
            let early = parms
                .and_then(|parms| get(document, parms, b"EarlyChange", b"EarlyChange"))
                .and_then(|object| object.as_i64().ok())
                .unwrap_or(1);
            unpack_lzw(input, early != 0, sink);
            Ok(())
        }
        Format::RunLength => {
            unpack_run_lengths(input, sink);
            Ok(())
        }
        Format::AsciiHex | Format::Ascii85 => {
            let decode = if format == Format::AsciiHex {
                ascii_hex
            } else {
                ascii_85
            };
            let output = decode(input, MAX_STAGE_BYTES).map_err(|_| DAMAGED)?;
            if output.len() > MAX_STAGE_BYTES {
                return Err(TOO_COMPLEX);
            }
            sink(&output);
            Ok(())
        }
        // A picture format before another filter.
        Format::Jpeg | Format::Jpeg2000 | Format::Fax | Format::Jbig2 => Err(UNSUPPORTED),
    }
}

/// Inflates zlib data. The checksum at the end is not compared, as in viewers.
fn inflate(input: &[u8], sink: &mut dyn FnMut(&[u8]) -> bool) -> Check {
    let (&[method, flags], mut input) = input.split_first_chunk::<2>().ok_or(DAMAGED)?;
    if method & 0x0F != 8 || u16::from_be_bytes([method, flags]) % 31 != 0 || flags & 0x20 != 0 {
        return Err(DAMAGED);
    }
    let mut decoder = Decompress::new(false);
    let mut output = vec![0u8; CHUNK_BYTES];
    loop {
        let (read, written) = (decoder.total_in(), decoder.total_out());
        let status = decoder.decompress(input, &mut output, FlushDecompress::None);
        let read = (decoder.total_in() - read) as usize;
        let written = (decoder.total_out() - written) as usize;
        input = &input[read.min(input.len())..];
        if written > 0 && !sink(&output[..written.min(CHUNK_BYTES)]) {
            return Ok(());
        }
        match status {
            Ok(Status::StreamEnd) | Err(_) => return Ok(()),
            Ok(_) if read == 0 && written == 0 => return Ok(()),
            Ok(_) => {}
        }
    }
}

fn unpack_lzw(mut input: &[u8], early_change: bool, sink: &mut dyn FnMut(&[u8]) -> bool) {
    let mut decoder = if early_change {
        weezl::decode::Decoder::with_tiff_size_switch(BitOrder::Msb, 8)
    } else {
        weezl::decode::Decoder::new(BitOrder::Msb, 8)
    };
    let mut output = vec![0u8; CHUNK_BYTES];
    loop {
        let result = decoder.decode_bytes(input, &mut output);
        input = &input[result.consumed_in.min(input.len())..];
        let written = result.consumed_out.min(CHUNK_BYTES);
        if written > 0 && !sink(&output[..written]) {
            return;
        }
        match result.status {
            Ok(LzwStatus::Done) | Err(_) => return,
            Ok(_) if result.consumed_in == 0 && written == 0 => return,
            Ok(_) => {}
        }
    }
}

fn unpack_run_lengths(mut input: &[u8], sink: &mut dyn FnMut(&[u8]) -> bool) {
    while let Some((&length, rest)) = input.split_first() {
        let more = match length {
            128 => return,
            0..=127 => {
                let (literal, rest) = rest.split_at(rest.len().min(usize::from(length) + 1));
                input = rest;
                sink(literal)
            }
            _ => {
                let Some((&value, rest)) = rest.split_first() else {
                    return;
                };
                input = rest;
                sink(&[value; 128][..257 - usize::from(length)])
            }
        };
        if !more {
            return;
        }
    }
}

/// Counts sample bytes as they are decoded.
struct SampleCount {
    needed: u64,
    decoded: u64,
    /// Bytes from one row to the next where each row starts with a byte that
    /// names its PNG filter; `None` without such rows.
    png_stride: Option<u64>,
}

impl SampleCount {
    fn new(
        document: &Document,
        format: Format,
        parms: Option<&Dictionary>,
        needed: u64,
    ) -> Check<Self> {
        let number = |key: &[u8], default: i64| {
            parms
                .and_then(|parms| get(document, parms, key, key))
                .and_then(|object| object.as_i64().ok())
                .unwrap_or(default)
        };
        let predictor = if matches!(format, Format::Flate | Format::Lzw) {
            number(b"Predictor", 1)
        } else {
            1
        };
        let png_stride = match predictor {
            ..=2 => None,
            10..=15 => {
                let colors = number(b"Colors", 1);
                let bits = number(b"BitsPerComponent", 8);
                let columns = number(b"Columns", 1);
                if !(1..=32).contains(&colors)
                    || !matches!(bits, 1 | 2 | 4 | 8 | 16)
                    || !(1..=MAX_DRAWN_PIXELS as i64).contains(&columns)
                {
                    return Err(UNSUPPORTED);
                }
                Some(((columns * colors * bits) as u64).div_ceil(8) + 1)
            }
            _ => return Err(UNSUPPORTED),
        };
        Ok(Self {
            needed,
            decoded: 0,
            png_stride,
        })
    }

    /// Counts a piece; `false` when there is enough, or at a row whose PNG
    /// filter does not exist.
    fn add(&mut self, chunk: &[u8]) -> bool {
        if let Some(stride) = self.png_stride {
            let mut row = (stride - self.decoded % stride) % stride;
            while let Some(filter) = usize::try_from(row).ok().and_then(|row| chunk.get(row)) {
                if *filter > 4 {
                    self.decoded += row;
                    return false;
                }
                row += stride;
            }
        }
        self.decoded += chunk.len() as u64;
        self.samples() < self.needed
    }

    fn samples(&self) -> u64 {
        match self.png_stride {
            None => self.decoded,
            Some(stride) => {
                self.decoded / stride * (stride - 1) + (self.decoded % stride).saturating_sub(1)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Fax
// ---------------------------------------------------------------------------

/// Zero bytes after the data, so that its last codes can still be looked up.
/// No code is all zeros, so they never add a row.
const FAX_PADDING: usize = 4;

/// Rows of Group 4 data, or `None` when it uses an extension.
fn group_4_rows(data: &[u8], columns: u16, max_rows: u64) -> Option<u64> {
    // A row never needs more than 6 bits for each pixel. Broken data could
    // otherwise make one row as long as the file, and as large in memory.
    let row_bytes = usize::from(columns) + 64;
    let left = Cell::new(row_bytes);
    let bytes = data
        .iter()
        .copied()
        .chain(std::iter::repeat_n(0, FAX_PADDING))
        .map(|byte| match left.get().checked_sub(1) {
            Some(rest) => {
                left.set(rest);
                Ok(byte)
            }
            None => Err(()),
        });
    let Ok(mut decoder) = Group4Decoder::new(bytes, columns) else {
        return Some(0);
    };
    let mut rows = 0u64;
    while rows <= max_rows {
        left.set(row_bytes);
        match decoder.advance() {
            Ok(DecodeStatus::Incomplete) => rows += 1,
            Err(DecodeError::Unsupported) => return None,
            Ok(DecodeStatus::End) | Err(_) => break,
        }
    }
    Some(rows)
}

/// The end of a line in Group 3 data: eleven zeros and a one.
const LINE_END: u16 = 1;

/// Rows of one-dimensional Group 3 data, with or without line ends. The
/// crate's own Group 3 decoder needs a line end after every row, so the rows
/// are followed here with its code tables.
fn group_3_rows(data: &[u8], columns: u64, byte_align: bool, max_rows: u64) -> u64 {
    let bytes = data
        .iter()
        .copied()
        .chain(std::iter::repeat_n(0, FAX_PADDING))
        .map(Ok::<u8, Infallible>);
    let Ok(mut reader) = ByteReader::new(bytes);
    let mut rows = 0u64;
    while rows <= max_rows {
        if byte_align {
            let fill = reader.bits_to_byte_boundary();
            let Ok(()) = reader.consume(fill);
        }
        let mut line_ends = 0;
        while let Some(bits @ (0 | LINE_END)) = reader.peek(12) {
            // Zeros before a line end only fill.
            let Ok(()) = reader.consume(if bits == LINE_END { 12 } else { 1 });
            line_ends += u32::from(bits == LINE_END);
        }
        if line_ends > 1 {
            // Several line ends in a row end the data.
            break;
        }
        let pixels = group_3_row(&mut reader, columns);
        if pixels >= columns {
            rows += 1;
            continue;
        }
        // A broken row: go on after the next line end, as viewers do.
        loop {
            match reader.peek(12) {
                None => return rows,
                Some(LINE_END) => break,
                Some(_) => {
                    let Ok(()) = reader.consume(1);
                }
            }
        }
        rows += u64::from(pixels > 0);
    }
    rows
}

/// Follows the runs of one row; fewer pixels than `columns` when it breaks off.
fn group_3_row(reader: &mut impl BitReader, columns: u64) -> u64 {
    let mut pixels = 0u64;
    let mut white = true;
    while pixels < columns {
        loop {
            // Nine zeros start no run: a line end comes.
            if reader.peek(9) == Some(0) {
                return pixels;
            }
            let run = if white {
                maps::white::decode(reader)
            } else {
                maps::black::decode(reader)
            };
            let Some(run) = run else {
                return pixels;
            };
            pixels += u64::from(run);
            if run < 64 {
                break;
            }
        }
        white = !white;
    }
    pixels
}

/// Rows of Group 3 data, counted by the line ends between them; no other code
/// holds eleven zeros. This is the only count for mixed one- and
/// two-dimensional data, which the crate cannot follow. `None` for data that
/// has no line ends and does not promise any.
fn rows_between_line_ends(data: &[u8], promised: bool, max_rows: u64) -> Option<u64> {
    let mut rows = 0u64;
    let mut zeros = 0u64;
    let mut position = 0u64;
    let mut line_end = None;
    let mut last_one = 0u64;
    'data: for byte in data {
        for bit in (0..8).rev() {
            position += 1;
            if byte >> bit & 1 == 0 {
                zeros += 1;
                continue;
            }
            if zeros >= 11 {
                // A row lies before this line end, unless only the tag bit of
                // the line end before it does.
                let row = match line_end {
                    None => position - zeros > 1,
                    Some(before) => position - before > 13,
                };
                rows += u64::from(row);
                if rows > max_rows {
                    break 'data;
                }
                line_end = Some(position);
            }
            zeros = 0;
            last_one = position;
        }
    }
    // The last row has no line end after it.
    rows += u64::from(line_end.is_some_and(|line_end| last_one > line_end + 1));
    (promised || rows > 1).then_some(rows)
}

// ---------------------------------------------------------------------------
// JPEG
// ---------------------------------------------------------------------------

fn be_u16(bytes: &[u8], at: usize) -> Option<u16> {
    let bytes = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// What the markers of a JPEG say.
pub(crate) struct JpegFacts {
    /// The frame marker, which names the kind of JPEG.
    frame: u8,
    pub(crate) width: u32,
    /// 0 when the data gives no height.
    pub(crate) height: u32,
    /// Horizontal and vertical sampling of each component.
    sampling: Vec<(u32, u32)>,
    /// Bytes of picture data in all scans.
    scan_bytes: u64,
    /// The end marker is there.
    ended: bool,
}

impl JpegFacts {
    /// Whether there is picture data, and an end to it.
    pub(crate) fn has_picture(&self) -> bool {
        self.scan_bytes > 0 && self.ended
    }

    /// The least bytes the picture data can take: every 8 x 8 block needs at
    /// least one bit, and two when it is stored in one go.
    fn least_scan_bytes(&self) -> u64 {
        let widest = self.sampling.iter().map(|s| s.0).max().unwrap_or(1).max(1);
        let tallest = self.sampling.iter().map(|s| s.1).max().unwrap_or(1).max(1);
        let blocks: u64 = self
            .sampling
            .iter()
            .map(|(across, down)| {
                let across = u64::from(self.width) * u64::from(*across) / u64::from(widest) / 8;
                let down = u64::from(self.height) * u64::from(*down) / u64::from(tallest) / 8;
                across * down
            })
            .sum();
        let bits = if self.frame == 0xC2 { 1 } else { 2 };
        blocks * bits / 8
    }
}

/// Follows the markers of a JPEG; `None` without a frame.
pub(crate) fn jpeg_facts(bytes: &[u8]) -> Option<JpegFacts> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut at = 2usize;
    let mut facts: Option<JpegFacts> = None;
    while let Some(marker) = next_jpeg_marker(bytes, &mut at) {
        match marker {
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 => {
                if let Some(facts) = &mut facts {
                    facts.ended = true;
                }
                break;
            }
            _ => {}
        }
        let Some(length) = be_u16(bytes, at).map(usize::from).filter(|n| *n >= 2) else {
            break;
        };
        let Some(segment) = bytes.get(at + 2..at + length) else {
            break;
        };
        at += length;
        match marker {
            0xC4 | 0xC8 | 0xCC => {}
            0xC0..=0xCF if facts.is_none() => {
                let height = u32::from(be_u16(segment, 1)?);
                let width = u32::from(be_u16(segment, 3)?);
                if width == 0 {
                    return None;
                }
                facts = Some(JpegFacts {
                    frame: marker,
                    width,
                    height,
                    sampling: segment
                        .get(6..)
                        .unwrap_or_default()
                        .chunks_exact(3)
                        .map(|part| (u32::from(part[1] >> 4), u32::from(part[1] & 15)))
                        .collect(),
                    scan_bytes: 0,
                    ended: false,
                });
            }
            0xDA => {
                let facts = facts.as_mut()?;
                let start = at;
                skip_jpeg_scan(bytes, &mut at);
                facts.scan_bytes += (at - start) as u64;
            }
            // The height, when the frame leaves it open.
            0xDC => {
                if let (Some(facts), Some(height)) = (&mut facts, be_u16(segment, 0))
                    && facts.height == 0
                {
                    facts.height = u32::from(height);
                }
            }
            _ => {}
        }
    }
    facts
}

/// The next marker at or after `at`, which moves past it.
fn next_jpeg_marker(bytes: &[u8], at: &mut usize) -> Option<u8> {
    loop {
        *at += bytes.get(*at..)?.iter().position(|byte| *byte == 0xFF)?;
        while bytes.get(*at) == Some(&0xFF) {
            *at += 1;
        }
        let marker = *bytes.get(*at)?;
        *at += 1;
        if marker != 0 {
            return Some(marker);
        }
    }
}

/// Moves to the marker that ends a scan, or to the end of the bytes.
fn skip_jpeg_scan(bytes: &[u8], at: &mut usize) {
    while let Some(offset) = bytes
        .get(*at..)
        .and_then(|rest| rest.iter().position(|byte| *byte == 0xFF))
    {
        *at += offset;
        let mut next = *at + 1;
        while bytes.get(next) == Some(&0xFF) {
            next += 1;
        }
        match bytes.get(next) {
            None => break,
            // Tables, the next scan, a height, notes or the end.
            Some(0xC4 | 0xD9..=0xDD | 0xE0..=0xEF | 0xFE) => return,
            // A data byte of 0xFF, a restart, or a broken code.
            Some(_) => *at = next + 1,
        }
    }
    *at = bytes.len();
}

fn check_jpeg(data: &[u8]) -> Check {
    // Viewers skip what is before the start marker.
    let start = data
        .windows(2)
        .position(|pair| pair == [0xFF, 0xD8])
        .ok_or(DAMAGED)?;
    let facts = jpeg_facts(&data[start..]).ok_or(DAMAGED)?;
    if !matches!(facts.frame, 0xC0..=0xC2) {
        // Lossless, hierarchical and arithmetic-coded JPEG.
        return Err(UNSUPPORTED);
    }
    drawable(u64::from(facts.width), u64::from(facts.height))?;
    if facts.sampling.is_empty() || facts.sampling.iter().any(|s| s.0 == 0 || s.1 == 0) {
        return Err(DAMAGED);
    }
    if !facts.has_picture() {
        return Err(DAMAGED);
    }
    whole(facts.scan_bytes, facts.least_scan_bytes())
}

// ---------------------------------------------------------------------------
// JPEG 2000
// ---------------------------------------------------------------------------

/// The size of the picture and the number of its tiles.
fn jpeg_2000_tiles(segment: &[u8]) -> Check<usize> {
    let number = |at: usize| be_u32(segment, at).map(u64::from).ok_or(DAMAGED);
    let (right, bottom) = (number(2)?, number(6)?);
    let (left, top) = (number(10)?, number(14)?);
    let (tile_width, tile_height) = (number(18)?, number(22)?);
    let (tile_left, tile_top) = (number(26)?, number(30)?);
    let components = u64::from(be_u16(segment, 34).ok_or(DAMAGED)?);
    let width = right.saturating_sub(left);
    let height = bottom.saturating_sub(top);
    drawable(width, height)?;
    if width * height * components > 4 * MAX_DRAWN_PIXELS {
        return Err(TOO_COMPLEX);
    }
    if components == 0 || tile_width == 0 || tile_height == 0 || tile_left > left || tile_top > top
    {
        return Err(DAMAGED);
    }
    let across = (right - tile_left).div_ceil(tile_width);
    let down = (bottom - tile_top).div_ceil(tile_height);
    // Tiles are numbered with 16 bits.
    match across.saturating_mul(down) {
        tiles @ 1..=65_535 => Ok(tiles as usize),
        _ => Err(DAMAGED),
    }
}

/// The codestream inside a JP2 file.
fn jp2_codestream(data: &[u8]) -> Option<&[u8]> {
    if data.get(4..8) != Some(b"jP  ") {
        return None;
    }
    let mut at = 0usize;
    loop {
        let kind = data.get(at.checked_add(4)?..at.checked_add(8)?)?;
        let (header, length) = match be_u32(data, at)? {
            0 => (8, data.len() - at),
            1 => {
                if be_u32(data, at + 8)? != 0 {
                    // Longer than any file read here.
                    (16, data.len() - at)
                } else {
                    (16, be_u32(data, at + 12)? as usize)
                }
            }
            length => (8, length as usize),
        };
        if length < header {
            return None;
        }
        let end = at.saturating_add(length).min(data.len());
        if kind == b"jp2c" {
            return data.get(at + header..end);
        }
        at = end;
    }
}

/// Follows the tile parts of a JPEG 2000 picture to the end of its data.
fn check_jpeg_2000(data: &[u8]) -> Check {
    const TILE_PART: u16 = 0xFF90;
    const END: u16 = 0xFFD9;
    let stream = if data.starts_with(&[0xFF, 0x4F]) {
        data
    } else {
        jp2_codestream(data).ok_or(DAMAGED)?
    };
    if !stream.starts_with(&[0xFF, 0x4F]) {
        return Err(DAMAGED);
    }
    let mut at = 2usize;
    let mut tiles = None;
    loop {
        let marker = be_u16(stream, at).ok_or(DAMAGED)?;
        if marker == TILE_PART {
            break;
        }
        let length = usize::from(be_u16(stream, at + 2).ok_or(DAMAGED)?);
        let segment = stream.get(at + 4..at + 2 + length).ok_or(DAMAGED)?;
        if marker == 0xFF51 {
            tiles = Some(jpeg_2000_tiles(segment)?);
        }
        at += 2 + length;
    }
    let tiles = tiles.ok_or(DAMAGED)?;
    // For each tile: its parts so far, and how many it says it has (0 when it
    // does not say).
    let mut parts = vec![(0u16, 0u8); tiles];
    let mut ended = false;
    loop {
        match be_u16(stream, at) {
            Some(TILE_PART) => {}
            marker => {
                ended = marker == Some(END);
                break;
            }
        }
        let (Some(tile), Some(length), Some(announced)) = (
            be_u16(stream, at + 4),
            be_u32(stream, at + 6),
            stream.get(at + 11),
        ) else {
            break;
        };
        let end = if length == 0 {
            // The part runs to the end marker, the last thing in the data.
            let last = stream
                .iter()
                .rposition(|byte| !matches!(byte, 0 | b'\r' | b'\n'))
                .map_or(0, |last| last + 1);
            ended = last >= at + 14 && stream[..last].ends_with(&[0xFF, 0xD9]);
            if !ended {
                break;
            }
            last
        } else if length < 14 {
            return Err(DAMAGED);
        } else {
            match at.checked_add(length as usize) {
                Some(end) if end <= stream.len() => end,
                _ => break,
            }
        };
        let part = parts.get_mut(usize::from(tile)).ok_or(DAMAGED)?;
        part.0 = part.0.saturating_add(1);
        part.1 = part.1.max(*announced);
        at = end;
        if ended {
            break;
        }
    }
    // Some writers announce a wrong number of parts, so it counts only when
    // the end marker is missing.
    let there = parts
        .iter()
        .filter(|(seen, announced)| *seen > 0 && (ended || *seen >= u16::from(*announced)))
        .count();
    whole(there as u64, tiles as u64)
}

// ---------------------------------------------------------------------------
// JBIG2
// ---------------------------------------------------------------------------

struct Jbig2Page {
    width: u32,
    height: u32,
    operator: u8,
    /// Regions may choose their own operator.
    operator_open: bool,
}

/// What the segments of a JBIG2 picture have said so far.
#[derive(Default)]
struct Jbig2 {
    /// The kind of each segment, by its number.
    segments: BTreeMap<u32, u8>,
    count: usize,
    page: Option<Jbig2Page>,
    /// Pixels of all regions.
    region_pixels: u64,
}

fn check_jbig2(globals: Option<&[u8]>, data: &[u8], width: u32, height: u32) -> Check {
    let mut picture = Jbig2::default();
    if let Some(globals) = globals {
        picture.read(globals)?;
    }
    picture.read(data)?;
    let page = picture.page.ok_or(DAMAGED)?;
    whole(
        u64::from(page.width.div_ceil(8)) * u64::from(page.height),
        u64::from(width.div_ceil(8)) * u64::from(height),
    )
}

impl Jbig2 {
    /// Reads segments one after the other, as they are stored in a PDF.
    fn read(&mut self, data: &[u8]) -> Check {
        const UNKNOWN_LENGTH: u32 = u32::MAX;
        // Zeros and line breaks after the last segment are only padding.
        let filled = data
            .iter()
            .rposition(|byte| !matches!(byte, 0 | b'\r' | b'\n'))
            .map_or(0, |last| last + 1);
        let mut at = 0usize;
        while at < filled {
            self.count += 1;
            if self.count > MAX_JBIG2_SEGMENTS {
                return Err(TOO_COMPLEX);
            }
            let number = be_u32(data, at).ok_or(DAMAGED)?;
            let flags = *data.get(at + 4).ok_or(DAMAGED)?;
            let kind = flags & 63;
            at += 5;
            // How many segments this one refers to, then one bit for each.
            let references = match data.get(at).ok_or(DAMAGED)? >> 5 {
                count @ 0..=4 => {
                    at += 1;
                    usize::from(count)
                }
                7 => {
                    let count = (be_u32(data, at).ok_or(DAMAGED)? & 0x1FFF_FFFF) as usize;
                    at += 4 + (count + 1).div_ceil(8);
                    count
                }
                _ => return Err(DAMAGED),
            };
            if references > MAX_JBIG2_SEGMENTS {
                return Err(TOO_COMPLEX);
            }
            let size = match number {
                0..=256 => 1,
                257..=65_536 => 2,
                _ => 4,
            };
            let end = references
                .checked_mul(size)
                .and_then(|length| at.checked_add(length))
                .ok_or(DAMAGED)?;
            let referred: Vec<Option<u8>> = data
                .get(at..end)
                .ok_or(DAMAGED)?
                .chunks_exact(size)
                .map(|number| {
                    let number = number
                        .iter()
                        .fold(0u32, |number, byte| number << 8 | u32::from(*byte));
                    self.segments.get(&number).copied()
                })
                .collect();
            at = end + if flags & 0x40 != 0 { 4 } else { 1 };
            let length = be_u32(data, at).ok_or(DAMAGED)?;
            at += 4;
            let rest = data.get(at..).ok_or(DAMAGED)?;
            let length = if length == UNKNOWN_LENGTH {
                if kind != 38 {
                    return Err(DAMAGED);
                }
                open_region_length(rest).ok_or(DAMAGED)?
            } else {
                length as usize
            };
            let body = rest.get(..length).ok_or(DAMAGED)?;
            self.segment(kind, &referred, body)?;
            self.segments.insert(number, kind);
            at += length;
            if kind == 51 {
                break;
            }
        }
        Ok(())
    }

    /// Checks one complete segment. `referred` has the kind of each segment it
    /// refers to, `None` for one that is not there.
    fn segment(&mut self, kind: u8, referred: &[Option<u8>], body: &[u8]) -> Check {
        const SYMBOLS: u8 = 0;
        const PATTERNS: u8 = 16;
        let needs = |wanted: u8| {
            if referred.contains(&None) || !referred.contains(&Some(wanted)) {
                Err(DAMAGED)
            } else {
                Ok(())
            }
        };
        let byte = |at: usize| body.get(at).copied().ok_or(DAMAGED);
        let short = |at: usize| be_u16(body, at).ok_or(DAMAGED);
        let long = |at: usize| be_u32(body, at).ok_or(DAMAGED);
        match kind {
            // Shared symbols.
            0 => {
                if referred.contains(&None) {
                    return Err(DAMAGED);
                }
                let flags = short(0)?;
                let (huffman, refined) = (flags & 1 != 0, flags & 2 != 0);
                if huffman && refined {
                    return Err(UNSUPPORTED);
                }
                let mut at = 2;
                if !huffman {
                    at += if flags >> 10 & 3 == 0 { 8 } else { 2 };
                }
                if refined && flags >> 12 & 1 == 0 {
                    at += 4;
                }
                if long(at)?.max(long(at + 4)?) > MAX_JBIG2_SYMBOLS {
                    return Err(TOO_COMPLEX);
                }
            }
            // Text: symbols put in their places.
            6 | 7 => {
                self.region(body)?;
                let flags = short(17)?;
                let (huffman, refined) = (flags & 1 != 0, flags & 2 != 0);
                if (huffman && refined) || !matches!(flags >> 7 & 3, 0 | 2) {
                    return Err(UNSUPPORTED);
                }
                let mut at = 19;
                if huffman {
                    at += 2;
                }
                if refined && flags >> 15 == 0 {
                    at += 4;
                }
                let placed = long(at)?;
                if placed > MAX_JBIG2_PLACED_SYMBOLS {
                    return Err(TOO_COMPLEX);
                }
                if placed > 0 {
                    needs(SYMBOLS)?;
                }
            }
            // Patterns for halftones.
            16 => {
                let (width, height) = (byte(1)?, byte(2)?);
                let patterns = u64::from(long(3)?) + 1;
                drawable(u64::from(width) * patterns, u64::from(height))?;
            }
            // Halftones.
            22 | 23 => {
                self.region(body)?;
                let flags = byte(17)?;
                if flags & 8 != 0 || flags >> 4 & 7 != 0 {
                    return Err(UNSUPPORTED);
                }
                let cells = u64::from(long(18)?).saturating_mul(u64::from(long(22)?));
                if cells > MAX_DRAWN_PIXELS {
                    return Err(TOO_COMPLEX);
                }
                needs(PATTERNS)?;
            }
            // Plain pixels.
            38 | 39 => {
                self.region(body)?;
                byte(17)?;
            }
            // The page.
            48 => {
                let (width, height) = (long(0)?, long(4)?);
                if height == u32::MAX {
                    // Left open: the viewer library then draws nothing.
                    return Err(UNSUPPORTED);
                }
                drawable(u64::from(width), u64::from(height))?;
                let flags = byte(16)?;
                self.page = Some(Jbig2Page {
                    width,
                    height,
                    operator: flags >> 3 & 3,
                    operator_open: flags & 64 != 0,
                });
            }
            // The end of a page, stripe or file, code tables and notes.
            49 | 50 | 51 | 53 | 62 => {}
            // The viewer library stops at any other kind.
            _ => return Err(UNSUPPORTED),
        }
        Ok(())
    }

    /// Checks the size and place that every region starts with.
    fn region(&mut self, body: &[u8]) -> Check {
        let page = self.page.as_ref().ok_or(DAMAGED)?;
        let width = u64::from(be_u32(body, 0).ok_or(DAMAGED)?);
        let height = u64::from(be_u32(body, 4).ok_or(DAMAGED)?);
        let own = body.get(16).ok_or(DAMAGED)? & 7;
        let pixels = width.saturating_mul(height);
        self.region_pixels = self.region_pixels.saturating_add(pixels);
        if pixels > MAX_DRAWN_PIXELS || self.region_pixels > 4 * MAX_DRAWN_PIXELS {
            return Err(TOO_COMPLEX);
        }
        let operator = if page.operator_open {
            own
        } else {
            page.operator
        };
        // The viewer library knows only OR and XOR.
        if matches!(operator, 0 | 2) {
            Ok(())
        } else {
            Err(UNSUPPORTED)
        }
    }
}

/// The length of a region of plain pixels that does not say it. It ends with a
/// marker and its number of rows, which viewers expect to be the height at its
/// start.
fn open_region_length(body: &[u8]) -> Option<usize> {
    const HEADER: usize = 18;
    let marker = if body.get(17)? & 1 != 0 {
        [0x00, 0x00]
    } else {
        [0xFF, 0xAC]
    };
    let mut end = [0u8; 6];
    end[..2].copy_from_slice(&marker);
    end[2..].copy_from_slice(body.get(4..8)?);
    body.get(HEADER..)?
        .windows(end.len())
        .position(|window| window == end)
        .map(|position| HEADER + position + end.len())
}
