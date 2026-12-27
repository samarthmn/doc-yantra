//! Zone 1 — TrueType font programs cut down to the glyphs a document draws.
//!
//! [`reduce`] writes a new program that holds the asked glyphs in the asked
//! order, behind an empty glyph 0, and the parts that composite glyphs are
//! made of. The `subsetter` crate selects and renumbers the glyphs. Boxes,
//! maxima, dates, names and padding are written again from the kept glyphs
//! alone, so the same glyphs always give the same bytes.
//!
//! Font programs are untrusted: sizes, component counts and nesting are
//! bounded before any other reader sees them.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use subsetter::GlyphRemapper;
use ttf_parser::{Face, GlyphId, OutlineBuilder};

/// Why a font program cannot be reduced.
pub(crate) type Refusal = &'static str;

const MALFORMED: Refusal = "its TrueType program is damaged";
const TOO_COMPLEX: Refusal = "its TrueType program is too complex";

/// Largest font program read.
pub(crate) const MAX_PROGRAM_BYTES: usize = 64 * 1024 * 1024;
/// Most points of one glyph, with its components, and of all drawn glyphs.
const MAX_GLYPH_POINTS: usize = 100_000;
const MAX_TOTAL_POINTS: usize = 20_000_000;
/// Most bytes of all drawn glyphs, on top of twice the size of the old program.
/// Several codes can draw the same glyph, which then is there several times.
const MAX_REPEATED_BYTES: usize = 1024 * 1024;
/// Most components one glyph draws, counted through all levels.
const MAX_COMPONENT_USES: usize = 1_000;
/// Deepest nesting of composite glyphs.
const MAX_COMPONENT_DEPTH: usize = 8;

/// Tables that draw glyphs. Hinting programs belong to the whole font.
const DRAWING_TABLES: [&[u8; 4]; 9] = [
    b"cvt ", b"fpgm", b"glyf", b"head", b"hhea", b"hmtx", b"loca", b"maxp", b"prep",
];
/// Tables that say which glyph a character code draws.
const LOOKUP_TABLES: [&[u8; 4]; 2] = [b"cmap", b"post"];
/// Tables that hold glyphs as pictures.
const BITMAP_TABLES: [&[u8; 4]; 4] = [b"CBDT", b"EBDT", b"bdat", b"sbix"];

type Tables<'a> = BTreeMap<[u8; 4], &'a [u8]>;

/// A reduced program and what a font descriptor says about it, in thousandths
/// of the text size.
pub(crate) struct Reduced {
    pub(crate) program: Vec<u8>,
    /// The box around all kept glyphs.
    pub(crate) bbox: [f64; 4],
    /// What the program says about the whole font, if it does.
    pub(crate) declared: Option<Declared>,
    /// Outline points of the drawn glyphs, or about as much work.
    pub(crate) points: usize,
}

pub(crate) struct Declared {
    pub(crate) ascent: f64,
    pub(crate) descent: f64,
    pub(crate) italic_angle: f64,
    pub(crate) fixed_pitch: bool,
}

fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn i16_at(data: &[u8], offset: usize) -> Option<i16> {
    u16_at(data, offset).map(u16::cast_signed)
}

fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// The tables of a single TrueType font; `None` for any other kind of file.
fn read_tables(data: &[u8]) -> Option<Tables<'_>> {
    if data.get(..4)? != [0, 1, 0, 0] && data.get(..4)? != b"true" {
        return None;
    }
    let mut tables = Tables::new();
    for index in 0..usize::from(u16_at(data, 4)?) {
        let record = data.get(12 + index * 16..28 + index * 16)?;
        let start = usize::try_from(u32_at(record, 8)?).ok()?;
        let length = usize::try_from(u32_at(record, 12)?).ok()?;
        if let Some(table) = data.get(start..start.checked_add(length)?) {
            tables
                .entry([record[0], record[1], record[2], record[3]])
                .or_insert(table);
        }
    }
    Some(tables)
}

fn checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0u32, |sum, chunk| {
        let mut word = [0; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

/// A font file with `tables` in the order of their tags.
fn write_font<T: AsRef<[u8]>>(tables: &BTreeMap<[u8; 4], T>) -> Vec<u8> {
    let count = tables.len() as u16;
    let selector = count.max(1).ilog2() as u16;
    let range = 16u16 << selector;
    let mut out = vec![0, 1, 0, 0];
    for value in [count, range, selector, (count * 16).saturating_sub(range)] {
        out.extend_from_slice(&value.to_be_bytes());
    }
    let mut offset = 12 + tables.len() * 16;
    for (tag, table) in tables {
        let table = table.as_ref();
        out.extend_from_slice(tag);
        for value in [checksum(table), offset as u32, table.len() as u32] {
            out.extend_from_slice(&value.to_be_bytes());
        }
        offset += table.len().next_multiple_of(4);
    }
    for table in tables.values() {
        out.extend_from_slice(table.as_ref());
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

/// Only the `wanted` tables of a font, as a font file of its own.
fn tidy_font(tables: &Tables<'_>, wanted: &[&[u8; 4]]) -> Vec<u8> {
    let kept: Tables<'_> = tables
        .iter()
        .filter(|(tag, _)| wanted.contains(tag))
        .map(|(tag, table)| (*tag, *table))
        .collect();
    write_font(&kept)
}

/// The `glyf` and `loca` tables.
struct Glyphs<'a> {
    glyf: &'a [u8],
    loca: &'a [u8],
    long: bool,
}

impl<'a> Glyphs<'a> {
    fn new(tables: &Tables<'a>) -> Option<Self> {
        Some(Self {
            glyf: tables.get(b"glyf")?,
            loca: tables.get(b"loca")?,
            long: i16_at(tables.get(b"head")?, 50)? != 0,
        })
    }

    fn data(&self, glyph: u16) -> Option<&'a [u8]> {
        let offset = |index: usize| {
            if self.long {
                usize::try_from(u32_at(self.loca, index * 4)?).ok()
            } else {
                Some(usize::from(u16_at(self.loca, index * 2)?) * 2)
            }
        };
        self.glyf
            .get(offset(usize::from(glyph))?..offset(usize::from(glyph) + 1)?)
    }
}

/// One glyph description, measured.
#[derive(Default)]
struct Shape {
    /// Bytes the description really uses, without padding after it.
    length: usize,
    points: usize,
    contours: usize,
    instructions: usize,
    /// Where the glyph numbers of the components are.
    components: Vec<usize>,
}

impl Shape {
    /// `None` when the description is cut off. No contours means no outline.
    fn read(data: &[u8]) -> Option<Self> {
        if data.is_empty() {
            return Some(Self::default());
        }
        match i16_at(data, 0)? {
            0 => Some(Self::default()),
            contours if contours > 0 => Self::read_simple(data, contours.unsigned_abs().into()),
            _ => Self::read_composite(data),
        }
    }

    fn read_simple(data: &[u8], contours: usize) -> Option<Self> {
        let mut offset = 10 + contours * 2;
        let points = usize::from(u16_at(data, offset - 2)?) + 1;
        let instructions = usize::from(u16_at(data, offset)?);
        offset += 2 + instructions;
        let mut flags_left = points;
        let mut coordinates = 0usize;
        while flags_left > 0 {
            let flag = *data.get(offset)?;
            offset += 1;
            let mut repeats = 1;
            if flag & 0x08 != 0 {
                repeats += usize::from(*data.get(offset)?);
                offset += 1;
            }
            let repeats = repeats.min(flags_left);
            flags_left -= repeats;
            // Short coordinates take one byte, long ones two, repeated ones none.
            for (short, same) in [(0x02, 0x10), (0x04, 0x20)] {
                coordinates += repeats
                    * match (flag & short != 0, flag & same != 0) {
                        (true, _) => 1,
                        (false, true) => 0,
                        (false, false) => 2,
                    };
            }
        }
        let length = offset + coordinates;
        (length <= data.len()).then_some(Self {
            length,
            points,
            contours,
            instructions,
            components: Vec::new(),
        })
    }

    fn read_composite(data: &[u8]) -> Option<Self> {
        let mut shape = Self::default();
        let mut offset = 10;
        loop {
            let flags = u16_at(data, offset)?;
            u16_at(data, offset + 2)?;
            shape.components.push(offset + 2);
            offset += 4;
            offset += if flags & 0x0001 != 0 { 4 } else { 2 };
            offset += match flags {
                flags if flags & 0x0008 != 0 => 2,
                flags if flags & 0x0040 != 0 => 4,
                flags if flags & 0x0080 != 0 => 8,
                _ => 0,
            };
            if flags & 0x0020 == 0 {
                if flags & 0x0100 != 0 {
                    shape.instructions = usize::from(u16_at(data, offset)?);
                    offset += 2 + shape.instructions;
                }
                break;
            }
        }
        shape.length = offset;
        (offset <= data.len()).then_some(shape)
    }
}

/// What drawing a glyph takes, its components included.
#[derive(Clone, Copy, Default)]
struct Effort {
    points: usize,
    contours: usize,
    uses: usize,
    depth: usize,
}

/// Measures glyphs with their components and refuses what is too much work.
struct Measure<'a> {
    glyphs: Glyphs<'a>,
    known: BTreeMap<u16, Effort>,
}

impl Measure<'_> {
    fn effort(&mut self, glyph: u16, level: usize) -> Result<Effort, Refusal> {
        if let Some(effort) = self.known.get(&glyph) {
            return Ok(*effort);
        }
        if level > MAX_COMPONENT_DEPTH {
            return Err(TOO_COMPLEX);
        }
        let data = self.glyphs.data(glyph).ok_or(MALFORMED)?;
        let shape = Shape::read(data).ok_or(MALFORMED)?;
        let mut total = Effort {
            points: shape.points,
            contours: shape.contours,
            ..Effort::default()
        };
        if shape.components.len() > MAX_COMPONENT_USES {
            return Err(TOO_COMPLEX);
        }
        for offset in shape.components {
            let part = self.effort(u16_at(data, offset).ok_or(MALFORMED)?, level + 1)?;
            total.points += part.points;
            total.contours += part.contours;
            total.uses += part.uses + 1;
            total.depth = total.depth.max(part.depth + 1);
        }
        if total.points > MAX_GLYPH_POINTS || total.uses > MAX_COMPONENT_USES {
            return Err(TOO_COMPLEX);
        }
        self.known.insert(glyph, total);
        Ok(total)
    }
}

/// Whether drawing every glyph once takes work in proportion to the size of the
/// font. Glyphs that are made of others can ask for far more.
pub(crate) fn takes_little_work(data: &[u8]) -> bool {
    let measure = |tables: &Tables<'_>| {
        let mut measure = Measure {
            glyphs: Glyphs::new(tables)?,
            known: BTreeMap::new(),
        };
        let mut left = 1_000_000 + data.len().saturating_mul(16);
        for glyph in 0..u16_at(tables.get(b"maxp")?, 4)? {
            match measure.effort(glyph, 0) {
                Ok(effort) => left = left.checked_sub(effort.points + effort.uses)?,
                Err(TOO_COMPLEX) => return None,
                // A damaged glyph is not drawn.
                Err(_) => {}
            }
        }
        Some(())
    };
    read_tables(data).as_ref().and_then(measure).is_some()
}

/// A new program that holds `glyphs` (numbers in `data`) as glyphs 1, 2, 3 and
/// so on; a glyph asked for twice is there twice. With `codes`, one per glyph,
/// the program also says which one-byte code draws which glyph.
pub(crate) fn reduce(
    data: &[u8],
    glyphs: &[u16],
    codes: Option<&[u8]>,
) -> Result<Reduced, Refusal> {
    let tables = read_tables(data).ok_or("its program is not a TrueType font")?;
    if tables.contains_key(b"fvar") {
        return Err("its program is a variable font");
    }
    let table = |tag: &[u8; 4], least: usize| {
        tables
            .get(tag)
            .copied()
            .filter(|table| table.len() >= least)
            .ok_or(MALFORMED)
    };
    let (head, hhea, maxp) = (
        table(b"head", 54)?,
        table(b"hhea", 36)?,
        table(b"maxp", 32)?,
    );
    let units = u16_at(head, 18)
        .filter(|units| (16..=16_384).contains(units))
        .ok_or(MALFORMED)?;

    let mut measure = Measure {
        glyphs: Glyphs::new(&tables).ok_or(MALFORMED)?,
        known: BTreeMap::new(),
    };
    // The subsetter always keeps glyph 0, so it is measured as well.
    measure.effort(0, 0)?;
    let mut total_points = 0;
    let mut bytes_left = MAX_REPEATED_BYTES + data.len() * 2;
    for glyph in glyphs {
        let length = measure.glyphs.data(*glyph).ok_or(MALFORMED)?.len();
        bytes_left = bytes_left.checked_sub(length).ok_or(TOO_COMPLEX)?;
        total_points += measure.effort(*glyph, 0)?.points;
        if total_points > MAX_TOTAL_POINTS {
            return Err(TOO_COMPLEX);
        }
    }
    if glyphs.len() + measure.known.len() >= usize::from(u16::MAX) {
        return Err(TOO_COMPLEX);
    }

    let source = tidy_font(&tables, &DRAWING_TABLES);
    let mut numbers = GlyphRemapper::new();
    for glyph in glyphs {
        numbers.remap(*glyph);
    }
    let subset = subsetter::subset(&source, 0, &numbers).map_err(|_| MALFORMED)?;
    let picked = PickedGlyphs::read(&subset).ok_or(MALFORMED)?;
    let wanted: Option<Vec<u16>> = glyphs.iter().map(|glyph| numbers.get(*glyph)).collect();
    let outlines = picked.arranged(&wanted.ok_or(MALFORMED)?)?;

    let mut out: BTreeMap<[u8; 4], Vec<u8>> = BTreeMap::new();
    for tag in [b"cvt ", b"fpgm", b"prep"] {
        if let Some(table) = tables.get(tag) {
            out.insert(*tag, table.to_vec());
        }
    }
    let post = tables.get(b"post").copied().filter(|post| post.len() >= 32);
    let bounds = outlines.write(&mut out, head, hhea, maxp, post)?;
    if let Some(codes) = codes {
        out.insert(*b"cmap", code_table(codes));
    }
    let mut program = write_font(&out);
    // The font's own checksum, stored in the head table.
    let head_offset = 12
        + out.len() * 16
        + out
            .range(..*b"head")
            .map(|(_, table)| table.len().next_multiple_of(4))
            .sum::<usize>();
    let adjustment = 0xB1B0_AFBAu32.wrapping_sub(checksum(&program));
    program[head_offset + 8..head_offset + 12].copy_from_slice(&adjustment.to_be_bytes());

    same_outlines(&source, &program, glyphs)?;
    let scale = 1000.0 / f64::from(units);
    Ok(Reduced {
        program,
        bbox: bounds.map(|value| f64::from(value) * scale),
        declared: Some(Declared {
            ascent: f64::from(i16_at(hhea, 4).ok_or(MALFORMED)?) * scale,
            descent: f64::from(i16_at(hhea, 6).ok_or(MALFORMED)?) * scale,
            italic_angle: post
                .and_then(|post| u32_at(post, 4))
                .map_or(0.0, |angle| f64::from(angle.cast_signed()) / 65_536.0),
            fixed_pitch: post
                .and_then(|post| u32_at(post, 12))
                .is_some_and(|fixed| fixed != 0),
        }),
        points: total_points,
    })
}

/// One glyph of the new program.
struct Outline {
    data: Vec<u8>,
    shape: Shape,
    advance: u16,
    bearing: i16,
}

/// The glyphs of the program that the subsetter wrote.
struct PickedGlyphs(Vec<Outline>);

impl PickedGlyphs {
    fn read(subset: &[u8]) -> Option<Self> {
        let tables = read_tables(subset)?;
        let glyphs = Glyphs::new(&tables)?;
        let hmtx = tables.get(b"hmtx")?;
        let advances = usize::from(u16_at(tables.get(b"hhea")?, 34)?);
        let count = u16_at(tables.get(b"maxp")?, 4)?;
        (0..count)
            .map(|glyph| {
                let data = glyphs.data(glyph)?;
                let shape = Shape::read(data)?;
                let index = usize::from(glyph);
                let bearing = if index < advances {
                    index * 4 + 2
                } else {
                    advances * 4 + (index - advances) * 2
                };
                Some(Outline {
                    data: data[..shape.length].to_vec(),
                    advance: u16_at(hmtx, index.min(advances.checked_sub(1)?) * 4)?,
                    bearing: i16_at(hmtx, bearing)?,
                    shape,
                })
            })
            .collect::<Option<Vec<_>>>()
            .map(Self)
    }

    /// Every glyph that is a part of the `drawn` ones, on any level.
    fn components_of(&self, drawn: &[u16]) -> Result<BTreeSet<u16>, Refusal> {
        let mut found = BTreeSet::new();
        let mut open = drawn.to_vec();
        while let Some(glyph) = open.pop() {
            let glyph = self.0.get(usize::from(glyph)).ok_or(MALFORMED)?;
            for offset in &glyph.shape.components {
                let part = u16_at(&glyph.data, *offset).ok_or(MALFORMED)?;
                if found.insert(part) {
                    open.push(part);
                }
            }
        }
        Ok(found)
    }

    /// The final glyph list: an empty glyph 0, then `wanted` in order, then
    /// the components that are not drawn on their own.
    fn arranged(self, wanted: &[u16]) -> Result<NewGlyphs, Refusal> {
        let mut order: Vec<Option<u16>> = vec![None];
        let mut place: BTreeMap<u16, u16> = BTreeMap::new();
        for glyph in wanted {
            let number = u16::try_from(order.len()).map_err(|_| TOO_COMPLEX)?;
            place.entry(*glyph).or_insert(number);
            order.push(Some(*glyph));
        }
        for glyph in self.components_of(wanted)? {
            if let Entry::Vacant(entry) = place.entry(glyph) {
                entry.insert(u16::try_from(order.len()).map_err(|_| TOO_COMPLEX)?);
                order.push(Some(glyph));
            }
        }
        let mut glyphs = Vec::with_capacity(order.len());
        for source in order {
            let Some(source) = source else {
                glyphs.push(Outline {
                    data: Vec::new(),
                    shape: Shape::default(),
                    advance: 0,
                    bearing: 0,
                });
                continue;
            };
            let glyph = self.0.get(usize::from(source)).ok_or(MALFORMED)?;
            let mut data = glyph.data.clone();
            for offset in &glyph.shape.components {
                let part = u16_at(&data, *offset).ok_or(MALFORMED)?;
                let part = place.get(&part).ok_or(MALFORMED)?;
                data[*offset..*offset + 2].copy_from_slice(&part.to_be_bytes());
            }
            glyphs.push(Outline {
                shape: Shape::read(&data).ok_or(MALFORMED)?,
                data,
                advance: glyph.advance,
                bearing: glyph.bearing,
            });
        }
        Ok(NewGlyphs(glyphs))
    }
}

/// The glyphs of the new program, in their final order.
struct NewGlyphs(Vec<Outline>);

impl NewGlyphs {
    /// Writes every table that describes the glyphs, and returns the box
    /// around them in font units. Only values of the whole font are taken
    /// from the old `head`, `hhea`, `maxp` and `post` tables.
    fn write(
        &self,
        out: &mut BTreeMap<[u8; 4], Vec<u8>>,
        head: &[u8],
        hhea: &[u8],
        maxp: &[u8],
        post: Option<&[u8]>,
    ) -> Result<[i16; 4], Refusal> {
        let count = u16::try_from(self.0.len()).map_err(|_| TOO_COMPLEX)?;
        let (mut glyf, mut loca, mut hmtx) = (Vec::new(), Vec::new(), Vec::new());
        let mut bounds: Option<[i16; 4]> = None;
        let mut widest = 0u16;
        let (mut left, mut right, mut extent) = (i16::MAX, i16::MAX, i16::MIN);
        for glyph in &self.0 {
            loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
            glyf.extend_from_slice(&glyph.data);
            glyf.resize(glyf.len().next_multiple_of(4), 0);
            hmtx.extend_from_slice(&glyph.advance.to_be_bytes());
            hmtx.extend_from_slice(&glyph.bearing.to_be_bytes());
            widest = widest.max(glyph.advance);
            if glyph.data.is_empty() {
                continue;
            }
            let mut own = [0; 4];
            for (index, value) in own.iter_mut().enumerate() {
                *value = i16_at(&glyph.data, 2 + index * 2).ok_or(MALFORMED)?;
            }
            let reach = glyph.bearing.saturating_add(own[2].saturating_sub(own[0]));
            left = left.min(glyph.bearing);
            right = right.min(glyph.advance.cast_signed().saturating_sub(reach));
            extent = extent.max(reach);
            bounds = Some(bounds.map_or(own, |all| {
                [
                    all[0].min(own[0]),
                    all[1].min(own[1]),
                    all[2].max(own[2]),
                    all[3].max(own[3]),
                ]
            }));
        }
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        if bounds.is_none() {
            (left, right, extent) = (0, 0, 0);
        }
        let bounds = bounds.unwrap_or_default();

        let mut new_head = head[..54].to_vec();
        new_head[..4].copy_from_slice(&[0, 1, 0, 0]);
        new_head[8..12].fill(0);
        new_head[12..16].copy_from_slice(&[0x5F, 0x0F, 0x3C, 0xF5]);
        // The dates.
        new_head[20..36].fill(0);
        for (index, value) in bounds.iter().enumerate() {
            new_head[36 + index * 2..38 + index * 2].copy_from_slice(&value.to_be_bytes());
        }
        // Mixed directions, long offsets, glyph format 0.
        new_head[48..54].copy_from_slice(&[0, 2, 0, 1, 0, 0]);

        let mut new_hhea = hhea[..36].to_vec();
        new_hhea[10..12].copy_from_slice(&widest.to_be_bytes());
        for (index, value) in [left, right, extent].iter().enumerate() {
            new_hhea[12 + index * 2..14 + index * 2].copy_from_slice(&value.to_be_bytes());
        }
        new_hhea[24..34].fill(0);
        new_hhea[34..36].copy_from_slice(&count.to_be_bytes());

        let mut new_maxp = maxp[..32].to_vec();
        new_maxp[..4].copy_from_slice(&[0, 1, 0, 0]);
        for (offset, value) in [(4, usize::from(count))].into_iter().chain(self.maxima()?) {
            let value = u16::try_from(value).unwrap_or(u16::MAX);
            new_maxp[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
        }

        // A post table without glyph names.
        let mut new_post = vec![0; 32];
        new_post[..4].copy_from_slice(&[0, 3, 0, 0]);
        if let Some(post) = post {
            new_post[4..8].copy_from_slice(&post[4..8]);
            new_post[12..16].copy_from_slice(&post[12..16]);
        }
        for (tag, table) in [
            (b"glyf", glyf),
            (b"head", new_head),
            (b"hhea", new_hhea),
            (b"hmtx", hmtx),
            (b"loca", loca),
            (b"maxp", new_maxp),
            (b"post", new_post),
        ] {
            out.insert(*tag, table);
        }
        Ok(bounds)
    }

    /// The largest values of the kept glyphs, with their place in `maxp`.
    fn maxima(&self) -> Result<Vec<(usize, usize)>, Refusal> {
        let mut glyf = Vec::new();
        let mut loca = Vec::new();
        for glyph in &self.0 {
            loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
            glyf.extend_from_slice(&glyph.data);
        }
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        let mut measure = Measure {
            glyphs: Glyphs {
                glyf: &glyf,
                loca: &loca,
                long: true,
            },
            known: BTreeMap::new(),
        };
        let mut most = [0usize; 7];
        for (number, glyph) in self.0.iter().enumerate() {
            let number = u16::try_from(number).map_err(|_| TOO_COMPLEX)?;
            let effort = measure.effort(number, 0)?;
            let parts = glyph.shape.components.len();
            let composite = |value: usize| if parts > 0 { value } else { 0 };
            for (most, value) in most.iter_mut().zip([
                glyph.shape.points,
                glyph.shape.contours,
                composite(effort.points),
                composite(effort.contours),
                glyph.shape.instructions,
                parts,
                effort.depth,
            ]) {
                *most = (*most).max(value);
            }
        }
        Ok([6, 8, 10, 12, 26, 28, 30].into_iter().zip(most).collect())
    }
}

/// A `cmap` table that gives glyph 1 to the first code, glyph 2 to the second
/// and so on: once for Macintosh codes and once for symbol fonts on Windows,
/// so every viewer finds the glyph under the code itself.
fn code_table(codes: &[u8]) -> Vec<u8> {
    let mut glyph_of: BTreeMap<u16, u16> = BTreeMap::new();
    for (glyph, code) in (1u16..).zip(codes) {
        glyph_of.insert(u16::from(*code), glyph);
    }
    let mut mac = Vec::new();
    for value in [6, 10 + 2 * 256, 0, 0, 256] {
        mac.extend_from_slice(&u16::to_be_bytes(value));
    }
    for code in 0..256 {
        mac.extend_from_slice(&glyph_of.get(&code).unwrap_or(&0).to_be_bytes());
    }

    // One segment per code, and the closing one the format asks for.
    let segments: Vec<(u16, u16)> = glyph_of
        .iter()
        .map(|(code, glyph)| (0xF000 | code, *glyph))
        .chain([(0xFFFF, 0)])
        .collect();
    let count = segments.len() as u16;
    let selector = count.ilog2() as u16;
    let range = 2u16 << selector;
    let mut symbol: Vec<u16> = vec![
        4,
        16 + count * 8,
        0,
        count * 2,
        range,
        selector,
        count * 2 - range,
    ];
    symbol.extend(segments.iter().map(|(code, _)| code));
    symbol.push(0);
    symbol.extend(segments.iter().map(|(code, _)| code));
    symbol.extend(
        segments
            .iter()
            .map(|(code, glyph)| glyph.wrapping_sub(*code)),
    );
    symbol.extend(segments.iter().map(|_| 0));

    let mut out = Vec::new();
    for value in [0u16, 2, 1, 0] {
        out.extend_from_slice(&value.to_be_bytes());
    }
    out.extend_from_slice(&20u32.to_be_bytes());
    for value in [3u16, 0] {
        out.extend_from_slice(&value.to_be_bytes());
    }
    out.extend_from_slice(&(20 + mac.len() as u32).to_be_bytes());
    out.extend_from_slice(&mac);
    for value in symbol {
        out.extend_from_slice(&value.to_be_bytes());
    }
    out
}

/// Records an outline as numbers, to compare two of them.
#[derive(Default, PartialEq)]
struct Recorded(Vec<f32>);

impl OutlineBuilder for Recorded {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.extend([1.0, x, y]);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.extend([2.0, x, y]);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.extend([3.0, x1, y1, x, y]);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.extend([4.0, x1, y1, x2, y2, x, y]);
    }
    fn close(&mut self) {
        self.0.push(5.0);
    }
}

/// Reads the new program back and compares every drawn glyph with the source.
fn same_outlines(source: &[u8], program: &[u8], glyphs: &[u16]) -> Result<(), Refusal> {
    let source = Face::parse(source, 0).map_err(|_| MALFORMED)?;
    let reduced = Face::parse(program, 0).map_err(|_| MALFORMED)?;
    for (new, old) in (1..).zip(glyphs) {
        let (new, old) = (GlyphId(new), GlyphId(*old));
        let (mut before, mut after) = (Recorded::default(), Recorded::default());
        source.outline_glyph(old, &mut before);
        reduced.outline_glyph(new, &mut after);
        if before != after || source.glyph_hor_advance(old) != reduced.glyph_hor_advance(new) {
            return Err("a glyph changed when its program was reduced");
        }
    }
    Ok(())
}

/// How a simple TrueType font finds glyphs, and whether they have an outline.
pub(crate) struct Lookup {
    font: Vec<u8>,
    has_bitmaps: bool,
}

impl Lookup {
    pub(crate) fn new(data: &[u8]) -> Result<Self, Refusal> {
        let tables = read_tables(data).ok_or("its program is not a TrueType font")?;
        let wanted: Vec<&[u8; 4]> = DRAWING_TABLES.into_iter().chain(LOOKUP_TABLES).collect();
        Ok(Self {
            font: tidy_font(&tables, &wanted),
            has_bitmaps: BITMAP_TABLES.iter().any(|tag| tables.contains_key(*tag)),
        })
    }

    pub(crate) fn face(&self) -> Result<GlyphFinder<'_>, Refusal> {
        Ok(GlyphFinder {
            face: Face::parse(&self.font, 0).map_err(|_| MALFORMED)?,
            has_bitmaps: self.has_bitmaps,
        })
    }
}

/// Finds glyphs by the ways the PDF specification gives for simple fonts.
pub(crate) struct GlyphFinder<'a> {
    face: Face<'a>,
    has_bitmaps: bool,
}

impl GlyphFinder<'_> {
    fn in_table(&self, platform: u16, encodings: &[u16], character: u32) -> Option<u16> {
        self.face
            .tables()
            .cmap?
            .subtables
            .into_iter()
            .filter(|table| {
                table.platform_id as u16 == platform && encodings.contains(&table.encoding_id)
            })
            .find_map(|table| table.glyph_index(character))
            .map(|glyph| glyph.0)
            .filter(|glyph| *glyph != 0)
    }

    /// The glyph under the code itself, in a symbol font for Windows.
    pub(crate) fn by_symbol_code(&self, code: u8) -> Option<u16> {
        [0xF000, 0, 0xF100, 0xF200]
            .into_iter()
            .find_map(|base| self.in_table(3, &[0], base | u32::from(code)))
    }

    /// The glyph under the code itself, in the Macintosh table.
    pub(crate) fn by_mac_code(&self, code: u8) -> Option<u16> {
        self.in_table(1, &[0], u32::from(code))
    }

    /// The program has a table that starts from the code itself.
    pub(crate) fn has_code_tables(&self) -> bool {
        let tables = self.face.tables().cmap.map(|cmap| cmap.subtables);
        tables
            .into_iter()
            .flatten()
            .any(|table| matches!((table.platform_id as u16, table.encoding_id), (3 | 1, 0)))
    }

    /// The glyph of a Unicode character.
    pub(crate) fn by_character(&self, character: char) -> Option<u16> {
        self.in_table(3, &[1, 10], u32::from(character))
            .or_else(|| self.in_table(0, &[0, 1, 2, 3, 4, 6], u32::from(character)))
    }

    pub(crate) fn by_name(&self, name: &str) -> Option<u16> {
        self.face
            .glyph_index_by_name(name)
            .map(|glyph| glyph.0)
            .filter(|glyph| *glyph != 0)
    }

    pub(crate) fn is_variable(&self) -> bool {
        self.face.is_variable()
    }

    /// How high the outline of a glyph reaches, in thousandths of the text size.
    pub(crate) fn top(&self, glyph: u16) -> Option<f64> {
        let bounds = self.face.glyph_bounding_box(GlyphId(glyph))?;
        Some(f64::from(bounds.y_max) * 1000.0 / f64::from(self.face.units_per_em()))
    }

    pub(crate) fn has_outline(&self, glyph: u16) -> bool {
        self.face.glyph_bounding_box(GlyphId(glyph)).is_some()
    }

    /// The font also stores glyphs as pictures, which a reduced font loses.
    pub(crate) fn has_bitmaps(&self) -> bool {
        self.has_bitmaps
    }
}
