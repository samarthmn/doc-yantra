//! Which letters the fonts of the output list.
//!
//! A font whose letters are the ones of the source has to draw all that it drew
//! there. Any other font was written again: its outlines, widths, names and
//! texts have to be those of letters that the output draws.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU16;
use std::rc::Rc;

use lopdf::{Dictionary, Document, Object, ObjectId};
use ttf_parser::{Face, GlyphId, PlatformId, Tag, cff, loca};
use unicode_normalization::UnicodeNormalization;

use super::{Budget, FONTS, page_content, refuse};
use crate::content_tokens::{Operations, string_bytes};
use crate::error::Result;
use crate::prune::{Leftovers, decode_bounded};
use crate::redact_document::{page_resources, resolve_held};
use crate::redact_pure::{
    CodeKey, FontMetrics, code_value, glyph_name_text, lenient_to_unicode, parse_font,
};

/// The codes that are drawn with a font.
#[derive(Default)]
struct Codes {
    counts: BTreeMap<CodeKey, u64>,
    /// In the order of their first drawing.
    order: Vec<CodeKey>,
    /// Forms or patterns draw some, so the order is not known.
    in_forms: bool,
}

impl Codes {
    fn add(&mut self, code: CodeKey, count: u64) {
        let known = self.counts.entry(code).or_insert(0);
        if *known == 0 {
            self.order.push(code);
        }
        *known += count;
    }

    fn has(&self, code: &CodeKey) -> bool {
        self.counts.contains_key(code)
    }

    fn len(&self) -> usize {
        self.counts.len()
    }

    /// Whether all that `before` draws is still drawn, and as often. A font that
    /// draws less can be the same as before only if it lists nothing else, and in
    /// the order in which it is used now.
    fn draws_all_of(&self, before: &Self, is_in_order: impl FnOnce() -> bool) -> bool {
        let count = |code| self.counts.get(code).copied().unwrap_or(0);
        if before.counts.iter().all(|(code, old)| count(code) >= *old) {
            return true;
        }
        before.counts.keys().all(|code| self.has(code)) && is_in_order()
    }
}

/// Whether the letters of a font with outlines were numbered in the order in
/// which they are drawn, as far as that is known. Codes that nothing explains
/// are characters, and the numbers of their glyphs count.
fn is_in_order(document: &Document, font: &Dictionary, drawn: &Codes) -> bool {
    if drawn.in_forms || outlines(document, font).is_none() {
        return true;
    }
    let is_explained = font.has(b"Encoding") || font.has(b"ToUnicode");
    let glyphs = match is_explained {
        true => None,
        false => glyphs_of_codes(document, font),
    };
    // The space and the last of 256 codes are out of order.
    let codes = drawn.order.iter().map(|code| code.value);
    let codes = codes.filter(|code| !matches!(code, 0 | 32));
    match glyphs {
        Some(glyphs) => codes.map(|code| glyphs.get(code as usize)).is_sorted(),
        None => codes.is_sorted(),
    }
}

/// The glyph of every one-byte code in a TrueType program.
fn glyphs_of_codes(document: &Document, font: &Dictionary) -> Option<Vec<u16>> {
    let program = program(document, font)?.1.as_stream().ok()?;
    let program = decode_bounded(document, program, Leftovers::Skip).ok()?;
    let face = Face::parse(&program, 0).ok()?;
    let mut tables = face.tables().cmap?.subtables.into_iter();
    let table = tables.find(|table| table.platform_id == PlatformId::Macintosh)?;
    let glyph = |code| table.glyph_index(code).map_or(0, |glyph| glyph.0);
    Some((0..256).map(glyph).collect())
}

type Found = std::result::Result<(), &'static str>;

const OLD: &str = "a font still has letters that are no longer drawn";
const OUTLINES: &str = "a font has outlines of letters that nothing draws";
const WIDTHS: &str = "a font has widths of letters that nothing draws";
const NAMES: &str = "a font has names of letters that nothing draws";
const TEXTS: &str = "a font has texts of letters that nothing draws";
const ORDER: &str = "a font numbers its letters in another order than they are drawn";
const UNREADABLE: &str = "a font cannot be read";

/// Deepest nesting of what a font consists of.
const MAX_DEPTH: usize = 16;

/// Refuses an output with a font that lists more letters than are drawn. Says
/// whether pages of the source tell what letters mean.
pub(super) fn check(source: &Document, output: &Document, budget: &mut Budget) -> Result<bool> {
    let old = Drawn::read(source, false, budget)?;
    let new = Drawn::read(output, true, budget)?;
    let (old_codes, new_codes) = (old.by_letters(), new.by_letters());
    let old_fonts = old.fonts.values();
    let mut hashes = Hashes::new(source);
    let old_outlines: HashSet<u64> = old_fonts
        .filter_map(|(font, _)| hashes.outlines(font))
        .collect();
    let mut hashes = Hashes::new(output);
    for (font, _) in new.fonts.values() {
        let Some(letters) = hashes.letters_of(font) else {
            continue;
        };
        let Some(drawn) = &new_codes[&letters] else {
            continue;
        };
        let checked = match old_codes.get(&letters) {
            Some(Some(before))
                if !drawn.draws_all_of(before, || is_in_order(output, font, drawn)) =>
            {
                Err(OLD)
            }
            Some(_) => Ok(()),
            // The outlines are those of before, but the tables are not.
            None if hashes
                .outlines(font)
                .is_some_and(|hash| old_outlines.contains(&hash)) =>
            {
                Err(OLD)
            }
            None => check_new(output, font, drawn),
        };
        checked.map_err(|what| refuse(FONTS, what.to_string()))?;
    }
    Ok(old.page_tells_texts)
}

fn entry<'a>(document: &'a Document, dict: &'a Dictionary, key: &str) -> Option<&'a Object> {
    match resolve_held(document, dict.get(key.as_bytes()).ok()?, (0, 0)).0 {
        Object::Null => None,
        object => Some(object),
    }
}

fn dict_entry<'a>(
    document: &'a Document,
    dict: &'a Dictionary,
    key: &str,
) -> Option<&'a Dictionary> {
    entry(document, dict, key)?.as_dict().ok()
}

fn array_entry<'a>(document: &'a Document, dict: &'a Dictionary, key: &str) -> &'a [Object] {
    entry(document, dict, key)
        .and_then(|array| array.as_array().ok())
        .map_or(&[], Vec::as_slice)
}

fn is_name(document: &Document, dict: &Dictionary, key: &str, name: &str) -> bool {
    entry(document, dict, key).is_some_and(|value| value.as_name().ok() == Some(name.as_bytes()))
}

/// The part of a font with its widths and its program.
fn holder<'a>(document: &'a Document, font: &'a Dictionary) -> &'a Dictionary {
    array_entry(document, font, "DescendantFonts")
        .first()
        .and_then(|font| resolve_held(document, font, (0, 0)).0.as_dict().ok())
        .unwrap_or(font)
}

fn program<'a>(document: &'a Document, font: &'a Dictionary) -> Option<(&'static str, &'a Object)> {
    let descriptor = dict_entry(document, holder(document, font), "FontDescriptor")?;
    ["FontFile", "FontFile2", "FontFile3"]
        .into_iter()
        .find_map(|key| Some((key, entry(document, descriptor, key)?)))
}

fn outlines<'a>(document: &'a Document, font: &'a Dictionary) -> Option<&'a Object> {
    let program = program(document, font).map(|(_, program)| program);
    program.or_else(|| entry(document, font, "CharProcs"))
}

/// Numbers that stand for what fonts consist of.
struct Hashes<'a> {
    document: &'a Document,
    /// Those of indirect objects, by how deep they are in a font. Objects can
    /// lead to each other in very many ways.
    known: HashMap<(ObjectId, usize), u64>,
}

impl<'a> Hashes<'a> {
    fn new(document: &'a Document) -> Self {
        Self {
            document,
            known: HashMap::new(),
        }
    }

    /// Stands for the letters that a font lists, by its outlines and its tables.
    /// `None` when it lists nothing.
    fn letters_of(&mut self, font: &Dictionary) -> Option<u64> {
        let document = self.document;
        let encoding = dict_entry(document, font, "Encoding");
        let parts = [
            outlines(document, font),
            entry(document, font, "FirstChar"),
            entry(document, font, "Widths"),
            entry(document, font, "ToUnicode"),
            entry(document, holder(document, font), "W"),
            encoding.and_then(|encoding| entry(document, encoding, "Differences")),
        ];
        let lists_any = parts.iter().any(Option::is_some);
        lists_any.then(|| {
            let mut hasher = DefaultHasher::new();
            for part in parts {
                self.add(part.unwrap_or(&Object::Null), &mut hasher, 0);
            }
            hasher.finish()
        })
    }

    /// Stands for the outlines of a font alone.
    fn outlines(&mut self, font: &Dictionary) -> Option<u64> {
        let mut hasher = DefaultHasher::new();
        self.add(outlines(self.document, font)?, &mut hasher, 0);
        Some(hasher.finish())
    }

    fn add(&mut self, object: &Object, hasher: &mut DefaultHasher, depth: usize) {
        const DIRECT: ObjectId = (0, 0);
        if depth > MAX_DEPTH {
            return;
        }
        let (object, id) = resolve_held(self.document, object, DIRECT);
        let known = self.known.get(&(id, depth)).copied();
        let hash = known.unwrap_or_else(|| {
            let mut own = DefaultHasher::new();
            self.add_parts(object, &mut own, depth);
            own.finish()
        });
        if id != DIRECT {
            self.known.insert((id, depth), hash);
        }
        // The same for an object that is written in its place.
        hash.hash(hasher);
    }

    fn add_parts(&mut self, object: &Object, hasher: &mut DefaultHasher, depth: usize) {
        match object {
            Object::Array(items) => {
                items.len().hash(hasher);
                for item in items {
                    self.add(item, hasher, depth + 1);
                }
            }
            Object::Dictionary(dict) => {
                let sorted: BTreeMap<&Vec<u8>, &Object> = dict.iter().collect();
                for (key, value) in sorted {
                    key.hash(hasher);
                    self.add(value, hasher, depth + 1);
                }
            }
            Object::Stream(stream) => stream.content.hash(hasher),
            // A whole number can be written in two ways.
            Object::Integer(number) => (*number as f64 * 1000.0).round().to_bits().hash(hasher),
            Object::Real(number) => (f64::from(*number) * 1000.0).round().to_bits().hash(hasher),
            other => format!("{other:?}").hash(hasher),
        }
    }
}

// ---------------------------------------------------------------------------
// What is drawn
// ---------------------------------------------------------------------------

/// How a font takes its strings apart.
enum Split {
    Bytes(usize),
    Table(Box<FontMetrics>),
    Unknown,
}

/// The fonts of a document and the codes that its pages, forms and patterns draw
/// with them. Content is read piece by piece, whether a page leads to it or not.
struct Drawn<'a> {
    document: &'a Document,
    fonts: HashMap<*const Dictionary, (&'a Dictionary, Option<Codes>)>,
    splits: HashMap<*const Dictionary, Split>,
    /// The fonts of all lists by name, for content without a list of its own.
    by_name: HashMap<&'a [u8], Vec<&'a Dictionary>>,
    /// Where the font of a string is not clear, whether each that it may be
    /// counts, or none.
    is_wide: bool,
    /// The fonts that a string without one may have.
    around: Rc<Vec<&'a Dictionary>>,
    page_tells_texts: bool,
}

impl<'a> Drawn<'a> {
    fn read(document: &'a Document, is_wide: bool, budget: &mut Budget) -> Result<Self> {
        let mut drawn = Self {
            document,
            fonts: HashMap::new(),
            splits: HashMap::new(),
            by_name: HashMap::new(),
            is_wide,
            around: Rc::default(),
            page_tells_texts: false,
        };
        for object in document.objects.values() {
            let dict = match object {
                Object::Dictionary(dict) => dict,
                Object::Stream(stream) => &stream.dict,
                _ => continue,
            };
            let kinds = ["Type0", "Type1", "MMType1", "TrueType", "Type3"];
            let is_font = is_name(document, dict, "Type", "Font")
                && kinds
                    .iter()
                    .any(|kind| is_name(document, dict, "Subtype", kind));
            if is_font {
                drawn.add_font(dict);
            }
            drawn.list(dict_entry(document, dict, "Resources").unwrap_or(dict));
        }
        if is_wide {
            drawn.around = Rc::new(drawn.fonts.values().map(|(font, _)| *font).collect());
        }
        let shown: Vec<ObjectId> = document.get_pages().into_values().collect();
        let known: HashSet<ObjectId> = shown.iter().copied().collect();
        let hidden = document.objects.iter().filter(|(id, object)| {
            let page = object.as_dict();
            page.is_ok_and(|page| page.has(b"Contents")) && !known.contains(id)
        });
        for page in shown.into_iter().chain(hidden.map(|(id, _)| *id)) {
            let resources = page_resources(document, page).map(|resources| resources.dict);
            let bytes = page_content(document, page, budget)?.0;
            drawn.add_content(&bytes, resources, false);
        }
        for object in document.objects.values() {
            if let Object::Stream(form) = object
                && form.dict.has(b"BBox")
                && !form.dict.has(b"ShadingType")
                && let Some(bytes) = budget.decode(document, form)?
            {
                let resources = dict_entry(document, &form.dict, "Resources");
                drawn.add_content(&bytes, resources, true);
            }
        }
        Ok(drawn)
    }

    fn add_font(&mut self, font: &'a Dictionary) {
        let entry = || (font, Some(Codes::default()));
        self.fonts
            .entry(std::ptr::from_ref(font))
            .or_insert_with(entry);
    }

    /// Notes the fonts of a list of resources, and whether it has texts.
    fn list(&mut self, resources: &'a Dictionary) {
        let document = self.document;
        let has_text = |(_, list): (&Vec<u8>, &Object)| {
            let list = resolve_held(document, list, (0, 0)).0.as_dict();
            list.is_ok_and(|list| list.has(b"ActualText"))
        };
        let lists = dict_entry(document, resources, "Properties");
        self.page_tells_texts |= lists.is_some_and(|lists| lists.iter().any(has_text));
        for (name, font) in dict_entry(document, resources, "Font")
            .into_iter()
            .flat_map(Dictionary::iter)
        {
            if let Ok(font) = resolve_held(document, font, (0, 0)).0.as_dict() {
                self.add_font(font);
                let named = self.by_name.entry(name).or_default();
                if !named.iter().any(|known| std::ptr::eq(*known, font)) {
                    named.push(font);
                }
            }
        }
    }

    fn named(&self, resources: Option<&'a Dictionary>, name: &[u8]) -> Vec<&'a Dictionary> {
        let document = self.document;
        let own = resources
            .and_then(|resources| dict_entry(document, resources, "Font"))
            .and_then(|fonts| {
                resolve_held(document, fonts.get(name).ok()?, (0, 0))
                    .0
                    .as_dict()
                    .ok()
            });
        match own {
            Some(font) => vec![font],
            None => {
                let named = self.by_name.get(name).cloned().unwrap_or_default();
                if self.is_wide || named.len() == 1 {
                    named
                } else {
                    Vec::new()
                }
            }
        }
    }

    fn add_content(&mut self, bytes: &[u8], resources: Option<&'a Dictionary>, is_form: bool) {
        let mut known: HashMap<Vec<u8>, Rc<Vec<&'a Dictionary>>> = HashMap::new();
        // Content that selects no font goes on with the one around it.
        let mut fonts = Rc::clone(&self.around);
        let mut saved = Vec::new();
        let mut operations = Operations::new(bytes);
        while let Ok(Some(operator)) = operations.next() {
            match operator {
                b"q" => saved.push(Rc::clone(&fonts)),
                b"Q" => fonts = saved.pop().unwrap_or(fonts),
                b"BDC" => self.page_tells_texts |= operations.actual_text().is_some(),
                b"Tf" => {
                    let name = operations.names().next().unwrap_or_default();
                    let named = known.entry(name.clone());
                    fonts =
                        Rc::clone(named.or_insert_with(|| Rc::new(self.named(resources, &name))));
                }
                b"Tj" | b"TJ" | b"'" | b"\"" => {
                    for text in operations.texts() {
                        let text = string_bytes(&bytes[text.start..text.end]);
                        for font in fonts.iter() {
                            self.draw(font, &text, is_form);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn draw(&mut self, font: &'a Dictionary, text: &[u8], is_form: bool) {
        let key = std::ptr::from_ref(font);
        let Some((_, Some(codes))) = self.fonts.get_mut(&key) else {
            return;
        };
        codes.in_forms |= is_form;
        let document = self.document;
        let split = self.splits.entry(key).or_insert_with(|| {
            if !is_name(document, font, "Subtype", "Type0") {
                return Split::Bytes(1);
            }
            let is_plain = ["Identity-H", "Identity-V"]
                .iter()
                .any(|name| is_name(document, font, "Encoding", name));
            if is_plain {
                return Split::Bytes(2);
            }
            let metrics = parse_font(document, &Object::Dictionary(font.clone()), 0);
            metrics.map_or(Split::Unknown, |metrics| Split::Table(Box::new(metrics)))
        });
        let code = |bytes: &[u8]| CodeKey {
            len: bytes.len() as u8,
            value: code_value(bytes),
        };
        let is_read = match split {
            Split::Bytes(length) => {
                for bytes in text.chunks(*length) {
                    codes.add(code(bytes), 1);
                }
                true
            }
            Split::Table(metrics) => metrics
                .for_each_code(text, 0, |found| {
                    codes.add(code(&text[found.start..found.end]), 1);
                    Ok(())
                })
                .is_ok(),
            Split::Unknown => false,
        };
        if !is_read && let Some((_, codes)) = self.fonts.get_mut(&key) {
            *codes = None;
        }
    }

    /// The drawn codes of all fonts with the same letters; `None` when they are
    /// not known.
    fn by_letters(&self) -> HashMap<u64, Option<Codes>> {
        let mut found: HashMap<u64, Option<Codes>> = HashMap::new();
        let mut hashes = Hashes::new(self.document);
        for (font, codes) in self.fonts.values() {
            let Some(letters) = hashes.letters_of(font) else {
                continue;
            };
            let all = found
                .entry(letters)
                .or_insert_with(|| Some(Codes::default()));
            let had_some = all.as_ref().is_some_and(|all| all.len() > 0);
            match (&mut *all, codes) {
                (Some(all), Some(codes)) => {
                    for code in &codes.order {
                        all.add(*code, codes.counts[code]);
                    }
                    // Several fonts: which of them comes first is not known.
                    all.in_forms |= codes.in_forms || had_some && codes.len() > 0;
                }
                _ => *all = None,
            }
        }
        found
    }
}

// ---------------------------------------------------------------------------
// Fonts that were written again
// ---------------------------------------------------------------------------

fn check_new(document: &Document, font: &Dictionary, drawn: &Codes) -> Found {
    let is_type3 = is_name(document, font, "Subtype", "Type3");
    // The fonts of a typeface can share their first glyph, the box for letters
    // that are missing. It says nothing about the text.
    let is_drawn = |code: u32| {
        drawn.has(&CodeKey {
            len: 1,
            value: code,
        }) || is_type3 && code == 0
    };
    let number = |object: &Object| object.as_float().unwrap_or(0.0);

    let first = entry(document, font, "FirstChar").map_or(0, |first| number(first) as u32);
    for (code, width) in (first..).zip(array_entry(document, font, "Widths")) {
        if number(resolve_held(document, width, (0, 0)).0) != 0.0 && !is_drawn(code) {
            return Err(WIDTHS);
        }
    }
    let own = holder(document, font);
    for (key, numbers) in [("W", 1), ("W2", 3)] {
        if listed_widths(document, array_entry(document, own, key), numbers) > drawn.len() {
            return Err(WIDTHS);
        }
    }

    let mut code = 0;
    let encoding = dict_entry(document, font, "Encoding");
    for item in encoding.map_or(&[][..], |encoding| {
        array_entry(document, encoding, "Differences")
    }) {
        match item {
            Object::Name(_) if !is_drawn(code) => return Err(NAMES),
            Object::Name(_) => code += 1,
            other => code = number(other) as u32,
        }
    }
    let texts = lenient_to_unicode(document, font);
    if texts.keys().any(|code| !drawn.has(code)) {
        return Err(TEXTS);
    }
    if let Some(glyphs) = dict_entry(document, font, "CharProcs")
        && glyphs.len() > drawn.len() + 1
    {
        return Err(OUTLINES);
    }

    let descriptor = dict_entry(document, own, "FontDescriptor");
    if descriptor.is_some_and(|descriptor| descriptor.has(b"CharSet") || descriptor.has(b"CIDSet"))
    {
        return Err(NAMES);
    }
    if !is_in_order(document, font, drawn) {
        return Err(ORDER);
    }
    let Some((kind, program)) = program(document, font) else {
        return Ok(());
    };
    let program = program.as_stream().map_err(|_| UNREADABLE)?;
    let program = decode_bounded(document, program, Leftovers::Skip).map_err(|_| UNREADABLE)?;
    let names = match kind {
        "FontFile2" => {
            let has_more = has_unused_glyphs(&program, drawn.len()).ok_or(UNREADABLE)?;
            return if has_more { Err(OUTLINES) } else { Ok(()) };
        }
        "FontFile3" => {
            let table = cff::Table::parse(&program).ok_or(UNREADABLE)?;
            let glyphs = 1..table.number_of_glyphs();
            if table.glyph_cid(GlyphId(0)).is_some() {
                return if glyphs.len() > drawn.len() {
                    Err(OUTLINES)
                } else {
                    Ok(())
                };
            }
            glyphs
                .map(|glyph| table.glyph_name(GlyphId(glyph)).unwrap_or_default().into())
                .collect()
        }
        _ => type1_names(&program).ok_or(UNREADABLE)?,
    };
    // Glyphs are called after their codes. The parts of accented letters have
    // their usual names.
    let parts: HashSet<char> = texts.values().flat_map(|text| text.nfd()).collect();
    let mut own_glyphs = 0;
    for name in names {
        let code = name.strip_prefix('g').and_then(|code| code.parse().ok());
        let part = glyph_name_text(name.as_bytes());
        match code {
            Some(code) if is_drawn(code) => own_glyphs += 1,
            Some(_) => return Err(OUTLINES),
            None if name == ".notdef" => {}
            None if part.is_some_and(|part| {
                part.chars()
                    .all(|letter| parts.contains(&letter) || !letter.is_alphanumeric())
            }) => {}
            None => return Err(NAMES),
        }
    }
    if own_glyphs > drawn.len() {
        Err(OUTLINES)
    } else {
        Ok(())
    }
}

/// For how many letters a list of widths of a composite font has `numbers`.
fn listed_widths(document: &Document, list: &[Object], numbers: usize) -> usize {
    let mut items = list
        .iter()
        .map(|item| resolve_held(document, item, (0, 0)).0);
    let mut count = 0usize;
    while let (Some(first), Some(second)) = (items.next(), items.next()) {
        match second {
            Object::Array(widths) => count += widths.len() / numbers,
            last => {
                let range = last.as_i64().unwrap_or(0) - first.as_i64().unwrap_or(0) + 1;
                count = count.saturating_add(usize::try_from(range).unwrap_or(0));
                items.by_ref().take(numbers).for_each(drop);
            }
        }
    }
    count
}

/// Whether a TrueType program has outlines behind its first `drawn` glyphs that
/// are no part of another glyph.
fn has_unused_glyphs(program: &[u8], drawn: usize) -> Option<bool> {
    let face = Face::parse(program, 0).ok()?;
    let table = |tag: &[u8; 4]| face.raw_face().table(Tag::from_bytes(tag));
    let count = NonZeroU16::new(face.number_of_glyphs())?;
    let format = face.tables().head.index_to_location_format;
    let loca = loca::Table::parse(count, format, table(b"loca")?)?;
    let outlines = table(b"glyf")?;
    let word =
        |data: &[u8], at: usize| Some(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]));
    let (mut parts, mut more) = (HashSet::new(), Vec::new());
    for glyph in 1..face.number_of_glyphs() {
        let range = loca.glyph_range(GlyphId(glyph));
        let Some(data) = range.and_then(|range| outlines.get(range)) else {
            continue;
        };
        if usize::from(glyph) > drawn {
            more.push(glyph);
        }
        // Fewer than no contours: it is made of parts.
        let mut at = (word(data, 0)? > i16::MAX as u16).then_some(10);
        while let Some(part) = at {
            let (flags, number) = (word(data, part)?, word(data, part + 2)?);
            parts.insert(number);
            let offsets = if flags & 1 != 0 { 4 } else { 2 };
            let scale = match flags & 0xC8 {
                0x08 => 2,
                0x40 => 4,
                0x80 => 8,
                _ => 0,
            };
            at = (flags & 0x20 != 0).then_some(part + 4 + offsets + scale);
        }
    }
    Some(more.iter().any(|glyph| !parts.contains(glyph)))
}

/// The names in the encrypted part of a written Type 1 program.
fn type1_names(program: &[u8]) -> Option<Vec<String>> {
    let after = |data: &[u8], word: &[u8]| {
        let place = data.windows(word.len()).position(|part| part == word)?;
        Some(place + word.len())
    };
    let mut key = 55_665u16;
    let plain: Vec<u8> = program[after(program, b"eexec\n")?..]
        .iter()
        .map(|byte| {
            let plain = byte ^ (key >> 8) as u8;
            key = u16::from(*byte)
                .wrapping_add(key)
                .wrapping_mul(52_845)
                .wrapping_add(22_719);
            plain
        })
        .collect();
    let mut rest = &plain[after(&plain, b"/CharStrings")?..];
    let mut names = Vec::new();
    // `/name length RD data`
    while let Some(start) = after(rest, b"/") {
        rest = &rest[start..];
        let head = String::from_utf8_lossy(&rest[..rest.len().min(80)]).into_owned();
        let mut words = head.split(' ');
        if let (Some(name), Some(length), Some("RD")) = (words.next(), words.next(), words.next())
            && let Ok(bytes) = length.parse::<usize>()
        {
            rest = rest.get(name.len() + length.len() + 5 + bytes..)?;
            names.push(name.to_string());
        }
    }
    Some(names)
}
