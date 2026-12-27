//! Zone 1 — CFF font programs cut down to the glyphs a document draws.
//!
//! [`CffFont::reduce`] writes a new program that holds the asked glyphs in the
//! asked order, behind an empty glyph 0. Every glyph is run once: calls of
//! shared parts are replaced by what the parts do, and every operator is
//! written again with its operands. Hints stay. Names, tables and offsets are
//! made new, so the same glyphs always give the same bytes.
//!
//! Font programs are untrusted: every read is bounded, and [`Work`] counts all
//! steps.

use std::collections::{BTreeMap, BTreeSet};

use crate::redact_glyph_names::{STANDARD_STRING_COUNT, standard_code_string, standard_string};
use crate::redact_outline::{FontMatrix, Outline, Pen, USUAL_MATRIX, Work, join};
use crate::redact_truetype::{Reduced, Refusal};

const MALFORMED: Refusal = "its CFF program is damaged";
const TOO_COMPLEX: Refusal = "its CFF program is too complex";
const UNUSUAL: Refusal = "its CFF program has unusual parts";

/// Longest glyph written.
const MAX_GLYPH_BYTES: usize = 65_535;
/// Most operands of an operator, and deepest nesting of shared parts.
const MAX_OPERANDS: usize = 48;
const MAX_CALL_DEPTH: usize = 10;

/// Operators of the font's own dictionary. Those of two bytes start with 12.
mod top {
    pub(super) const FONT_BBOX: u16 = 5;
    pub(super) const CHARSET: u16 = 15;
    pub(super) const ENCODING: u16 = 16;
    pub(super) const CHAR_STRINGS: u16 = 17;
    pub(super) const PRIVATE: u16 = 18;
    pub(super) const PAINT_TYPE: u16 = 0x0C05;
    pub(super) const CHAR_STRING_TYPE: u16 = 0x0C06;
    pub(super) const FONT_MATRIX: u16 = 0x0C07;
    /// Registry, ordering and supplement; a font with it is CID-keyed.
    pub(super) const ROS: u16 = 0x0C1E;
    pub(super) const CID_COUNT: u16 = 0x0C22;
    pub(super) const FD_ARRAY: u16 = 0x0C24;
    pub(super) const FD_SELECT: u16 = 0x0C25;
}

/// Operators of a private dictionary.
mod private {
    pub(super) const SUBRS: u16 = 19;
    pub(super) const DEFAULT_WIDTH: u16 = 20;
    pub(super) const NOMINAL_WIDTH: u16 = 21;
    /// Zones and stem widths for hinting. They belong to the whole font.
    pub(super) const HINTS: [u16; 14] = [
        6, 7, 8, 9, 10, 11, 0x0C09, 0x0C0A, 0x0C0B, 0x0C0C, 0x0C0D, 0x0C0E, 0x0C11, 0x0C12,
    ];
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

/// A list of byte strings.
#[derive(Clone, Copy, Default)]
struct Index<'a> {
    count: usize,
    offset_size: usize,
    offsets: &'a [u8],
    data: &'a [u8],
}

impl<'a> Index<'a> {
    /// The list at `start`, and where it ends.
    fn read(font: &'a [u8], start: usize) -> Option<(Self, usize)> {
        let count = usize::from(u16_at(font, start)?);
        if count == 0 {
            return Some((Self::default(), start + 2));
        }
        let offset_size = usize::from(*font.get(start + 2)?);
        if !(1..=4).contains(&offset_size) {
            return None;
        }
        let data_start = start + 3 + (count + 1) * offset_size;
        let mut index = Self {
            count,
            offset_size,
            offsets: font.get(start + 3..data_start)?,
            data: &[],
        };
        let end = data_start.checked_add(index.offset(count)?)?;
        index.data = font.get(data_start..end)?;
        Some((index, end))
    }

    /// Offsets in a file count from one.
    fn offset(&self, item: usize) -> Option<usize> {
        let bytes = self
            .offsets
            .get(item * self.offset_size..(item + 1) * self.offset_size)?;
        let offset = bytes
            .iter()
            .fold(0, |all, byte| all << 8 | u32::from(*byte));
        usize::try_from(offset).ok()?.checked_sub(1)
    }

    fn get(&self, item: usize) -> Option<&'a [u8]> {
        if item >= self.count {
            return None;
        }
        self.data.get(self.offset(item)?..self.offset(item + 1)?)
    }

    /// The part that a glyph calls by `number`. Numbers are stored less a bias,
    /// to keep them short.
    fn called(&self, number: f64) -> Option<&'a [u8]> {
        let bias = match self.count {
            0..1240 => 107.0,
            1240..33_900 => 1131.0,
            _ => 32_768.0,
        };
        let item = number + bias;
        if item < 0.0 || item.fract() != 0.0 {
            return None;
        }
        self.get(item as usize)
    }
}

type Dict = BTreeMap<u16, Vec<f64>>;

fn read_dict(data: &[u8]) -> Option<Dict> {
    let mut dict = Dict::new();
    let mut operands = Vec::new();
    let mut offset = 0;
    while let Some(byte) = data.get(offset).copied() {
        offset += 1;
        let mut next = || {
            let byte = data.get(offset).copied();
            offset += 1;
            byte
        };
        let value = match byte {
            0..=21 => {
                let operator = match byte {
                    12 => 0x0C00 | u16::from(next()?),
                    _ => u16::from(byte),
                };
                dict.insert(operator, std::mem::take(&mut operands));
                continue;
            }
            28 => f64::from(i16::from_be_bytes([next()?, next()?])),
            29 => f64::from(i32::from_be_bytes([next()?, next()?, next()?, next()?])),
            30 => {
                let mut text = String::new();
                'number: loop {
                    let pair = next()?;
                    for digit in [pair >> 4, pair & 15] {
                        match digit {
                            0..=9 => text.push(char::from(b'0' + digit)),
                            10 => text.push('.'),
                            11 => text.push('E'),
                            12 => text.push_str("E-"),
                            14 => text.push('-'),
                            15 => break 'number,
                            _ => return None,
                        }
                    }
                }
                text.parse::<f64>().ok().filter(|value| value.is_finite())?
            }
            32..=246 => f64::from(byte) - 139.0,
            247..=250 => (f64::from(byte) - 247.0) * 256.0 + f64::from(next()?) + 108.0,
            251..=254 => -(f64::from(byte) - 251.0) * 256.0 - f64::from(next()?) - 108.0,
            _ => return None,
        };
        if operands.len() >= MAX_OPERANDS {
            return None;
        }
        operands.push(value);
    }
    Some(dict)
}

/// A single number of a dictionary, or `default` when it is not there.
fn number_in(dict: &Dict, operator: u16, default: f64) -> Option<f64> {
    match dict.get(&operator).map(Vec::as_slice) {
        None => Some(default),
        Some([value]) => Some(*value),
        Some(_) => None,
    }
}

fn offset_of(value: f64) -> Option<usize> {
    (value >= 0.0 && value.fract() == 0.0).then_some(value as usize)
}

fn offset_in(dict: &Dict, operator: u16) -> Option<usize> {
    offset_of(number_in(dict, operator, 0.0)?)
}

fn matrix_in(dict: &Dict) -> Option<Option<FontMatrix>> {
    match dict.get(&top::FONT_MATRIX) {
        None => Some(None),
        Some(values) => Some(Some(values.as_slice().try_into().ok()?)),
    }
}

/// `first` and then `second`.
fn concat(first: &FontMatrix, second: &FontMatrix) -> FontMatrix {
    let [a, b, c, d, e, f] = *first;
    let [a2, b2, c2, d2, e2, f2] = *second;
    [
        a * a2 + b * c2,
        a * b2 + b * d2,
        c * a2 + d * c2,
        c * b2 + d * d2,
        e * a2 + f * c2 + e2,
        e * b2 + f * d2 + f2,
    ]
}

/// What a group of glyphs shares. A CID-keyed font can have several.
struct Part<'a> {
    hints: Vec<(u16, Vec<f64>)>,
    default_width: f64,
    nominal_width: f64,
    subrs: Index<'a>,
    matrix: FontMatrix,
}

impl<'a> Part<'a> {
    /// `dict` names the private dictionary.
    fn read(font: &'a [u8], dict: &Dict, matrix: FontMatrix) -> Option<Self> {
        let mut part = Self {
            hints: Vec::new(),
            default_width: 0.0,
            nominal_width: 0.0,
            subrs: Index::default(),
            matrix,
        };
        let Some(place) = dict.get(&top::PRIVATE) else {
            return Some(part);
        };
        let [size, start] = place.as_slice() else {
            return None;
        };
        let (size, start) = (offset_of(*size)?, offset_of(*start)?);
        let private = read_dict(font.get(start..start.checked_add(size)?)?)?;
        part.default_width = number_in(&private, private::DEFAULT_WIDTH, 0.0)?;
        part.nominal_width = number_in(&private, private::NOMINAL_WIDTH, 0.0)?;
        if private.contains_key(&private::SUBRS) {
            let subrs = start.checked_add(offset_in(&private, private::SUBRS)?)?;
            part.subrs = Index::read(font, subrs)?.0;
        }
        for operator in private::HINTS {
            if let Some(values) = private.get(&operator) {
                part.hints.push((operator, values.clone()));
            }
        }
        Some(part)
    }
}

/// A CFF font program.
pub(crate) struct CffFont<'a> {
    global_subrs: Index<'a>,
    glyphs: Index<'a>,
    /// For every glyph the number of its name, or its character number in a
    /// CID-keyed font.
    charset: Vec<u16>,
    is_cid_keyed: bool,
    parts: Vec<Part<'a>>,
    /// The part of every glyph; empty when there is only one part.
    part_of: Vec<u8>,
    /// Names from [`STANDARD_STRING_COUNT`] on.
    strings: Index<'a>,
    /// The glyph names that the program gives to one-byte codes itself.
    codes: BTreeMap<u8, u16>,
}

impl<'a> CffFont<'a> {
    pub(crate) fn read(font: &'a [u8]) -> Result<Self, Refusal> {
        if font.first() != Some(&1) {
            return Err("its program is not a CFF font");
        }
        let start = usize::from(*font.get(2).ok_or(MALFORMED)?);
        let (names, end) = Index::read(font, start).ok_or(MALFORMED)?;
        let (dicts, end) = Index::read(font, end).ok_or(MALFORMED)?;
        let (strings, end) = Index::read(font, end).ok_or(MALFORMED)?;
        let (global_subrs, _) = Index::read(font, end).ok_or(MALFORMED)?;
        if names.count != 1 || dicts.count != 1 {
            return Err(UNUSUAL);
        }
        let dict = dicts.get(0).and_then(read_dict).ok_or(MALFORMED)?;
        if number_in(&dict, top::CHAR_STRING_TYPE, 2.0) != Some(2.0)
            || number_in(&dict, top::PAINT_TYPE, 0.0) != Some(0.0)
        {
            return Err(UNUSUAL);
        }
        let glyphs = offset_in(&dict, top::CHAR_STRINGS)
            .filter(|offset| *offset > 0)
            .and_then(|offset| Index::read(font, offset))
            .filter(|(glyphs, _)| glyphs.count > 0)
            .ok_or(MALFORMED)?
            .0;

        let mut read = Self {
            global_subrs,
            glyphs,
            charset: Vec::new(),
            is_cid_keyed: dict.contains_key(&top::ROS),
            parts: Vec::new(),
            part_of: Vec::new(),
            strings,
            codes: BTreeMap::new(),
        };
        read.read_charset(font, offset_in(&dict, top::CHARSET).ok_or(MALFORMED)?)?;
        let matrix = matrix_in(&dict).ok_or(MALFORMED)?;
        if read.is_cid_keyed {
            read.read_parts(font, &dict, matrix).ok_or(MALFORMED)?;
        } else {
            let part = Part::read(font, &dict, matrix.unwrap_or(USUAL_MATRIX));
            read.parts.push(part.ok_or(MALFORMED)?);
            let encoding = offset_in(&dict, top::ENCODING).ok_or(MALFORMED)?;
            read.read_encoding(font, encoding).ok_or(MALFORMED)?;
        }
        Ok(read)
    }

    fn read_charset(&mut self, font: &[u8], offset: usize) -> Result<(), Refusal> {
        let count = self.glyphs.count;
        if offset <= 2 {
            // The names of ISO Latin in their order. The other two are for
            // fonts with small capitals and old-style figures.
            if offset != 0 || self.is_cid_keyed || count > 229 {
                return Err(UNUSUAL);
            }
            self.charset = (0..count as u16).collect();
            return Ok(());
        }
        let mut read = || {
            let format = *font.get(offset)?;
            let mut offset = offset + 1;
            self.charset.push(0);
            while self.charset.len() < count {
                let first = u16_at(font, offset)?;
                offset += 2;
                let more = match format {
                    0 => 0,
                    1 => u16::from(*font.get(offset)?),
                    2 => u16_at(font, offset)?,
                    _ => return None,
                };
                offset += usize::from(format);
                let room = count - self.charset.len();
                let run = first..=first.checked_add(more)?;
                self.charset.extend(run.take(room));
            }
            Some(())
        };
        read().ok_or(MALFORMED)
    }

    fn read_parts(&mut self, font: &'a [u8], dict: &Dict, all: Option<FontMatrix>) -> Option<()> {
        let count = self.glyphs.count;
        let (dicts, _) = Index::read(font, offset_in(dict, top::FD_ARRAY)?)?;
        if dicts.count > 256 {
            return None;
        }
        for part in 0..dicts.count {
            let dict = read_dict(dicts.get(part)?)?;
            let matrix = match (matrix_in(&dict)?, all) {
                (Some(own), Some(all)) => concat(&own, &all),
                (Some(only), None) | (None, Some(only)) => only,
                (None, None) => USUAL_MATRIX,
            };
            self.parts.push(Part::read(font, &dict, matrix)?);
        }

        let offset = offset_in(dict, top::FD_SELECT)?;
        match font.get(offset)? {
            0 => self.part_of = font.get(offset + 1..offset + 1 + count)?.to_vec(),
            3 => {
                let ranges = usize::from(u16_at(font, offset + 1)?);
                for range in 0..ranges {
                    let record = offset + 3 + range * 3;
                    let first = usize::from(u16_at(font, record)?);
                    let end = usize::from(u16_at(font, record + 3)?).min(count);
                    if first != self.part_of.len() || end < first {
                        return None;
                    }
                    self.part_of.resize(end, *font.get(record + 2)?);
                }
            }
            _ => return None,
        }
        (self.part_of.len() == count).then_some(())
    }

    fn read_encoding(&mut self, font: &[u8], offset: usize) -> Option<()> {
        match offset {
            0 => {
                let named = |code| Some((code, standard_code_string(code)?));
                self.codes = (0..=255).filter_map(named).collect();
                return Some(());
            }
            // For small capitals; without it such a font needs an /Encoding.
            1 => return Some(()),
            _ => {}
        }
        let format = *font.get(offset)?;
        let count = usize::from(*font.get(offset + 1)?);
        let mut end = offset + 2;
        let mut glyphs = self.charset.iter().skip(1);
        for _ in 0..count {
            let first = *font.get(end)?;
            let more = match format & 0x7F {
                0 => 0,
                1 => *font.get(end + 1)?,
                _ => return None,
            };
            end += 1 + usize::from(format & 0x7F);
            for code in first..=first.checked_add(more)? {
                if let Some(name) = glyphs.next() {
                    self.codes.insert(code, *name);
                }
            }
        }
        if format & 0x80 != 0 {
            for index in 0..usize::from(*font.get(end)?) {
                let record = end + 1 + index * 3;
                let name = u16_at(font, record + 1)?;
                self.codes.insert(*font.get(record)?, name);
            }
        }
        Some(())
    }

    fn string(&self, number: u16) -> Option<&'a [u8]> {
        match number.checked_sub(STANDARD_STRING_COUNT) {
            None => standard_string(number).map(str::as_bytes),
            Some(own) => self.strings.get(usize::from(own)),
        }
    }

    /// Glyphs by name, except glyph 0; `None` for a CID-keyed font and when a
    /// name is not clear.
    pub(crate) fn names(&self) -> Option<BTreeMap<&'a [u8], u16>> {
        if self.is_cid_keyed {
            return None;
        }
        let mut names = BTreeMap::new();
        for (glyph, number) in (0..).zip(&self.charset).skip(1) {
            let name = self.string(*number)?;
            if *number != 0 && names.insert(name, glyph).is_some() {
                return None;
            }
        }
        Some(names)
    }

    /// The glyph names that the program itself gives to one-byte codes.
    pub(crate) fn encoding(&self) -> BTreeMap<u8, &'a [u8]> {
        let named = |(code, number): (&u8, &u16)| Some((*code, self.string(*number)?));
        self.codes.iter().filter_map(named).collect()
    }

    /// Glyphs by character number. When the font is not CID-keyed, the numbers
    /// are those of the glyphs.
    pub(crate) fn characters(&self) -> BTreeMap<u16, u16> {
        let glyphs = (0..=u16::MAX).take(self.glyphs.count);
        if !self.is_cid_keyed {
            return glyphs.map(|glyph| (glyph, glyph)).collect();
        }
        // The first glyph of a number counts.
        self.charset.iter().copied().zip(glyphs).rev().collect()
    }

    fn part(&self, glyph: u16) -> Option<&Part<'a>> {
        let part = match self.part_of.as_slice() {
            [] => 0,
            parts => *parts.get(usize::from(glyph))?,
        };
        self.parts.get(usize::from(part))
    }

    fn single_glyph(&self, glyph: u16, work: &mut Work) -> Result<Glyph, Refusal> {
        let code = self.glyphs.get(usize::from(glyph)).ok_or(MALFORMED)?;
        let part = self.part(glyph).ok_or(MALFORMED)?;
        let mut run = Run {
            font: self,
            subrs: &part.subrs,
            work,
            operands: Vec::with_capacity(MAX_OPERANDS),
            stems: 0,
            width: None,
            pen: Pen::default(),
            code: Vec::new(),
            accent: None,
            is_done: false,
        };
        run.run(code, 0)?;
        if !run.is_done {
            return Err(MALFORMED);
        }
        let width = match run.width {
            Some(Some(width)) => part.nominal_width + width,
            _ => part.default_width,
        };
        let mut code = Vec::with_capacity(run.code.len() + 5);
        put_operand(&mut code, width)?;
        code.extend_from_slice(&run.code);
        Ok(Glyph {
            code,
            width,
            outline: run.pen.outline,
            accent: run.accent,
        })
    }

    /// Runs a glyph. The outline of an accented one has the letters that it is
    /// made of.
    fn glyph(&self, glyph: u16, work: &mut Work) -> Result<Glyph, Refusal> {
        let mut glyph = self.single_glyph(glyph, work)?;
        let Some(accent) = glyph.accent else {
            return Ok(glyph);
        };
        for (code, [dx, dy]) in [(accent.base, [0.0, 0.0]), (accent.mark, accent.place)] {
            let part = self.single_glyph(self.accent_part(code)?.1, work)?;
            if part.accent.is_some() {
                return Err(MALFORMED);
            }
            glyph.outline.add(&part.outline, dx, dy);
        }
        Ok(glyph)
    }

    /// The name and the glyph of a part of an accented glyph.
    fn accent_part(&self, code: u8) -> Result<(u16, u16), Refusal> {
        if self.is_cid_keyed {
            return Err(MALFORMED);
        }
        let name = standard_code_string(code).ok_or(MALFORMED)?;
        let glyph = self.charset.iter().position(|number| *number == name);
        let glyph = glyph.and_then(|glyph| u16::try_from(glyph).ok());
        Ok((name, glyph.ok_or(MALFORMED)?))
    }

    pub(crate) fn is_blank(&self, glyph: u16, work: &mut Work) -> Result<bool, Refusal> {
        Ok(self.glyph(glyph, work)?.outline.is_blank())
    }

    /// The box of a glyph that draws something, in thousandths of the text size.
    pub(crate) fn bounds(&self, glyph: u16, work: &mut Work) -> Option<[f64; 4]> {
        let run = self.glyph(glyph, work).ok()?;
        run.outline.bounds(&self.part(glyph)?.matrix)
    }

    /// The box of every glyph that draws something, by character number, in
    /// thousandths of the text size. `None` when that takes too much work.
    pub(crate) fn boxes(&self, work: &mut Work) -> Option<BTreeMap<u16, [f64; 4]>> {
        let mut boxes = BTreeMap::new();
        for (character, glyph) in self.characters() {
            // A damaged glyph has no box of its own.
            let bounds = self.bounds(glyph, work);
            if work.is_used_up() {
                return None;
            }
            boxes.extend(bounds.map(|bounds| (character, bounds)));
        }
        Some(boxes)
    }
}

/// The CFF table of an OpenType font.
pub(crate) fn cff_table(font: &[u8]) -> Option<&[u8]> {
    if font.get(..4)? != b"OTTO" {
        return None;
    }
    let long = |offset: usize| {
        let high = usize::from(u16_at(font, offset)?);
        Some(high << 16 | usize::from(u16_at(font, offset + 2)?))
    };
    let record = (0..usize::from(u16_at(font, 4)?))
        .map(|index| 12 + index * 16)
        .find(|record| font.get(*record..record + 4) == Some(b"CFF "))?;
    let start = long(record + 8)?;
    font.get(start..start.checked_add(long(record + 12)?)?)
}

// ---------------------------------------------------------------------------
// Running a glyph
// ---------------------------------------------------------------------------

/// Letters that an accented glyph is made of, by their codes in
/// `StandardEncoding`.
#[derive(Clone, Copy)]
struct Accent {
    place: [f64; 2],
    base: u8,
    mark: u8,
}

struct Glyph {
    /// The glyph without calls. It starts with its width.
    code: Vec<u8>,
    width: f64,
    outline: Outline,
    accent: Option<Accent>,
}

struct Run<'r, 'a> {
    font: &'r CffFont<'a>,
    subrs: &'r Index<'a>,
    work: &'r mut Work,
    operands: Vec<f64>,
    stems: usize,
    /// Known from the first operator on; `Some(None)` is the default width.
    width: Option<Option<f64>>,
    pen: Pen,
    code: Vec<u8>,
    accent: Option<Accent>,
    is_done: bool,
}

impl Run<'_, '_> {
    fn run(&mut self, code: &[u8], depth: usize) -> Result<(), Refusal> {
        let mut offset = 0;
        while let Some(byte) = code.get(offset).copied() {
            self.work.step()?;
            offset += 1;
            let mut next = || {
                let byte = code.get(offset).copied().ok_or(MALFORMED);
                offset += 1;
                byte
            };
            let value = match byte {
                28 => f64::from(i16::from_be_bytes([next()?, next()?])),
                32..=246 => f64::from(byte) - 139.0,
                247..=250 => (f64::from(byte) - 247.0) * 256.0 + f64::from(next()?) + 108.0,
                251..=254 => -(f64::from(byte) - 251.0) * 256.0 - f64::from(next()?) - 108.0,
                255 => {
                    let value = i32::from_be_bytes([next()?, next()?, next()?, next()?]);
                    f64::from(value) / 65_536.0
                }
                10 | 29 => {
                    let number = self.operands.pop().ok_or(MALFORMED)?;
                    let list = match byte {
                        10 => self.subrs,
                        _ => &self.font.global_subrs,
                    };
                    let part = list.called(number).ok_or(MALFORMED)?;
                    if depth >= MAX_CALL_DEPTH {
                        return Err(TOO_COMPLEX);
                    }
                    self.run(part, depth + 1)?;
                    if self.is_done {
                        return Ok(());
                    }
                    continue;
                }
                11 if depth > 0 => return Ok(()),
                12 => {
                    let second = next()?;
                    self.escape(second)?;
                    continue;
                }
                19 | 20 => {
                    self.stem_hints()?;
                    self.write(&[byte])?;
                    let mask = self.stems.div_ceil(8);
                    let mask = code.get(offset..offset + mask).ok_or(MALFORMED)?;
                    self.work.steps(mask.len())?;
                    self.code.extend_from_slice(mask);
                    offset += mask.len();
                    continue;
                }
                14 => {
                    self.end()?;
                    self.is_done = true;
                    return Ok(());
                }
                _ => {
                    self.operator(byte)?;
                    self.write(&[byte])?;
                    continue;
                }
            };
            if self.operands.len() >= MAX_OPERANDS {
                return Err(MALFORMED);
            }
            self.operands.push(value);
        }
        Ok(())
    }

    /// Writes the operands and the operator, and forgets the operands.
    fn write(&mut self, operator: &[u8]) -> Result<(), Refusal> {
        for value in self.operands.drain(..) {
            put_operand(&mut self.code, value)?;
        }
        self.code.extend_from_slice(operator);
        if self.code.len() > MAX_GLYPH_BYTES {
            return Err(TOO_COMPLEX);
        }
        Ok(())
    }

    /// The first operator can have the width in front of its operands.
    fn take_width(&mut self, is_there: bool) {
        if self.width.is_none() {
            self.width = Some(is_there.then(|| self.operands.remove(0)));
        }
    }

    fn stem_hints(&mut self) -> Result<(), Refusal> {
        self.take_width(self.operands.len() % 2 == 1);
        if self.operands.len() % 2 == 1 {
            return Err(MALFORMED);
        }
        self.stems += self.operands.len() / 2;
        Ok(())
    }

    fn end(&mut self) -> Result<(), Refusal> {
        self.take_width(matches!(self.operands.len(), 1 | 5));
        match self.operands[..] {
            [] => {}
            [dx, dy, base, mark] => {
                let code = |value: f64| {
                    let is_code = (0.0..=255.0).contains(&value) && value.fract() == 0.0;
                    is_code.then_some(value as u8).ok_or(MALFORMED)
                };
                self.accent = Some(Accent {
                    place: [dx, dy],
                    base: code(base)?,
                    mark: code(mark)?,
                });
            }
            _ => return Err(MALFORMED),
        }
        self.write(&[14])
    }

    fn escape(&mut self, operator: u8) -> Result<(), Refusal> {
        if operator == 12 {
            // Division; a result has 16 binary places.
            let (Some(under), Some(over)) = (self.operands.pop(), self.operands.pop()) else {
                return Err(MALFORMED);
            };
            let value = (over / under * 65_536.0).round() / 65_536.0;
            if !value.is_finite() {
                return Err(MALFORMED);
            }
            self.operands.push(value);
            return Ok(());
        }
        let curves = match (operator, &self.operands[..]) {
            (34, &[x1, x2, y2, x3, x4, x5, x6]) => {
                [[x1, 0.0, x2, y2, x3, 0.0], [x4, 0.0, x5, -y2, x6, 0.0]]
            }
            (35, &[x1, y1, x2, y2, x3, y3, x4, y4, x5, y5, x6, y6, _]) => {
                [[x1, y1, x2, y2, x3, y3], [x4, y4, x5, y5, x6, y6]]
            }
            (36, &[x1, y1, x2, y2, x3, x4, x5, y5, x6]) => [
                [x1, y1, x2, y2, x3, 0.0],
                [x4, 0.0, x5, y5, x6, -(y1 + y2 + y5)],
            ],
            (37, &[x1, y1, x2, y2, x3, y3, x4, y4, x5, y5, last]) => {
                let (dx, dy) = (x1 + x2 + x3 + x4 + x5, y1 + y2 + y3 + y4 + y5);
                let (x6, y6) = if dx.abs() > dy.abs() {
                    (last, -dy)
                } else {
                    (-dx, last)
                };
                [[x1, y1, x2, y2, x3, y3], [x4, y4, x5, y5, x6, y6]]
            }
            (34..=37, _) => return Err(MALFORMED),
            _ => return Err(UNUSUAL),
        };
        self.needs_start()?;
        for curve in curves {
            self.pen.curve_by(curve);
        }
        self.write(&[12, operator])
    }

    fn needs_start(&self) -> Result<(), Refusal> {
        if self.pen.has_started() {
            Ok(())
        } else {
            Err(MALFORMED)
        }
    }

    /// Hints, moves, lines and curves. The operands stay for [`Self::write`].
    fn operator(&mut self, operator: u8) -> Result<(), Refusal> {
        match operator {
            1 | 3 | 18 | 23 => return self.stem_hints(),
            4 | 22 => self.take_width(self.operands.len() == 2),
            21 => self.take_width(self.operands.len() == 3),
            _ => self.needs_start()?,
        }
        let operands = &self.operands[..];
        let count = operands.len();
        let pen = &mut self.pen;
        let mut lines = |operands: &[f64]| {
            for line in operands.chunks_exact(2) {
                pen.line_by(line[0], line[1]);
            }
        };
        let is_right = match operator {
            4 | 21 | 22 => match (operator, operands) {
                (4, &[dy]) => {
                    pen.move_by(0.0, dy);
                    true
                }
                (22, &[dx]) => {
                    pen.move_by(dx, 0.0);
                    true
                }
                (21, &[dx, dy]) => {
                    pen.move_by(dx, dy);
                    true
                }
                _ => false,
            },
            5 => {
                lines(operands);
                count >= 2 && count % 2 == 0
            }
            6 | 7 => {
                let mut is_flat = operator == 6;
                for step in operands {
                    if is_flat {
                        pen.line_by(*step, 0.0);
                    } else {
                        pen.line_by(0.0, *step);
                    }
                    is_flat = !is_flat;
                }
                count >= 1
            }
            8 => {
                curves(pen, operands);
                count >= 6 && count % 6 == 0
            }
            24 if count >= 8 && count % 6 == 2 => {
                curves(pen, &operands[..count - 2]);
                pen.line_by(operands[count - 2], operands[count - 1]);
                true
            }
            25 if count >= 8 && count.is_multiple_of(2) => {
                lines(&operands[..count - 6]);
                curves(pen, &operands[count - 6..]);
                true
            }
            26 | 27 if count >= 4 && count % 4 <= 1 => {
                // Curves that start and end upright (26) or flat (27); the
                // first may start a little aside.
                let (mut aside, steps) = match operands {
                    [first, rest @ ..] if count % 4 == 1 => (*first, rest),
                    _ => (0.0, operands),
                };
                for step in steps.chunks_exact(4) {
                    let [first, x2, y2, last] = [step[0], step[1], step[2], step[3]];
                    pen.curve_by(match operator {
                        26 => [aside, first, x2, y2, 0.0, last],
                        _ => [first, aside, x2, y2, last, 0.0],
                    });
                    aside = 0.0;
                }
                true
            }
            30 | 31 if count >= 4 && count % 4 <= 1 => {
                // Curves that start upright and end flat, and the other way
                // round, in turn; the last may end a little aside.
                let mut is_flat = operator == 31;
                let curves = count / 4;
                for (index, step) in operands.chunks_exact(4).enumerate() {
                    let [first, x2, y2, last] = [step[0], step[1], step[2], step[3]];
                    let aside = if index + 1 == curves && count % 4 == 1 {
                        operands[count - 1]
                    } else {
                        0.0
                    };
                    pen.curve_by(if is_flat {
                        [first, 0.0, x2, y2, aside, last]
                    } else {
                        [0.0, first, x2, y2, last, aside]
                    });
                    is_flat = !is_flat;
                }
                true
            }
            _ => false,
        };
        if is_right { Ok(()) } else { Err(MALFORMED) }
    }
}

fn curves(pen: &mut Pen, operands: &[f64]) {
    for step in operands.chunks_exact(6) {
        pen.curve_by([step[0], step[1], step[2], step[3], step[4], step[5]]);
    }
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// An operand of a glyph, in its shortest form.
fn put_operand(out: &mut Vec<u8>, value: f64) -> Result<(), Refusal> {
    if value.fract() == 0.0 && (-32_768.0..=32_767.0).contains(&value) {
        put_integer(out, value as i32);
        return Ok(());
    }
    let fixed = (value * 65_536.0).round();
    if fixed.abs() > f64::from(i32::MAX) {
        return Err(UNUSUAL);
    }
    out.push(255);
    out.extend_from_slice(&(fixed as i32).to_be_bytes());
    Ok(())
}

/// The forms of whole numbers that glyphs and dictionaries share.
fn put_integer(out: &mut Vec<u8>, value: i32) {
    match value {
        -107..=107 => out.push((value + 139) as u8),
        108..=1131 => {
            let rest = value - 108;
            out.extend([(rest / 256 + 247) as u8, (rest % 256) as u8]);
        }
        -1131..=-108 => {
            let rest = -value - 108;
            out.extend([(rest / 256 + 251) as u8, (rest % 256) as u8]);
        }
        _ => {
            out.push(28);
            out.extend((value as i16).to_be_bytes());
        }
    }
}

fn put_operator(out: &mut Vec<u8>, operator: u16) {
    if operator >= 0x0C00 {
        out.push(12);
    }
    out.push(operator as u8);
}

/// Numbers and their operator, as in a dictionary.
fn put_entry(out: &mut Vec<u8>, operator: u16, values: &[f64]) {
    for value in values {
        if value.fract() == 0.0 && (-32_768.0..=32_767.0).contains(value) {
            put_integer(out, *value as i32);
            continue;
        }
        let mut digits: Vec<u8> = format!("{value}")
            .bytes()
            .map(|byte| match byte {
                b'.' => 10,
                b'-' => 14,
                digit => digit - b'0',
            })
            .collect();
        digits.push(15);
        if digits.len() % 2 == 1 {
            digits.push(15);
        }
        out.push(30);
        out.extend(digits.chunks(2).map(|pair| pair[0] << 4 | pair[1]));
    }
    put_operator(out, operator);
}

/// Offsets that always take the same room, so that they can be set before the
/// place of what they point to is known.
fn put_offsets(out: &mut Vec<u8>, operator: u16, offsets: &[usize]) {
    for offset in offsets {
        out.push(29);
        out.extend((*offset as u32).to_be_bytes());
    }
    put_operator(out, operator);
}

fn put_index<T: AsRef<[u8]>>(out: &mut Vec<u8>, items: &[T]) {
    out.extend((items.len() as u16).to_be_bytes());
    if items.is_empty() {
        return;
    }
    let total: usize = items.iter().map(|item| item.as_ref().len()).sum();
    let size = (1..4).find(|size| total + 1 < 1 << (size * 8)).unwrap_or(4);
    out.push(size as u8);
    let mut offset = 1u32;
    out.extend_from_slice(&offset.to_be_bytes()[4 - size..]);
    for item in items {
        offset += item.as_ref().len() as u32;
        out.extend_from_slice(&offset.to_be_bytes()[4 - size..]);
    }
    for item in items {
        out.extend_from_slice(item.as_ref());
    }
}

/// How the glyphs of a new program are found.
#[derive(Clone, Copy)]
pub(crate) enum Keys<'k> {
    /// By the numbers 1, 2, 3 and so on, in a CID-keyed font.
    Numbers,
    /// By the names that [`glyph_name`] makes of these codes, and by the codes.
    Codes(&'k [u8]),
}

/// The name of the glyph of a one-byte code in a new program.
pub(crate) fn glyph_name(code: u8) -> String {
    format!("g{code}")
}

impl CffFont<'_> {
    /// A new program that holds `glyphs` as glyphs 1, 2, 3 and so on; a glyph
    /// asked for twice is there twice. The letters that accented glyphs are
    /// made of follow under their usual names.
    pub(crate) fn reduce(
        &self,
        name: &str,
        glyphs: &[u16],
        keys: Keys<'_>,
    ) -> Result<Reduced, Refusal> {
        let mut work = Work::default();
        let mut codes = vec![empty_glyph()];
        let mut names = Vec::new();
        let mut accent_parts = BTreeSet::new();
        let mut parts: Vec<u8> = Vec::new();
        let mut part_of = vec![0];
        let mut matrix = None;
        let mut bounds: Option<[f64; 4]> = None;
        for glyph in glyphs {
            let run = self.glyph(*glyph, &mut work)?;
            codes.push(run.code);
            if let Some(accent) = run.accent {
                if matches!(keys, Keys::Numbers) {
                    return Err(UNUSUAL);
                }
                for code in [accent.base, accent.mark] {
                    accent_parts.insert(self.accent_part(code)?);
                }
            }
            let own = self.part_of.get(usize::from(*glyph)).copied();
            let own = own.unwrap_or_default();
            let place = parts.iter().position(|part| *part == own);
            part_of.push(place.unwrap_or(parts.len()) as u8);
            if place.is_none() {
                parts.push(own);
            }
            let part = self.part(*glyph).ok_or(MALFORMED)?;
            if *matrix.get_or_insert(part.matrix) != part.matrix {
                return Err("its parts have different sizes");
            }
            if let Some(own) = run.outline.bounds(&part.matrix) {
                bounds = Some(bounds.map_or(own, |all| join(all, own)));
            }
        }
        let matrix = matrix.ok_or(MALFORMED)?;
        for (name, glyph) in &accent_parts {
            codes.push(self.glyph(*glyph, &mut work)?.code);
            names.push(*name);
        }
        if codes.len() > usize::from(u16::MAX) {
            return Err(TOO_COMPLEX);
        }

        let bounds = bounds.unwrap_or_default();
        let program = NewProgram {
            name,
            keys,
            accent_parts: &names,
            glyphs: &codes,
            parts: parts
                .iter()
                .filter_map(|part| self.parts.get(usize::from(*part)))
                .collect(),
            part_of: &part_of,
            matrix,
            bounds,
        }
        .write();
        self.check(&program, glyphs, &mut work)?;
        Ok(Reduced {
            program,
            bbox: bounds,
            declared: None,
            points: work.done(),
        })
    }

    /// Reads the new program back and compares every drawn glyph with this one.
    fn check(&self, program: &[u8], glyphs: &[u16], work: &mut Work) -> Result<(), Refusal> {
        let new = CffFont::read(program)?;
        for (number, glyph) in (1..).zip(glyphs) {
            let (old, new) = (self.glyph(*glyph, work)?, new.glyph(number, work)?);
            if old.outline != new.outline || old.width != new.width {
                return Err("a glyph changed when its program was reduced");
            }
        }
        Ok(())
    }
}

/// Width zero, and nothing to draw.
fn empty_glyph() -> Vec<u8> {
    vec![139, 14]
}

struct NewProgram<'n> {
    name: &'n str,
    keys: Keys<'n>,
    /// Numbers of the names of the last glyphs.
    accent_parts: &'n [u16],
    glyphs: &'n [Vec<u8>],
    parts: Vec<&'n Part<'n>>,
    part_of: &'n [u8],
    matrix: FontMatrix,
    bounds: [f64; 4],
}

/// Where the tables of a program are.
#[derive(Default)]
struct Places {
    charset: usize,
    encoding: usize,
    part_of: usize,
    glyphs: usize,
    /// Size and offset of every private dictionary.
    privates: Vec<[usize; 2]>,
    parts: usize,
}

impl NewProgram<'_> {
    fn write(&self) -> Vec<u8> {
        // Offsets have a fixed size, so the length of the head is known before
        // the offsets are.
        let mut places = Places {
            privates: vec![[0; 2]; self.parts.len()],
            ..Places::default()
        };
        let mut out = self.head(&places);
        let is_named = matches!(self.keys, Keys::Codes(_));
        places.charset = out.len();
        self.put_charset(&mut out);
        if let Keys::Codes(codes) = self.keys {
            places.encoding = out.len();
            // At most 255 codes fit; the names tell the glyph of the last one.
            let codes = &codes[..codes.len().min(255)];
            out.extend([0, codes.len() as u8]);
            out.extend_from_slice(codes);
        } else {
            places.part_of = out.len();
            out.push(0);
            out.extend_from_slice(self.part_of);
        }
        places.glyphs = out.len();
        put_index(&mut out, self.glyphs);
        for (part, place) in self.parts.iter().zip(&mut places.privates) {
            let start = out.len();
            for (operator, values) in &part.hints {
                put_entry(&mut out, *operator, values);
            }
            *place = [out.len() - start, start];
        }
        if !is_named {
            places.parts = out.len();
            let dicts: Vec<Vec<u8>> = places
                .privates
                .iter()
                .map(|place| {
                    let mut dict = Vec::new();
                    put_offsets(&mut dict, top::PRIVATE, place);
                    dict
                })
                .collect();
            put_index(&mut out, &dicts);
        }
        let head = self.head(&places);
        out[..head.len()].copy_from_slice(&head);
        out
    }

    /// Everything up to the tables that the font's dictionary points to.
    fn head(&self, places: &Places) -> Vec<u8> {
        let mut strings: Vec<String> = Vec::new();
        let mut dict = Vec::new();
        match self.keys {
            Keys::Numbers => {
                strings.extend(["Adobe".to_string(), "Identity".to_string()]);
                let own = f64::from(STANDARD_STRING_COUNT);
                put_entry(&mut dict, top::ROS, &[own, own + 1.0, 0.0]);
            }
            Keys::Codes(codes) => strings.extend(codes.iter().copied().map(glyph_name)),
        }
        if self.matrix != USUAL_MATRIX {
            put_entry(&mut dict, top::FONT_MATRIX, &self.matrix);
        }
        let [left, bottom, right, top] = self.bounds;
        let unit = self.matrix[3].abs().max(1e-9) * 1000.0;
        let units = |value: f64| (value / unit).clamp(-32_768.0, 32_767.0);
        let bounds = [
            units(left).floor(),
            units(bottom).floor(),
            units(right).ceil(),
            units(top).ceil(),
        ];
        put_entry(&mut dict, top::FONT_BBOX, &bounds);
        put_offsets(&mut dict, top::CHARSET, &[places.charset]);
        put_offsets(&mut dict, top::CHAR_STRINGS, &[places.glyphs]);
        match self.keys {
            Keys::Numbers => {
                let count = [self.glyphs.len()];
                put_offsets(&mut dict, top::CID_COUNT, &count);
                put_offsets(&mut dict, top::FD_ARRAY, &[places.parts]);
                put_offsets(&mut dict, top::FD_SELECT, &[places.part_of]);
            }
            Keys::Codes(_) => {
                put_offsets(&mut dict, top::ENCODING, &[places.encoding]);
                for place in &places.privates {
                    put_offsets(&mut dict, top::PRIVATE, place);
                }
            }
        }
        let mut out = vec![1, 0, 4, 4];
        put_index(&mut out, &[self.name]);
        put_index(&mut out, &[dict]);
        put_index(&mut out, &strings);
        put_index::<&[u8]>(&mut out, &[]);
        out
    }

    fn put_charset(&self, out: &mut Vec<u8>) {
        let glyphs = self.glyphs.len() as u16 - 1;
        match self.keys {
            Keys::Numbers => {
                out.push(2);
                out.extend(1u16.to_be_bytes());
                out.extend((glyphs - 1).to_be_bytes());
            }
            Keys::Codes(codes) => {
                out.push(0);
                let own = (STANDARD_STRING_COUNT..).take(codes.len());
                for name in own.chain(self.accent_parts.iter().copied()) {
                    out.extend(name.to_be_bytes());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ttf_parser::{GlyphId, OutlineBuilder, cff};

    use super::*;
    use crate::redact_outline::Segment;

    /// What `ttf-parser` reads, to compare it with [`CffFont`].
    #[derive(Default)]
    struct Drawn(Outline);

    impl OutlineBuilder for Drawn {
        fn move_to(&mut self, x: f32, y: f32) {
            self.0.0.push(Segment::Move([x.into(), y.into()]));
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.0.0.push(Segment::Line([x.into(), y.into()]));
        }
        fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {}
        fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
            let points = [[x1, y1], [x2, y2], [x, y]].map(|point| point.map(f64::from));
            self.0.curve_to(points);
        }
        fn close(&mut self) {}
    }

    fn drawn(font: &cff::Table<'_>, glyph: u16) -> Outline {
        let mut drawn = Drawn::default();
        // A blank glyph is an error there.
        font.outline(GlyphId(glyph), &mut drawn).ok();
        drawn.0
    }

    /// A program with these glyphs, as [`NewProgram`] writes it.
    fn made(glyphs: &[&[u8]], keys: Keys<'_>, accent_parts: &[u16]) -> Vec<u8> {
        let mut all = vec![empty_glyph()];
        all.extend(glyphs.iter().map(|glyph| glyph.to_vec()));
        let part = Part {
            hints: vec![
                (6, vec![-12.0, 0.0, 500.0, 512.0]),
                (0x0C09, vec![0.039625]),
            ],
            default_width: 0.0,
            nominal_width: 0.0,
            subrs: Index::default(),
            matrix: USUAL_MATRIX,
        };
        NewProgram {
            name: "MadeUp",
            keys,
            accent_parts,
            glyphs: &all,
            parts: vec![&part],
            part_of: &vec![0; all.len()],
            matrix: USUAL_MATRIX,
            bounds: [0.0, -200.0, 1000.0, 800.0],
        }
        .write()
    }

    /// Operands and operators as text; `x` starts bytes in hexadecimal form.
    fn glyph(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for word in text.split_ascii_whitespace() {
            if let Some(byte) = word.strip_prefix('x') {
                out.push(u8::from_str_radix(byte, 16).expect("a byte"));
            } else {
                put_operand(&mut out, word.parse().expect("a number")).expect("fits");
            }
        }
        out
    }

    #[test]
    fn every_drawing_operator_is_read_as_others_read_it() {
        let glyphs = [
            // Stems, a mask of one byte with stems of its own, lines.
            "500 10 20 x01 100 50 x12 30 40 x13 xE0 100 200 x15 10 20 30 40 x05 5 6 7 x06 8 9 x07 \
             x0E",
            // Curves, also with a line at the end or in front.
            "300 -50 x16 1 2 3 4 5 6 7 8 9 10 11 12 x08 1 2 3 4 5 6 7 8 x18 1 2 3 4 5 6 7 8 x19 x0E",
            "-20.5 300 x04 1 2 3 4 x1A 9 1 2 3 4 5 6 7 8 x1A 1 2 3 4 x1B 9 1 2 3 4 x1B x0E",
            "600 0 x16 1 2 3 4 x1E 1 2 3 4 5 x1E 1 2 3 4 5 6 7 8 x1E 1 2 3 4 5 6 7 8 9 x1E x0E",
            "600 0 x16 1 2 3 4 x1F 1 2 3 4 5 x1F 1 2 3 4 5 6 7 8 x1F 1 2 3 4 5 6 7 8 9 x1F x0E",
            // Flat curves in all four forms.
            "600 0 x16 1 2 3 4 5 6 7 x0C x22 1 2 3 4 5 6 7 8 9 10 11 12 50 x0C x23 x0E",
            "600 0 x16 1 2 3 4 5 6 7 8 9 x0C x24 9 2 3 4 5 6 7 8 9 10 11 x0C x25 \
             1 20 3 4 5 6 7 8 9 10 11 x0C x25 x0E",
        ];
        let glyphs: Vec<Vec<u8>> = glyphs.iter().map(|text| glyph(text)).collect();
        let glyphs: Vec<&[u8]> = glyphs.iter().map(Vec::as_slice).collect();
        let program = made(&glyphs, Keys::Numbers, &[]);
        let font = CffFont::read(&program).expect("read the font");
        let other = cff::Table::parse(&program).expect("read the font");
        assert_eq!(font.characters().len(), glyphs.len() + 1);
        for (number, code) in (1..).zip(&glyphs) {
            let own = font.glyph(number, &mut Work::default()).expect("run");
            assert!(own.outline.0.len() > 4);
            assert_eq!(own.outline, drawn(&other, number), "glyph {number}");
            // It was in its shortest form, except for a width of zero.
            let same = own.code == *code || own.code[1..] == **code && own.code[0] == 139;
            assert!(same || number == 3, "glyph {number}");
        }
        // -20.5 is a width, not a move.
        let width = |number| font.glyph(number, &mut Work::default()).unwrap().width;
        assert_eq!([width(1), width(3)], [500.0, -20.5]);
        assert_eq!(font.parts[0].hints[1], (0x0C09, vec![0.039625]));

        let numbers: Vec<u16> = (1..=glyphs.len() as u16).rev().collect();
        let reduced = font.reduce("New", &numbers, Keys::Numbers).expect("reduce");
        let new = cff::Table::parse(&reduced.program).expect("read the new font");
        for (number, old) in (1..).zip(numbers) {
            assert_eq!(drawn(&new, number), drawn(&other, old));
        }
    }

    #[test]
    fn accented_glyphs_keep_the_letters_they_are_made_of() {
        let e = glyph("400 10 x16 100 200 300 x07 x0E");
        let acute = glyph("300 20 x16 30 40 50 x07 x0E");
        let z = glyph("700 1 x16 2 3 4 x07 x0E");
        // `e` is 101 and `acute` is 194 in the standard encoding.
        let accented = glyph("400 60 70 101 194 x0E");
        let names = ["e", "acute"].map(|name| {
            (0..STANDARD_STRING_COUNT)
                .find(|number| standard_string(*number) == Some(name))
                .expect("a standard name")
        });
        let program = made(&[&z, &accented, &e, &acute], Keys::Codes(b"ZE"), &names);
        let font = CffFont::read(&program).expect("read the font");
        assert_eq!(font.names().expect("names")[b"g69".as_slice()], 2);
        assert_eq!(font.encoding()[&b'E'], b"g69");

        let reduced = font
            .reduce("New", &[2], Keys::Codes(b"\x01"))
            .expect("reduce");
        let new = CffFont::read(&reduced.program).expect("read the new font");
        let names: Vec<&[u8]> = new.names().expect("names").into_keys().collect();
        assert_eq!(names, [b"acute".as_slice(), b"e", b"g1"]);
        let table = cff::Table::parse(&reduced.program).expect("read the new font");
        let outline = drawn(&table, 1);
        assert_eq!(outline.0.len(), 8);
        assert_eq!(outline.0[4], Segment::Move([80.0, 70.0]));
        assert_eq!(new.glyph(1, &mut Work::default()).unwrap().outline, outline);
        assert_eq!(reduced.bbox, [10.0, 0.0, 210.0, 400.0]);
        // Numbers cannot name the two letters.
        assert!(font.reduce("New", &[2], Keys::Numbers).is_err());
    }

    #[test]
    fn fonts_with_many_parts_stay_the_same() {
        let font =
            include_bytes!("../../packages/doc-yantra-fonts/fonts/NotoSansCJKjp-Regular.otf");
        let program = cff_table(font).expect("a CFF table");
        let font = CffFont::read(program).expect("read the font");
        let old = cff::Table::parse(program).expect("read the font");
        assert!(font.parts.len() > 10 && font.names().is_none());

        // Glyphs of every kind, not in their order.
        let glyphs: Vec<u16> = (1..font.glyphs.count as u16).rev().step_by(61).collect();
        let reduced = font.reduce("New", &glyphs, Keys::Numbers).expect("reduce");
        let new = cff::Table::parse(&reduced.program).expect("read the new font");
        assert_eq!(usize::from(new.number_of_glyphs()), glyphs.len() + 1);
        for (number, glyph) in (1..).zip(&glyphs) {
            assert_eq!(new.glyph_cid(GlyphId(number)), Some(number));
            assert!(drawn(&new, number) == drawn(&old, *glyph), "glyph {glyph}");
        }
        assert!(new.outline(GlyphId(0), &mut Drawn::default()).is_err());

        // The font itself takes far less work than the limit of page reading.
        let steps = program.len() * crate::redact_pure::CFF_STEPS_PER_BYTE;
        let mut work = Work::of(steps);
        let boxes = font.boxes(&mut work).expect("within the limit");
        assert!(work.done() < steps / 2, "{} of {steps}", work.done());
        let outline = drawn(&old, 5_000);
        let own = outline.bounds(&USUAL_MATRIX).expect("a box");
        assert_eq!(boxes[&font.charset[5_000]], own);
        // The same letter has the same box in the new font.
        let new = CffFont::read(&reduced.program).expect("read the new font");
        let new_boxes = new.boxes(&mut Work::default()).expect("within the limit");
        for (number, glyph) in (1..).zip(&glyphs) {
            let character = font.charset[usize::from(*glyph)];
            assert_eq!(new_boxes.get(&number), boxes.get(&character));
        }
    }

    #[test]
    fn parts_that_call_each_other_again_and_again_are_refused() {
        // Every part calls the next one 200 times.
        let mut subrs: Vec<Vec<u8>> = (1..10)
            .map(|next| [glyph(&format!("{} x1D", next - 107)).repeat(200), vec![11]].concat())
            .collect();
        subrs.push(vec![11]);
        let mut program = made(&[&glyph("0 0 0 x15 -107 x1D x0E")], Keys::Numbers, &[]);
        // The list of shared parts is the last thing before the charset.
        let dict = Index::read(&program, 4).and_then(|(_, end)| Index::read(&program, end));
        let (dict, end) = dict.expect("the dictionary");
        let dict = read_dict(dict.get(0).unwrap()).unwrap();
        let empty = Index::read(&program, end).expect("strings").1;
        assert_eq!(offset_in(&dict, top::CHARSET), Some(empty + 2));
        let font = CffFont::read(&program).expect("read the font");
        assert!(font.glyph(1, &mut Work::default()).is_err(), "no such part");
        let mut list = Vec::new();
        put_index(&mut list, &subrs);
        let moved = list.len() - 2;
        program.splice(empty..empty + 2, list);
        // All offsets are written with five bytes.
        for operator in [
            top::CHARSET,
            top::CHAR_STRINGS,
            top::FD_ARRAY,
            top::FD_SELECT,
        ] {
            let old = offset_in(&dict, operator).unwrap();
            let entry = |offset: usize| {
                let mut entry = Vec::new();
                put_offsets(&mut entry, operator, &[offset]);
                entry
            };
            let (old, new) = (entry(old), entry(old + moved));
            let place = program.windows(old.len()).position(|bytes| bytes == old);
            let place = place.expect("the entry");
            program[place..place + new.len()].copy_from_slice(&new);
        }
        // The offset of the private dictionary is wrong now, so it is left out.
        let parts = offset_in(&dict, top::FD_ARRAY).unwrap() + moved;
        let end = Index::read(&program, parts).expect("parts").1;
        program[end - 1] = 14;
        let font = CffFont::read(&program).expect("read the font");
        let mut work = Work::default();
        assert_eq!(
            font.glyph(1, &mut work).err(),
            Some("its program is too complex")
        );
        assert!(work.is_used_up());
        assert!(font.boxes(&mut Work::of(10_000)).is_none());
        assert!(font.reduce("New", &[1], Keys::Numbers).is_err());
    }

    #[test]
    fn damage_never_panics() {
        let mut random = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |below: usize| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random % below as u64) as usize
        };
        let font =
            include_bytes!("../../packages/doc-yantra-fonts/fonts/NotoSansCJKjp-Regular.otf");
        let font = CffFont::read(cff_table(font).expect("a CFF table")).expect("read the font");
        let by_number = font.reduce("New", &[40, 41, 9_000, 20_000], Keys::Numbers);
        let accented = glyph("400 60 70 101 194 x0E");
        let [e, acute] = [
            glyph("400 10 x16 9 8 7 x07 x0E"),
            glyph("300 2 x16 3 4 5 x07 x0E"),
        ];
        let by_code = made(&[&accented, &e, &acute], Keys::Codes(b"A"), &[70, 125]);
        for (whole, is_named) in [(by_number.expect("reduce").program, false), (by_code, true)] {
            let (mut read, mut reduced) = (0, 0);
            for round in 0..20_000 {
                let mut program = whole.clone();
                for _ in 0..1 + round % 4 {
                    // The tables at the start every other time.
                    let most = if round % 2 == 0 { 200 } else { program.len() };
                    let place = next(most.min(program.len()));
                    program[place] = next(256) as u8;
                }
                if round % 50 == 0 {
                    program.truncate(next(program.len()));
                }
                let Ok(font) = CffFont::read(&program) else {
                    continue;
                };
                read += 1;
                font.boxes(&mut Work::of(100_000));
                font.names();
                font.encoding();
                let (glyphs, codes) = ([1, 2, 3], [1, 2, 3]);
                let keys = match is_named {
                    true => Keys::Codes(&codes),
                    false => Keys::Numbers,
                };
                reduced += usize::from(font.reduce("New", &glyphs, keys).is_ok());
            }
            assert!(read > 5_000 && reduced > 1_000, "{read} {reduced}");
            assert!(reduced < read);
        }
    }
}
