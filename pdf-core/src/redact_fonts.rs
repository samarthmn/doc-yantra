//! Zone 1 — keeps fonts in step with the text a document still draws.
//!
//! A font lists its letters as outlines, widths, glyph names and code-to-text
//! tables. After content was dropped from a page, [`rebuild_fonts`] writes
//! every font that draws less than before again, from the letters that are
//! still drawn, and numbers its character codes in the order in which the
//! document now draws them.
//!
//! How to use it:
//! 1. [`name_fonts`] right after loading, so every font is an object of its own.
//! 2. [`census`] with [`Extent::WholeFile`], before anything is removed.
//! 3. Remove and rewrite content. Fonts keep their object numbers here.
//! 4. [`rebuild_fonts`], then copy only what the pages use into the output.
//! 5. Compare the text and places of what [`RebuiltFonts`] names (`redact_places`).
//!
//! A file can hold several copies of one font, and every copy can list the same
//! letters, so the copies of a font that draws less are written again too. All
//! other fonts stay as they are. A font that has to be written again and cannot
//! be is refused with the typed code [`NOT_REDUCIBLE`]; the old font is never
//! left in place.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::content_tokens::{BrokenContent, OperandKind, Operations, is_show, string_bytes};
use crate::error::{PdfCoreError, Result};
use crate::prune::{Leftovers, decode_bounded};
use crate::redact_cff::{CffFont, Keys, cff_table, glyph_name};
use crate::redact_document::{
    Resources, own_resources, page_content_streams, page_resources, resolve_held, resource_category,
};
use crate::redact_glyph_names::encoding_glyph_name;
use crate::redact_lines::{self, Letter, ToldTexts, write_lines};
use crate::redact_outline::{Work, join};
use crate::redact_pure::{
    CFF_STEPS_PER_BYTE, CidCodeMap, CodeKey, FontMetrics, FontWidths, MAX_TJ_ITEMS, Matrix,
    WritingMode, base_encoding_char, base_encoding_glyph_name, cid_system_ordering, code_value,
    glyph_name_text, glyph_text_map, lenient_to_unicode, parse_font, parse_type3_glyph_prefix,
    simple_font_text,
};
use crate::redact_spans::{Compared, Group, JoinedTexts, KnownText, Syllable, Syllables};
use crate::redact_truetype::{self, GlyphFinder, Lookup, Reduced};
use crate::redact_type1::{self, Type1Font};
use crate::redact_write::{is_second_name, second_name};

/// The detail code of every refusal of this module.
pub(crate) const NOT_REDUCIBLE: &str = "font_not_reducible";

// What the font step may do for one file, both censuses and the writing of the
// fonts together.
/// Decoded content read.
const MAX_CONTENT_BYTES: usize = 1024 * 1024 * 1024;
/// Repeated forms, counted with the fonts they use.
const MAX_REPEATS: usize = 100_000_000;
/// Bytes of font parts read and written. A part counts again for every font
/// that uses it.
const MAX_FONT_BYTES: usize = 1024 * 1024 * 1024;
/// Outline points of all letters that are written again.
const MAX_FONT_POINTS: usize = 40_000_000;
/// Widths, code maps and boxes held for composite fonts.
const MAX_METRIC_ENTRIES: usize = 32_000_000;
/// Changes of the font between strings, and names of fonts.
const MAX_FONT_CHANGES: usize = 4_000_000;
/// Texts held to compare them with what the pages say.
const MAX_LISTED_TEXTS: usize = 4_000_000;
/// Different codes that all fonts draw, each font for itself.
const MAX_DRAWN_CODES: usize = 4_000_000;
/// Fonts named by content that cannot be read, over all such content.
const MAX_UNREAD_FONTS: usize = 2_000_000;

/// Deepest nesting of forms, patterns and glyph procedures.
const MAX_CONTENT_DEPTH: usize = 24;
/// Deepest nesting of objects searched for font resources.
const MAX_OBJECT_DEPTH: usize = 256;
/// Least ascent and descent of a line whose letters are all very flat. Readers
/// do not believe a line height much below half the text size.
const FLAT_LINE: (f64, f64) = (750.0, -250.0);
const MIN_LINE_HEIGHT: f64 = 500.0;
const SPACE: u8 = b' ';
/// Resources that lead to more content.
const NESTED_CATEGORIES: [&[u8]; 3] = [b"XObject", b"Pattern", b"ExtGState"];

fn refuse(reason: impl Into<String>) -> PdfCoreError {
    PdfCoreError::TextUnsupported {
        code: NOT_REDUCIBLE,
        message: format!(
            "a font of the remaining text cannot be written again: {}",
            reason.into()
        ),
    }
}

fn too_much(what: &str) -> PdfCoreError {
    PdfCoreError::ResourceLimit(format!("{what} exceeds the font census limit"))
}

fn follow<'a>(document: &'a Document, object: &'a Object) -> &'a Object {
    resolve_held(document, object, (0, 0)).0
}

fn entry<'a>(document: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    match follow(document, dict.get(key).ok()?) {
        Object::Null => None,
        object => Some(object),
    }
}

fn name_entry<'a>(document: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    entry(document, dict, key)?.as_name().ok()
}

fn dict_entry<'a>(
    document: &'a Document,
    dict: &'a Dictionary,
    key: &[u8],
) -> Option<&'a Dictionary> {
    entry(document, dict, key)?.as_dict().ok()
}

fn array_entry<'a>(
    document: &'a Document,
    dict: &'a Dictionary,
    key: &[u8],
) -> Option<&'a Vec<Object>> {
    entry(document, dict, key)?.as_array().ok()
}

fn number_of(document: &Document, object: &Object) -> Option<f64> {
    match follow(document, object) {
        Object::Integer(value) => Some(*value as f64),
        Object::Real(value) if value.is_finite() => Some(f64::from(*value)),
        _ => None,
    }
}

fn number_object(value: f64) -> Object {
    if value.fract() == 0.0 && value.abs() < 1e9 {
        Object::Integer(value as i64)
    } else {
        Object::Real(value as f32)
    }
}

/// Work left for the fonts of one file. A census takes over what is left after
/// the one before it, and hands on what it leaves.
#[derive(Debug, Clone)]
struct Budget {
    content: usize,
    repeats: usize,
    bytes: usize,
    points: usize,
    metrics: usize,
    font_changes: usize,
    texts: usize,
    codes: usize,
    unread_fonts: usize,
    /// Decoded sizes of parts, by object.
    sizes: HashMap<ObjectId, usize>,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            content: MAX_CONTENT_BYTES,
            repeats: MAX_REPEATS,
            bytes: MAX_FONT_BYTES,
            points: MAX_FONT_POINTS,
            metrics: MAX_METRIC_ENTRIES,
            font_changes: MAX_FONT_CHANGES,
            texts: MAX_LISTED_TEXTS,
            codes: MAX_DRAWN_CODES,
            unread_fonts: MAX_UNREAD_FONTS,
            sizes: HashMap::new(),
        }
    }
}

/// Takes `amount` from what is `left`; `what` names it in the refusal.
fn take(left: &mut usize, amount: usize, what: &str) -> Result<()> {
    *left = left.checked_sub(amount).ok_or_else(|| too_much(what))?;
    Ok(())
}

impl Budget {
    fn spend(&mut self, bytes: usize) -> Result<()> {
        take(&mut self.bytes, bytes, "the size of all font parts")
    }

    fn spend_points(&mut self, points: usize) -> Result<()> {
        take(&mut self.points, points, "the detail of all letters")
    }

    fn spend_texts(&mut self, count: usize) -> Result<()> {
        take(
            &mut self.texts,
            count,
            "the size of all code-to-text tables",
        )
    }

    /// Pays for reading every part of a font once, except its program.
    fn spend_on(&mut self, document: &Document, font: &Dictionary) -> Result<()> {
        let mut holders = vec![font];
        holders.extend(descendant_of(document, font).and_then(|(font, _)| font.as_dict().ok()));
        for holder in holders {
            for key in [
                b"Encoding".as_slice(),
                b"ToUnicode",
                b"Widths",
                b"W",
                b"W2",
                b"CIDToGIDMap",
                b"CharProcs",
            ] {
                self.spend_on_part(document, holder.get(key).ok())?;
            }
            if let Some(encoding) = dict_entry(document, holder, b"Encoding") {
                self.spend_on_part(document, encoding.get(b"Differences").ok())?;
            }
        }
        Ok(())
    }

    fn spend_on_part(&mut self, document: &Document, part: Option<&Object>) -> Result<()> {
        // A direct object belongs to one font, so the file's size bounds it.
        let Some(Object::Reference(id)) = part else {
            return Ok(());
        };
        let size = match self.sizes.get(id) {
            Some(size) => *size,
            None => {
                let size = match document.get_object(*id) {
                    Ok(Object::Stream(stream)) => decode_bounded(document, stream, Leftovers::Skip)
                        .map_or(stream.content.len(), |data| data.len()),
                    Ok(object) => shallow_size(object, 0),
                    Err(_) => 0,
                };
                self.sizes.insert(*id, size);
                size
            }
        };
        self.spend(size)
    }
}

/// About how many bytes the lists in a font part take.
fn shallow_size(object: &Object, depth: usize) -> usize {
    let inside = |item| shallow_size(item, depth + 1);
    16 + match object {
        Object::Array(items) if depth < 3 => items.iter().map(inside).sum(),
        Object::Dictionary(dict) if depth < 3 => dict.iter().map(|(_, item)| inside(item)).sum(),
        _ => 0,
    }
}

/// The first descendant of a composite font, and its object.
fn descendant_of<'a>(
    document: &'a Document,
    font: &'a Dictionary,
) -> Option<(&'a Object, ObjectId)> {
    let first = array_entry(document, font, b"DescendantFonts")?.first()?;
    Some(resolve_held(document, first, (0, 0)))
}

/// A direct copy of a small object, with the references in it followed.
fn direct_copy(document: &Document, object: &Object, depth: usize) -> Object {
    if depth > 4 {
        return Object::Null;
    }
    match follow(document, object) {
        Object::Array(items) => Object::Array(
            items
                .iter()
                .map(|item| direct_copy(document, item, depth + 1))
                .collect(),
        ),
        Object::Dictionary(dict) => {
            let mut copy = Dictionary::new();
            for (key, value) in dict.iter() {
                copy.set(key.clone(), direct_copy(document, value, depth + 1));
            }
            Object::Dictionary(copy)
        }
        Object::Stream(_) => Object::Null,
        other => other.clone(),
    }
}

// ---------------------------------------------------------------------------
// Census
// ---------------------------------------------------------------------------

/// What a census covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Extent {
    /// Everything in the file: also templates, pages outside the page tree,
    /// and forms, patterns and Type 3 glyphs that nothing draws.
    WholeFile,
    /// What the pages draw, or name so that it stays in the output, with
    /// every appearance of their annotations.
    Drawn,
}

/// The codes one font draws.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DrawnCodes {
    counts: BTreeMap<CodeKey, u64>,
    /// How often a form that uses the font is drawn again.
    repeats: u64,
}

/// Streams that could not be read, by what they may draw with.
#[derive(Debug, Default)]
struct Unreadable {
    streams: BTreeSet<ObjectId>,
    /// These may use any font.
    any_font: BTreeSet<ObjectId>,
    /// The fonts that a stream's own resources name.
    by_font: BTreeMap<ObjectId, BTreeSet<ObjectId>>,
}

/// Operands whose operator is in a later stream of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unfinished {
    Show,
    Selection,
}

/// Which font the strings of one stream use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Strings {
    /// The font from a byte offset on, listed when it changes.
    fonts: Vec<(usize, Option<ObjectId>)>,
    /// Stands for the places of all strings. A stream is read together with
    /// the others of its page but written on its own, and both must see the
    /// same strings.
    places: u64,
    /// The fonts that the stream selects, by the names it uses.
    names: BTreeMap<Vec<u8>, ObjectId>,
    /// The texts of marked content that it finds by name.
    marks: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Spacing or scale of the text was set before the stream.
    goes_on: bool,
    /// What the last operands of the stream are for, when their operator is in
    /// a later stream.
    ends_in: Option<Unfinished>,
}

impl Strings {
    fn next_place(places: u64, start: usize) -> u64 {
        (places ^ start as u64)
            .wrapping_mul(0x0100_0000_01B3)
            .wrapping_add(1)
    }

    /// The font of the string at a place.
    fn font_at(&self, place: usize) -> Option<ObjectId> {
        let span = self.fonts.partition_point(|(start, _)| *start <= place);
        span.checked_sub(1).and_then(|span| self.fonts[span].1)
    }
}

/// Where a list of fonts by name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FontList {
    /// The object is the list.
    Object(ObjectId),
    /// The object is a resource dictionary with the list in it, or without
    /// one so far.
    InResources(ObjectId),
    /// The object has a resource dictionary in it, and that has the list.
    InHolder(ObjectId),
    /// The stream has no resources and finds its fonts in those of a page.
    Borrowed { stream: ObjectId, page: ObjectId },
}

/// Which codes each font of a document draws, and which font each string of
/// each stream uses.
#[derive(Debug, Default)]
pub(crate) struct Census {
    /// Every font that is selected or named, by its object.
    fonts: BTreeMap<ObjectId, DrawnCodes>,
    /// The fonts that draw, by first drawing, and their codes likewise.
    order: Vec<ObjectId>,
    code_order: BTreeMap<ObjectId, Vec<CodeKey>>,
    /// Strings drawn with no font that can be found, and the names they give.
    unresolved: u64,
    missing: BTreeSet<Vec<u8>>,
    /// The fonts that content finds in each list.
    lists: BTreeMap<FontList, BTreeSet<ObjectId>>,
    unreadable: Unreadable,
    /// The strings of every stream that was read.
    strings: BTreeMap<ObjectId, Strings>,
    /// Why a font cannot be written again, found while reading content.
    obstacles: BTreeMap<ObjectId, &'static str>,
    /// Fonts with one-byte codes that draw code 32 with word spacing.
    spaced: BTreeSet<ObjectId>,
    /// How fonts with several-byte codes read a string.
    metrics: BTreeMap<ObjectId, FontMetrics>,
    /// What the texts on the pages say about the text of a code.
    syllables: Syllables,
    /// What this census left of the work for the file.
    left: Budget,
}

impl Census {
    fn count(&self, font: ObjectId, code: CodeKey) -> u64 {
        let drawn = self.fonts.get(&font);
        let count = drawn.and_then(|drawn| drawn.counts.get(&code));
        count.copied().unwrap_or(0)
    }

    /// Content that cannot be read may draw with the font.
    fn may_be_used_unread(&self, font: ObjectId) -> bool {
        !self.unreadable.any_font.is_empty() || self.unreadable.by_font.contains_key(&font)
    }
}

/// Counts the drawn codes of every font. Fonts that are direct objects count
/// as fonts that cannot be found, so call [`name_fonts`] first.
pub(crate) fn census(document: &Document, extent: Extent) -> Result<Census> {
    census_after(document, extent, None)
}

/// [`census`], after content was dropped from the file that `source` counted.
fn census_after(document: &Document, extent: Extent, source: Option<&Census>) -> Result<Census> {
    let mut budget = source.map_or_else(Budget::default, |source| source.left.clone());
    let by_first_use = match source {
        Some(source) => fonts_by_first_use(document, source, &mut budget)?,
        None => BTreeSet::new(),
    };
    let mut walk = Walk {
        document,
        source: source.map(|source| &source.syllables),
        by_first_use,
        census: Census::default(),
        seen: HashMap::new(),
        looked_around: false,
        syllable: None,
        tables: HashMap::new(),
        joined: HashMap::new(),
        open_group: None,
        budget,
    };
    let pages: Vec<ObjectId> = document.get_pages().into_values().collect();
    for page in &pages {
        walk.page(*page)?;
    }
    if extent == Extent::WholeFile {
        walk.everything_else(&pages.into_iter().collect())?;
    }
    walk.census.left = walk.budget;
    Ok(walk.census)
}

/// The part of the graphics state that decides which font a string uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
struct TextState {
    font: Option<ObjectId>,
    /// Word spacing is not zero.
    spaced: bool,
    /// Spacing or scale of the text may be unusual.
    changed: bool,
}

/// Where content is drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Place {
    depth: usize,
    /// Inside the glyph of a Type 3 font.
    in_glyph: bool,
}

impl Place {
    fn inner(self) -> Self {
        Self {
            depth: self.depth + 1,
            ..self
        }
    }
}

/// A form with all that decides what its strings mean, but for the resources
/// of the content around it.
type FormUse = (ObjectId, Option<*const Dictionary>, TextState, bool);

/// What reading a form gave.
#[derive(Clone, Default)]
struct FormFonts {
    /// The fonts it draws with, forms inside it included.
    fonts: BTreeSet<ObjectId>,
    /// The resources around it, when it looked for something there.
    around: Option<Vec<*const Dictionary>>,
}

/// Where content looks for the resources that it names.
#[derive(Clone, Default)]
struct Scope<'a> {
    /// The nearest resources first and those of the page last. Viewers look
    /// further when the nearest ones do not have an entry, but not all of them
    /// in the same places.
    levels: Vec<Resources<'a>>,
    /// The appearance without resources that the content belongs to.
    borrower: Option<ObjectId>,
    /// The content of a pattern. Not all viewers look further than its own
    /// resources.
    is_pattern: bool,
    /// The nearest resources belong to the pattern.
    has_own: bool,
}

impl<'a> Scope<'a> {
    fn of(resources: Option<Resources<'a>>) -> Self {
        Self {
            levels: resources.into_iter().collect(),
            ..Self::default()
        }
    }

    fn of_pattern(&self) -> Self {
        Self {
            is_pattern: true,
            has_own: false,
            ..self.clone()
        }
    }

    /// The scope of content inside this one, with resources of its own or not.
    fn inside(&self, own: Option<Resources<'a>>) -> Self {
        let Some(own) = own else {
            return self.clone();
        };
        let around = self.levels.iter().copied();
        Self {
            levels: std::iter::once(own)
                .chain(around.filter(|around| !std::ptr::eq(around.dict, own.dict)))
                .collect(),
            borrower: None,
            is_pattern: self.is_pattern,
            has_own: true,
        }
    }

    fn nearest(&self) -> Option<Resources<'a>> {
        self.levels.first().copied()
    }

    fn around(&self) -> Vec<*const Dictionary> {
        let levels = self.levels.iter().skip(1);
        levels
            .map(|resources| std::ptr::from_ref(resources.dict))
            .collect()
    }
}

/// Where the list of fonts of `resources` is, or belongs.
fn font_list(document: &Document, resources: Resources<'_>) -> FontList {
    if let Ok(list @ Object::Reference(_)) = resources.dict.get(b"Font") {
        return FontList::Object(resolve_held(document, list, resources.holder).1);
    }
    let holder = document.get_object(resources.holder);
    let is_holder = |dict: &Dictionary| std::ptr::eq(dict, resources.dict);
    match holder {
        Ok(Object::Dictionary(dict)) if is_holder(dict) => FontList::InResources(resources.holder),
        _ => FontList::InHolder(resources.holder),
    }
}

struct Walk<'a> {
    document: &'a Document,
    source: Option<&'a Syllables>,
    /// [`fonts_by_first_use`] of the source.
    by_first_use: BTreeSet<ObjectId>,
    census: Census,
    seen: HashMap<FormUse, FormFonts>,
    /// The content being read looked beyond its nearest resources.
    looked_around: bool,
    budget: Budget,
    /// The text that stands for the letters being read.
    syllable: Option<Syllable>,
    /// The code-to-text tables of fonts that such texts use; `None` for a font
    /// without one.
    tables: HashMap<ObjectId, Option<Texts>>,
    /// The fonts drawn so far whose table lists texts of syllables.
    joined: HashMap<ObjectId, Option<Rc<JoinedTexts>>>,
    /// A letter with such a text, and what was drawn right after it.
    open_group: Option<Group>,
}

impl<'a> Walk<'a> {
    fn page(&mut self, page_id: ObjectId) -> Result<()> {
        let document = self.document;
        let Ok(page) = document.get_dictionary(page_id) else {
            return Ok(());
        };
        let streams = page_content_streams(document, page);
        let scope = Scope::of(page_resources(document, page_id));
        self.content(&streams, &scope, TextState::default(), Place::default())?;
        for annotation in array_entry(document, page, b"Annots").into_iter().flatten() {
            if let Ok(annotation) = follow(document, annotation).as_dict() {
                self.appearances(annotation, &scope)?;
            }
        }
        Ok(())
    }

    /// Every state of every appearance, and the icons of buttons. Viewers draw
    /// each of these streams, whatever kind it says it is.
    fn appearances(&mut self, annotation: &'a Dictionary, page: &Scope<'a>) -> Result<()> {
        let document = self.document;
        let mut forms = Vec::new();
        if let Some(appearances) = dict_entry(document, annotation, b"AP") {
            for (_, appearance) in appearances.iter() {
                match follow(document, appearance) {
                    Object::Dictionary(states) => {
                        forms.extend(states.iter().map(|(_, state)| state));
                    }
                    _ => forms.push(appearance),
                }
            }
        }
        if let Some(look) = dict_entry(document, annotation, b"MK") {
            forms.extend(
                [b"I".as_slice(), b"RI", b"IX"]
                    .into_iter()
                    .filter_map(|key| look.get(key).ok()),
            );
        }
        for form in forms {
            let id = resolve_held(document, form, (0, 0)).1;
            let mut scope = page.clone();
            scope.borrower = Some(id);
            self.form_of(id, &scope, TextState::default(), Place::default())?;
        }
        Ok(())
    }

    fn everything_else(&mut self, pages: &BTreeSet<ObjectId>) -> Result<()> {
        let document = self.document;
        for (id, object) in &document.objects {
            if let Object::Dictionary(dict) = object
                && is_page(dict)
                && !pages.contains(id)
            {
                self.page(*id)?;
            }
        }
        for (id, object) in &document.objects {
            match object {
                Object::Stream(stream)
                    if holds_content(document, &stream.dict)
                        && !self.census.strings.contains_key(id) =>
                {
                    let scope = Scope::default();
                    self.form_of(*id, &scope, TextState::default(), Place::default())?;
                }
                Object::Dictionary(dict)
                    if name_entry(document, dict, b"Subtype") == Some(b"Type3")
                        && !self.census.fonts.contains_key(id) =>
                {
                    self.select(*id, &Scope::default(), Place::default())?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Notes content that cannot be read, with the fonts it may use.
    fn note_unreadable(&mut self, stream: ObjectId, scope: &Scope<'a>) -> Result<()> {
        let document = self.document;
        let unreadable = &mut self.census.unreadable;
        unreadable.streams.insert(stream);
        let nested = |resources: &Resources<'a>| {
            [b"XObject".as_slice(), b"Pattern", b"ExtGState"]
                .into_iter()
                .any(|category| resource_category(document, *resources, category).is_some())
        };
        if scope.levels.is_empty() || scope.levels.iter().any(nested) {
            unreadable.any_font.insert(stream);
            return Ok(());
        }
        let fonts = scope
            .levels
            .iter()
            .filter_map(|resources| resource_category(document, *resources, b"Font"));
        for (_, font) in fonts.flat_map(|fonts| fonts.dict.iter()) {
            take(
                &mut self.budget.unread_fonts,
                1,
                "content that cannot be read",
            )?;
            if let Some(font) = font_id(font) {
                unreadable.by_font.entry(font).or_default().insert(stream);
            }
        }
        Ok(())
    }

    /// Reads the streams as one piece of content and returns the fonts used.
    /// Fonts are only used by the operator that selects them.
    fn content(
        &mut self,
        streams: &[ObjectId],
        scope: &Scope<'a>,
        mut state: TextState,
        drawn_in: Place,
    ) -> Result<BTreeSet<ObjectId>> {
        let document = self.document;
        let mut used = BTreeSet::new();
        let mut bytes = Vec::new();
        // Where each stream starts, and its strings.
        let mut parts: Vec<(usize, ObjectId, Strings)> = Vec::new();
        for id in streams {
            let Ok(Object::Stream(stream)) = document.get_object(*id) else {
                continue;
            };
            let Ok(data) = decode_bounded(document, stream, Leftovers::Skip) else {
                self.note_unreadable(*id, scope)?;
                continue;
            };
            take(&mut self.budget.content, data.len() + 64, "page content")?;
            parts.push((bytes.len(), *id, Strings::default()));
            bytes.extend_from_slice(&data);
            bytes.push(b'\n');
        }

        let mut saved = Vec::new();
        // Whether each open piece of marked content has a text of its own.
        let mut marked: Vec<bool> = Vec::new();
        // The text around a form is not about its letters.
        let around = self.syllable.take();
        self.close_group()?;
        let mut named = BTreeSet::new();
        let mut followed: BTreeSet<(&[u8], Vec<u8>)> = BTreeSet::new();
        let nested = |name: &[u8]| {
            NESTED_CATEGORIES
                .iter()
                .any(|category| resource(document, scope.nearest(), category, name).is_some())
        };
        let was_changed = state.changed;
        // The first stream that sets spacing or scale.
        let mut changed_in: Option<usize> = None;
        let mut operations = Operations::new(&bytes);
        loop {
            let operator = match operations.next() {
                Ok(Some(b"q")) if saved.len() >= MAX_TJ_ITEMS => Err(BrokenContent),
                Ok(Some(b"BDC" | b"BMC")) if marked.len() >= MAX_TJ_ITEMS => Err(BrokenContent),
                other => other,
            };
            let operator = match operator {
                Ok(Some(operator)) => operator,
                Ok(None) => break,
                Err(BrokenContent) => {
                    for (_, id, _) in &parts {
                        self.note_unreadable(*id, scope)?;
                    }
                    break;
                }
            };
            named.extend(operations.names().filter(|name| nested(name)));
            match operator {
                b"q" => saved.push(state),
                b"Q" => state = saved.pop().unwrap_or(state),
                b"Tw" | b"Tc" | b"Ts" | b"Tz" | b"TL" | b"TD" => {
                    if operator == b"Tw" {
                        state.spaced = operations.numbers() != Some([0.0]);
                    }
                    let usual = if operator == b"Tz" { 100.0 } else { 0.0 };
                    if operations.numbers() != Some([usual]) {
                        state.changed = true;
                        changed_in.get_or_insert(part_at(&parts, operations.word));
                    }
                }
                b"BMC" => marked.push(false),
                b"BDC" => {
                    let text = match self.syllable {
                        // The outer text counts.
                        Some(_) => None,
                        None => self.marked_text(&operations, scope),
                    };
                    if let Some(text) = &text
                        && operations.actual_text().is_none()
                        && let Some(name) = operations.last_name()
                    {
                        let part = part_at(&parts, operations.word);
                        if parts[part].2.marks.insert(name, text.clone()).is_none() {
                            self.count_font_change()?;
                        }
                    }
                    marked.push(text.is_some());
                    if let Some(text) = text {
                        self.syllable = Some(Syllable::new(&text));
                    }
                }
                b"EMC" => {
                    if marked.pop() == Some(true)
                        && let Some(syllable) = self.syllable.take()
                    {
                        let fits = self.census.syllables.note(syllable, self.source);
                        if !fits {
                            return Err(too_much("the number of syllables"));
                        }
                    }
                }
                b"Tf" => {
                    let name = operations.names().next().unwrap_or_default();
                    state.font = self.font_by_name(scope, &name)?;
                    if let Some(font) = state.font {
                        self.select(font, scope, drawn_in)?;
                        used.insert(font);
                        let start = operations.operands.first().map_or(0, |name| name.start);
                        let part = part_at(&parts, start);
                        if part != part_at(&parts, operations.word) {
                            parts[part].2.ends_in = Some(Unfinished::Selection);
                        }
                        if parts[part].2.names.insert(name, font).is_none() {
                            self.count_font_change()?;
                        }
                    }
                }
                b"gs" | b"Do" | b"scn" | b"SCN" => {
                    let Some(name) = operations.last_name() else {
                        continue;
                    };
                    let category: &[u8] = match operator {
                        b"gs" => b"ExtGState",
                        b"Do" => b"XObject",
                        _ => b"Pattern",
                    };
                    let targets = self.resources_by_name(scope, category, &name);
                    if targets.is_empty() {
                        continue;
                    }
                    for target in targets {
                        used.extend(
                            self.follow_resource(category, target, scope, &mut state, drawn_in)?,
                        );
                    }
                    followed.insert((category, name));
                }
                operator if is_show(operator) => {
                    if operator == b"\"" {
                        state.changed = true;
                        changed_in.get_or_insert(part_at(&parts, operations.word));
                        state.spaced = operations.operands.first().is_none_or(|spacing| {
                            std::str::from_utf8(&bytes[spacing.start..spacing.end])
                                .ok()
                                .and_then(|text| text.parse::<f64>().ok())
                                != Some(0.0)
                        });
                    }
                    let last = part_at(&parts, operations.word);
                    for text in operations.texts() {
                        let part = part_at(&parts, text.start);
                        let (start, _, strings) = &mut parts[part];
                        let place = text.start - *start;
                        if part != last {
                            strings.ends_in = Some(Unfinished::Show);
                        }
                        strings.places = Strings::next_place(strings.places, place);
                        strings.goes_on |=
                            was_changed || changed_in.is_some_and(|before| before < part);
                        if strings.fonts.last().map(|(_, font)| *font) != Some(state.font) {
                            self.count_font_change()?;
                            strings.fonts.push((place, state.font));
                        }
                        let text = string_bytes(&bytes[text.start..text.end]);
                        self.show(&text, state, drawn_in)?;
                    }
                }
                _ => {}
            }
        }

        self.syllable = around;
        self.close_group()?;
        // The output keeps every resource that is named, drawn or not.
        for category in NESTED_CATEGORIES {
            for name in &named {
                if followed.contains(&(category, name.clone())) {
                    continue;
                }
                let Some(target) = resource(document, scope.nearest(), category, name) else {
                    continue;
                };
                let mut unused = TextState::default();
                let fonts = self.follow_resource(category, target, scope, &mut unused, drawn_in);
                used.extend(fonts?);
            }
        }
        for (_, id, strings) in parts {
            self.note_strings(id, strings);
        }
        Ok(used)
    }

    fn count_font_change(&mut self) -> Result<()> {
        take(
            &mut self.budget.font_changes,
            1,
            "the number of font changes",
        )?;
        Ok(())
    }

    /// The font that content selects by name. Notes the list it is in, or
    /// belongs in so that every viewer finds it.
    fn font_by_name(&mut self, scope: &Scope<'a>, name: &[u8]) -> Result<Option<ObjectId>> {
        let document = self.document;
        let Some(nearest) = scope.nearest() else {
            self.census.missing.insert(name.to_vec());
            return Ok(None);
        };
        let is_near = !scope.is_pattern || scope.has_own;
        let own = resource(document, Some(nearest), b"Font", name).filter(|_| is_near);
        let mut found: BTreeSet<ObjectId> = own.and_then(font_id).into_iter().collect();
        if own.is_none() {
            self.looked_around |= scope.levels.len() > 1;
            let further = scope.levels.iter().skip(usize::from(is_near));
            found.extend(
                further
                    .filter_map(|level| resource(document, Some(*level), b"Font", name))
                    .filter_map(font_id),
            );
            // Viewers agree when there is no list nearby and one answer, which
            // the page has.
            let page = scope.levels.last().copied();
            let is_clear = found.len() == 1
                && !scope.is_pattern
                && resource_category(document, nearest, b"Font").is_none()
                && resource(document, page, b"Font", name).is_some();
            if !is_clear {
                let reason = "viewers do not agree which font a string has";
                let fonts = found.iter().map(|font| (*font, reason));
                self.census.obstacles.extend(fonts);
            }
        }
        let Some(font) = found.first().copied() else {
            if self.census.missing.insert(name.to_vec()) {
                self.count_font_change()?;
            }
            return Ok(None);
        };
        let list = match scope.borrower {
            Some(stream) => FontList::Borrowed {
                stream,
                page: nearest.holder,
            },
            None => font_list(document, nearest),
        };
        if self.census.lists.entry(list).or_default().insert(font) {
            self.count_font_change()?;
        }
        Ok(Some(font))
    }

    /// Everything that a viewer may find under a name.
    fn resources_by_name(
        &mut self,
        scope: &Scope<'a>,
        category: &[u8],
        name: &[u8],
    ) -> Vec<&'a Object> {
        let document = self.document;
        if let Some(own) = resource(document, scope.nearest(), category, name) {
            return vec![own];
        }
        self.looked_around |= scope.levels.len() > 1;
        let further = scope.levels.iter().skip(1);
        let mut found: Vec<&Object> = Vec::new();
        for target in further.filter_map(|level| resource(document, Some(*level), category, name)) {
            if !found.contains(&target) {
                found.push(target);
            }
        }
        found
    }

    /// `/ActualText` of marked content that begins.
    fn marked_text(&self, operations: &Operations<'_>, scope: &Scope<'a>) -> Option<Vec<u8>> {
        let own = operations.actual_text();
        own.or_else(|| {
            let name = operations.last_name()?;
            let list = resource(self.document, scope.nearest(), b"Properties", &name)?;
            let list = follow(self.document, list).as_dict().ok()?;
            let text = entry(self.document, list, b"ActualText")?;
            text.as_str().ok().map(<[u8]>::to_vec)
        })
    }

    /// Reads the code-to-text table of a font for [`Self::syllable`].
    fn read_table(&mut self, font: ObjectId) -> Result<()> {
        if self.tables.contains_key(&font) {
            return Ok(());
        }
        let document = self.document;
        let dict = document.get_dictionary(font).ok();
        let table = match dict.filter(|dict| dict.has(b"ToUnicode")) {
            Some(dict) => {
                self.budget
                    .spend_on_part(document, dict.get(b"ToUnicode").ok())?;
                let texts = Texts::new(lenient_to_unicode(document, dict));
                self.budget.spend_texts(texts.listed.len())?;
                Some(texts)
            }
            None => None,
        };
        self.tables.insert(font, table);
        Ok(())
    }

    /// The texts of syllables that the table of a font lists, if any.
    fn joined_texts(&mut self, font: ObjectId) -> Result<Option<Rc<JoinedTexts>>> {
        if let Some(known) = self.joined.get(&font) {
            return Ok(known.clone());
        }
        let document = self.document;
        let dict = document.get_dictionary(font).ok();
        let joined = match dict.filter(|dict| dict.has(b"ToUnicode")) {
            Some(dict) => {
                self.budget
                    .spend_on_part(document, dict.get(b"ToUnicode").ok())?;
                JoinedTexts::new(lenient_to_unicode(document, dict)).map(Rc::new)
            }
            None => None,
        };
        self.budget
            .spend_texts(joined.as_ref().map_or(1, |joined| joined.len()))?;
        self.joined.insert(font, joined.clone());
        Ok(joined)
    }

    /// Notes which letters without a text follow the letters that have the text
    /// of a syllable.
    fn note_groups(&mut self, font: ObjectId, codes: &[CodeKey]) -> Result<()> {
        let Some(joined) = self.joined_texts(font)? else {
            return self.close_group();
        };
        for code in codes {
            let letter = (font, *code);
            let goes_on = self
                .open_group
                .as_mut()
                .is_some_and(|group| group.add(letter, &joined));
            if !goes_on {
                self.close_group()?;
                self.open_group = Group::new(letter, &joined);
            }
        }
        Ok(())
    }

    fn close_group(&mut self) -> Result<()> {
        if let Some(group) = self.open_group.take()
            && self.census.syllables.note_group(&group)
        {
            self.budget.spend_texts(1)?;
        }
        Ok(())
    }

    /// Content behind a graphics state, a form or a pattern.
    fn follow_resource(
        &mut self,
        category: &[u8],
        target: &'a Object,
        scope: &Scope<'a>,
        state: &mut TextState,
        place: Place,
    ) -> Result<BTreeSet<ObjectId>> {
        let document = self.document;
        match category {
            b"XObject" => self.form(target, scope, *state, place.inner()),
            b"Pattern" => {
                let state = TextState::default();
                self.form(target, &scope.of_pattern(), state, place.inner())
            }
            _ => {
                let Ok(settings) = follow(document, target).as_dict() else {
                    return Ok(BTreeSet::new());
                };
                let mut used = BTreeSet::new();
                if let Some(font) = array_entry(document, settings, b"Font") {
                    state.font = font.first().and_then(font_id);
                    if let Some(font) = state.font {
                        self.select(font, scope, place)?;
                        used.insert(font);
                        // Some viewers draw with another font then.
                        self.census
                            .obstacles
                            .insert(font, "a graphics state selects it");
                    }
                }
                if let Some(mask) = dict_entry(document, settings, b"SMask")
                    && let Ok(group) = mask.get(b"G")
                {
                    // Viewers draw the stream whatever kind it says it is.
                    let id = resolve_held(document, group, (0, 0)).1;
                    let state = TextState::default();
                    used.extend(self.form_of(id, scope, state, place.inner())?);
                }
                Ok(used)
            }
        }
    }

    /// Content of a form or tiling pattern; nothing for any other object.
    fn form(
        &mut self,
        object: &'a Object,
        around: &Scope<'a>,
        state: TextState,
        place: Place,
    ) -> Result<BTreeSet<ObjectId>> {
        let (target, id) = resolve_held(self.document, object, (0, 0));
        match target {
            Object::Stream(stream) if holds_content(self.document, &stream.dict) => {
                self.form_of(id, around, state, place)
            }
            _ => Ok(BTreeSet::new()),
        }
    }

    fn form_of(
        &mut self,
        id: ObjectId,
        around: &Scope<'a>,
        state: TextState,
        place: Place,
    ) -> Result<BTreeSet<ObjectId>> {
        let Ok(Object::Stream(stream)) = self.document.get_object(id) else {
            return Ok(BTreeSet::new());
        };
        let scope = around.inside(own_resources(self.document, &stream.dict, id));
        let key = (
            id,
            scope
                .nearest()
                .map(|resources| std::ptr::from_ref(resources.dict)),
            state,
            place.in_glyph,
        );
        if let Some(known) = self.seen.get(&key)
            && known
                .around
                .as_ref()
                .is_none_or(|around| *around == scope.around())
        {
            let known = known.clone();
            self.looked_around |= known.around.is_some();
            take(
                &mut self.budget.repeats,
                known.fonts.len(),
                "repeated forms",
            )?;
            for font in &known.fonts {
                self.census.fonts.entry(*font).or_default().repeats += 1;
            }
            return Ok(known.fonts);
        }
        if place.depth > MAX_CONTENT_DEPTH {
            self.note_unreadable(id, &Scope::default())?;
            return Ok(BTreeSet::new());
        }
        self.seen.insert(key, FormFonts::default());
        let looked_around = std::mem::take(&mut self.looked_around);
        let fonts = self.content(&[id], &scope, state, place)?;
        let known = FormFonts {
            fonts: fonts.clone(),
            around: self.looked_around.then(|| scope.around()),
        };
        self.looked_around |= looked_around;
        self.seen.insert(key, known);
        Ok(fonts)
    }

    /// Notes a font that content selects. The glyphs of a Type 3 font are
    /// content too.
    fn select(&mut self, font: ObjectId, scope: &Scope<'a>, place: Place) -> Result<()> {
        if self.census.fonts.contains_key(&font) {
            return Ok(());
        }
        self.census.fonts.insert(font, DrawnCodes::default());
        let document = self.document;
        let Ok(dict) = document.get_dictionary(font) else {
            return Ok(());
        };
        if name_entry(document, dict, b"Subtype") == Some(b"Type0") {
            self.budget.spend_on(document, dict)?;
            if let Some(metrics) = composite_metrics(document, dict) {
                take(
                    &mut self.budget.metrics,
                    metrics_size(&metrics),
                    "the size of all character maps",
                )?;
                self.census.metrics.insert(font, metrics);
            }
            return Ok(());
        }
        self.budget
            .spend_on_part(document, dict.get(b"CharProcs").ok())?;
        let Some(glyphs) = dict_entry(document, dict, b"CharProcs") else {
            return Ok(());
        };
        let scope = scope.inside(own_resources(document, dict, font));
        let place = Place {
            in_glyph: true,
            ..place.inner()
        };
        if place.depth > MAX_CONTENT_DEPTH {
            // The glyphs may draw with other fonts too.
            return self.note_unreadable(font, &Scope::default());
        }
        for (_, glyph) in glyphs.iter() {
            let Ok(glyph) = glyph.as_reference() else {
                continue;
            };
            let fonts = self.content(&[glyph], &scope, TextState::default(), place)?;
            if !fonts.is_empty() {
                self.census
                    .obstacles
                    .insert(font, "its glyphs draw text in another font");
            }
        }
        Ok(())
    }

    /// Counts one string.
    fn show(&mut self, text: &[u8], state: TextState, place: Place) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let Some(font) = state.font else {
            self.census.unresolved += 1;
            return Ok(());
        };
        let mut codes = Vec::with_capacity(text.len());
        let mut spaced = false;
        let one_byte = |byte: &u8| CodeKey {
            len: 1,
            value: u32::from(*byte),
        };
        let mut obstacle = None;
        let composite = self
            .document
            .get_dictionary(font)
            .is_ok_and(|dict| name_entry(self.document, dict, b"Subtype") == Some(b"Type0"));
        if composite {
            let read = self.census.metrics.get(&font).is_some_and(|metrics| {
                metrics
                    .for_each_code(text, 0, |code| {
                        codes.push(code_key(&text[code.start..code.end]));
                        spaced |= code.is_space && state.spaced;
                        Ok(())
                    })
                    .is_ok()
            });
            if !read {
                // Good enough to notice a change.
                codes = text.iter().map(one_byte).collect();
                obstacle = Some("its character codes cannot be read");
            }
        } else {
            codes = text.iter().map(one_byte).collect();
            if state.spaced && text.contains(&SPACE) {
                self.census.spaced.insert(font);
            }
        }
        if spaced {
            obstacle = Some("word spacing applies to its codes of several bytes");
        }
        if place.in_glyph {
            obstacle = Some("it draws text inside the glyph of another font");
        }
        if let Some(obstacle) = obstacle {
            self.census.obstacles.insert(font, obstacle);
        }
        if self.syllable.as_ref().is_some_and(Syllable::wants_letters) {
            self.read_table(font)?;
            let table = self.tables.get(&font).and_then(Option::as_ref);
            if let Some(syllable) = &mut self.syllable {
                for code in &codes {
                    let listed = table.map(|texts| texts.get(*code).map(str::to_string));
                    syllable.add((font, *code), listed);
                    if !syllable.wants_letters() {
                        break;
                    }
                }
            }
        }
        if self.syllable.is_none() && self.by_first_use.contains(&font) {
            self.read_table(font)?;
            let table = self.tables.get(&font).and_then(Option::as_ref);
            for code in &codes {
                let listed = table.and_then(|texts| texts.get(*code));
                self.census.syllables.note_plain((font, *code), listed);
            }
        }
        self.note_groups(font, &codes)?;
        let drawn = self.census.fonts.entry(font).or_default();
        if drawn.counts.is_empty() {
            self.census.order.push(font);
        }
        let order = self.census.code_order.entry(font).or_default();
        for code in codes {
            let count = drawn.counts.entry(code).or_insert(0);
            if *count == 0 {
                take(&mut self.budget.codes, 1, "the number of different letters")?;
                order.push(code);
            }
            *count += 1;
        }
        Ok(())
    }

    /// The same bytes can only be changed in one way.
    fn note_strings(&mut self, stream: ObjectId, mut strings: Strings) {
        let Some(known) = self.census.strings.get_mut(&stream) else {
            self.census.strings.insert(stream, strings);
            return;
        };
        known.goes_on |= strings.goes_on;
        strings.goes_on = known.goes_on;
        if *known != strings {
            let drawn = known.fonts.iter().chain(&strings.fonts);
            let drawn = drawn.filter_map(|(_, font)| *font);
            let selected = known.names.values().chain(strings.names.values());
            let reason = "the same stream draws with it and with another font";
            self.census
                .obstacles
                .extend(drawn.chain(selected.copied()).map(|font| (font, reason)));
        }
    }
}

/// The fonts whose program numbered the letters as they came and put the right
/// text around letters that had another one the first time.
fn fonts_by_first_use(
    document: &Document,
    source: &Census,
    budget: &mut Budget,
) -> Result<BTreeSet<ObjectId>> {
    let mut found = BTreeSet::new();
    for font in source.syllables.corrected() {
        let Ok(dict) = document.get_dictionary(font) else {
            continue;
        };
        if matches!(
            name_entry(document, dict, b"Subtype"),
            Some(b"Type1" | b"TrueType")
        ) {
            budget.spend_on_part(document, dict.get(b"ToUnicode").ok())?;
            if Texts::new(lenient_to_unicode(document, dict)).only_count {
                found.insert(font);
            }
        }
    }
    Ok(found)
}

/// How a composite font reads its codes and how wide its letters are. Its
/// program is left out, so that no outline is read here.
fn composite_metrics(document: &Document, font: &Dictionary) -> Option<FontMetrics> {
    let mut descendant = descendant_of(document, font)?.0.as_dict().ok()?.clone();
    descendant.remove(b"FontDescriptor");
    let mut font = font.clone();
    font.set("DescendantFonts", vec![descendant.into()]);
    parse_font(document, &font.into(), 0).ok()
}

/// About how many entries the maps of a composite font hold.
fn metrics_size(metrics: &FontMetrics) -> usize {
    let FontWidths::Cid {
        encoding, widths, ..
    } = &metrics.widths
    else {
        return 0;
    };
    let codes = match encoding {
        CidCodeMap::Embedded(map) => map.cid_map.len() + map.unicode_map.len(),
        CidCodeMap::IdentityH | CidCodeMap::IdentityV => 0,
    };
    // Few fonts are written vertically, and then both lists are about as long.
    100 + codes + widths.len() * 2
}

/// An entry of a resource dictionary.
fn resource<'a>(
    document: &'a Document,
    resources: Option<Resources<'a>>,
    category: &[u8],
    name: &[u8],
) -> Option<&'a Object> {
    resource_category(document, resources?, category)?
        .dict
        .get(name)
        .ok()
}

/// The stream that a place in the content of several streams is in.
fn part_at(parts: &[(usize, ObjectId, Strings)], place: usize) -> usize {
    parts.partition_point(|(start, _, _)| *start <= place) - 1
}

fn font_id(object: &Object) -> Option<ObjectId> {
    object.as_reference().ok()
}

fn code_key(bytes: &[u8]) -> CodeKey {
    CodeKey {
        len: bytes.len() as u8,
        value: code_value(bytes),
    }
}

fn is_page(dict: &Dictionary) -> bool {
    dict.has_type(b"Page") || dict.has_type(b"Template")
}

/// The stream is a form or a tiling pattern.
fn holds_content(document: &Document, dict: &Dictionary) -> bool {
    name_entry(document, dict, b"Subtype") == Some(b"Form")
        || entry(document, dict, b"PatternType").and_then(|kind| kind.as_i64().ok()) == Some(1)
}

// ---------------------------------------------------------------------------
// Which fonts to write again
// ---------------------------------------------------------------------------

/// Moves fonts that sit directly in a resource dictionary into objects of
/// their own, so the census can tell them apart.
pub(crate) fn name_fonts(document: &mut Document) -> Result<()> {
    // A font category that is an object of its own does not say what it is.
    let mut categories = BTreeSet::new();
    for object in document.objects.values() {
        collect_font_categories(object, &mut categories, 0)?;
    }
    let mut next = document.max_id;
    let mut moved = Vec::new();
    for (id, object) in &mut document.objects {
        if categories.contains(id)
            && let Object::Dictionary(fonts) = object
        {
            move_fonts(fonts, &mut next, &mut moved);
        }
        name_fonts_in(object, &mut next, &mut moved);
    }
    document.max_id = next;
    document.objects.extend(moved);
    Ok(())
}

fn collect_font_categories(
    object: &Object,
    found: &mut BTreeSet<ObjectId>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_OBJECT_DEPTH {
        return Err(too_much("object nesting"));
    }
    let dict = match object {
        Object::Array(items) => {
            for item in items {
                collect_font_categories(item, found, depth + 1)?;
            }
            return Ok(());
        }
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &stream.dict,
        _ => return Ok(()),
    };
    for (key, value) in dict.iter() {
        if key == b"Font"
            && let Object::Reference(id) = value
        {
            found.insert(*id);
        }
        collect_font_categories(value, found, depth + 1)?;
    }
    Ok(())
}

/// The nesting was checked by [`collect_font_categories`].
fn name_fonts_in(object: &mut Object, next: &mut u32, moved: &mut Vec<(ObjectId, Object)>) {
    let dict = match object {
        Object::Array(items) => {
            for item in items {
                name_fonts_in(item, next, moved);
            }
            return;
        }
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &mut stream.dict,
        _ => return,
    };
    for (key, value) in dict.iter_mut() {
        if key == b"Font"
            && let Object::Dictionary(fonts) = value
        {
            move_fonts(fonts, next, moved);
        } else {
            name_fonts_in(value, next, moved);
        }
    }
}

fn move_fonts(fonts: &mut Dictionary, next: &mut u32, moved: &mut Vec<(ObjectId, Object)>) {
    for (_, font) in fonts.iter_mut() {
        if matches!(font, Object::Dictionary(dict) if dict.has(b"Subtype")) {
            *next += 1;
            let id = (*next, 0);
            moved.push((id, std::mem::replace(font, Object::Reference(id))));
        }
    }
}

/// The objects that say which letters a font holds. Two fonts that share one
/// of them can only be written again together.
fn shared_parts(document: &Document, font: ObjectId) -> BTreeSet<ObjectId> {
    let mut parts = BTreeSet::new();
    let Ok(font) = document.get_dictionary(font) else {
        return parts;
    };
    let mut add = |dict: &Dictionary, keys: &[&[u8]]| {
        for key in keys {
            if let Ok(Object::Reference(id)) = dict.get(key) {
                parts.insert(*id);
            }
        }
    };
    add(
        font,
        &[b"FontDescriptor", b"ToUnicode", b"CharProcs", b"Widths"],
    );
    if entry(document, font, b"Encoding").is_some_and(|encoding| match encoding {
        Object::Dictionary(encoding) => encoding.has(b"Differences"),
        encoding => encoding.as_stream().is_ok(),
    }) {
        add(font, &[b"Encoding"]);
    }
    let mut holders = vec![font];
    if let Some((dict, id)) = descendant_of(document, font) {
        if let Ok(dict) = dict.as_dict() {
            add(dict, &[b"FontDescriptor", b"W", b"W2", b"CIDToGIDMap"]);
            holders.push(dict);
        }
        if id != (0, 0) {
            let link = dictionary! { "Font" => Object::Reference(id) };
            add(&link, &[b"Font"]);
        }
    }
    for holder in holders {
        if let Some(descriptor) = dict_entry(document, holder, b"FontDescriptor") {
            add(
                descriptor,
                &[b"FontFile", b"FontFile2", b"FontFile3", b"CIDSet"],
            );
        }
    }
    parts
}

/// The fonts that draw other codes, or some codes less or more often, than
/// before, and their copies.
fn changed_fonts(
    document: &Document,
    before: &Census,
    after: &Census,
    budget: &mut Budget,
) -> Result<BTreeSet<ObjectId>> {
    let mut all: BTreeSet<ObjectId> = before.fonts.keys().copied().collect();
    all.extend(after.fonts.keys());
    all.extend(form_field_fonts(document).into_iter().flatten());
    // Text whose font is not known may have used any of them.
    let any = before.unresolved != after.unresolved
        || before.unreadable.any_font != after.unreadable.any_font;
    let none = DrawnCodes::default();
    let mut changed: BTreeSet<ObjectId> = all
        .iter()
        .copied()
        .filter(|font| {
            any || before.fonts.get(font).unwrap_or(&none) != after.fonts.get(font).unwrap_or(&none)
                || before.unreadable.by_font.get(font) != after.unreadable.by_font.get(font)
        })
        .collect();
    if changed.is_empty() {
        return Ok(changed);
    }
    add_sharing_fonts(document, &all, &mut changed);
    let copies = copies_of(document, &all, &changed, budget)?;
    if !copies.is_empty() {
        changed.extend(copies);
        add_sharing_fonts(document, &all, &mut changed);
    }
    Ok(changed)
}

/// Adds the fonts that share a part with a changed one.
fn add_sharing_fonts(
    document: &Document,
    all: &BTreeSet<ObjectId>,
    changed: &mut BTreeSet<ObjectId>,
) {
    let mut users: BTreeMap<ObjectId, Vec<ObjectId>> = BTreeMap::new();
    for font in all {
        for part in shared_parts(document, *font) {
            users.entry(part).or_default().push(*font);
        }
    }
    let mut open: Vec<ObjectId> = changed.iter().copied().collect();
    while let Some(font) = open.pop() {
        for part in shared_parts(document, font) {
            // A part's users are added once.
            for other in users.remove(&part).unwrap_or_default() {
                if changed.insert(other) {
                    open.push(other);
                }
            }
        }
    }
}

/// The other fonts with the program of a changed one, or with its name and some
/// of its letters.
fn copies_of(
    document: &Document,
    all: &BTreeSet<ObjectId>,
    changed: &BTreeSet<ObjectId>,
    budget: &mut Budget,
) -> Result<BTreeSet<ObjectId>> {
    let mut programs = BTreeSet::new();
    // `None`: what a font of this name lists is not known.
    let mut listed: BTreeMap<Vec<u8>, Option<BTreeSet<String>>> = BTreeMap::new();
    for font in changed {
        let Ok(dict) = document.get_dictionary(*font) else {
            continue;
        };
        programs.extend(program_data(document, dict));
        let letters = listed_letters(document, dict, budget)?;
        budget.spend_texts(letters.as_ref().map_or(1, BTreeSet::len))?;
        let known = listed
            .entry(identity(document, dict))
            .or_insert_with(|| Some(BTreeSet::new()));
        match (known, letters) {
            (Some(known), Some(letters)) => known.extend(letters),
            (known, _) => *known = None,
        }
    }
    let mut copies = BTreeSet::new();
    for font in all.difference(changed) {
        let Ok(dict) = document.get_dictionary(*font) else {
            continue;
        };
        let is_copy = program_data(document, dict).is_some_and(|data| programs.contains(data))
            || match listed.get(&identity(document, dict)) {
                None => false,
                Some(None) => true,
                Some(Some(known)) => listed_letters(document, dict, budget)?
                    .is_none_or(|letters| !letters.is_disjoint(known)),
            };
        if is_copy {
            copies.insert(*font);
        }
    }
    Ok(copies)
}

/// The packed program of a font.
fn program_data<'a>(document: &'a Document, font: &'a Dictionary) -> Option<&'a [u8]> {
    let holder = descendant_of(document, font)
        .and_then(|(font, _)| font.as_dict().ok())
        .unwrap_or(font);
    let descriptor = dict_entry(document, holder, b"FontDescriptor")?;
    let program = [b"FontFile".as_slice(), b"FontFile2", b"FontFile3"]
        .into_iter()
        .find_map(|key| entry(document, descriptor, key))?;
    Some(&program.as_stream().ok()?.content)
}

/// The name of a font without its tag. A font without a name is told by the
/// size of its letters.
fn identity(document: &Document, font: &Dictionary) -> Vec<u8> {
    let name = name_entry(document, font, b"BaseFont").or_else(|| {
        let descriptor = dict_entry(document, font, b"FontDescriptor")?;
        name_entry(document, descriptor, b"FontName")
    });
    match name {
        Some(name) if has_tag(name) => name[7..].to_vec(),
        Some(name) => name.to_vec(),
        None => [b"FontMatrix".as_slice(), b"FontBBox"]
            .into_iter()
            .filter_map(|key| font.get(key).ok())
            .flat_map(|value| format!("{:?}", direct_copy(document, value, 0)).into_bytes())
            .collect(),
    }
}

/// The letters that the tables of a font list, blanks left out; `None` when
/// they are not known.
fn listed_letters(
    document: &Document,
    font: &Dictionary,
    budget: &mut Budget,
) -> Result<Option<BTreeSet<String>>> {
    budget.spend_on(document, font)?;
    let mut texts = match name_entry(document, font, b"Subtype") {
        Some(b"Type0") => lenient_to_unicode(document, font),
        _ => Texts::of_simple(document, font, &SimpleEncoding::read(document, font), false).listed,
    };
    // A public encoding has more letters than the font.
    let end = |key: &[u8]| {
        entry(document, font, key).and_then(|code| u32::try_from(code.as_i64().ok()?).ok())
    };
    if let (Some(first), Some(last)) = (end(b"FirstChar"), end(b"LastChar")) {
        texts.retain(|code, _| (first..=last).contains(&code.value));
    }
    let letters: BTreeSet<String> = texts.into_values().filter(|text| !is_blank(text)).collect();
    Ok((!letters.is_empty()).then_some(letters))
}

/// The fonts of `/DR`, which form fields write new text with.
fn form_field_fonts(document: &Document) -> Option<Vec<ObjectId>> {
    let form = dict_entry(document, document.catalog().ok()?, b"AcroForm")?;
    let resources = dict_entry(document, form, b"DR")?;
    let fonts = dict_entry(document, resources, b"Font")?;
    Some(fonts.iter().filter_map(|(_, font)| font_id(font)).collect())
}

// ---------------------------------------------------------------------------
// Writing fonts again
// ---------------------------------------------------------------------------

/// What [`rebuild_fonts`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct RebuiltFonts {
    /// Fonts written again.
    pub(crate) fonts: BTreeSet<ObjectId>,
    /// Streams whose strings have new codes.
    pub(crate) streams: BTreeSet<ObjectId>,
    /// Those of them whose lines were joined. Their letters may be a little off
    /// their old places, at most by [`redact_lines::LEAST_GAP`].
    pub(crate) joined: BTreeSet<ObjectId>,
    /// Those of them with letters whose text the pages now tell, because the
    /// old table had the text of a letter that may be gone.
    pub(crate) retold: BTreeSet<ObjectId>,
}

/// Writes the fonts again that draw less than in `before`, the
/// [`Extent::WholeFile`] census of the untouched source, and their copies, and
/// gives the strings that use them their new codes, on every page.
///
/// Forms, patterns and pages that nothing draws lose their content, because
/// their strings no longer fit the fonts; the caller leaves them out of the
/// output anyway.
pub(crate) fn rebuild_fonts(before: &Census, document: &mut Document) -> Result<RebuiltFonts> {
    let after = &census_after(document, Extent::Drawn, Some(before))?;
    let mut budget = after.left.clone();
    let changed = changed_fonts(document, before, after, &mut budget)?;
    if changed.is_empty() {
        return Ok(RebuiltFonts::default());
    }
    let census = after;
    if changed.iter().any(|font| census.may_be_used_unread(*font)) {
        return Err(refuse("content that may use it cannot be read"));
    }
    let by_first_use = fonts_by_first_use(document, before, &mut budget)?;
    let compared = Compared::new(
        &before.syllables,
        &after.syllables,
        by_first_use.clone(),
        |(font, code)| [before, after].map(|census| census.count(font, code)),
    );
    let mut new_codes: NewCodes = BTreeMap::new();
    let mut told = BTreeMap::new();
    let mut rebuilt = Vec::new();
    let mut retold = BTreeSet::new();
    for (index, font) in census.order.iter().enumerate() {
        if !changed.contains(font) {
            continue;
        }
        let new = new_font(
            document,
            (census, &compared, *font),
            &subset_tag(index),
            &mut budget,
        )?;
        if let Some(codes) = &new.codes {
            new_codes.insert(*font, codes.clone());
        }
        let mut codes = census.code_order.get(font).into_iter().flatten();
        if codes.any(|code| {
            compared.text((*font, *code), census.count(*font, *code)) != KnownText::AsListed
        }) {
            retold.insert(*font);
        }
        if by_first_use.contains(font) {
            told.insert(*font, told_texts(document, census, *font, &new));
        }
        rebuilt.push((*font, new));
    }
    // Strings first: they are read with the old fonts.
    let names = new_names(document, census, &changed, &mut budget)?;
    let (streams, joined) = give_new_codes(document, census, (&new_codes, &names, &told))?;
    replace_form_field_fonts(document, &changed);
    list_fonts_by_name(document, census, &names, &mut budget)?;
    for font in &changed {
        if document.objects.contains_key(font) {
            document.objects.insert(*font, plain_font());
        }
    }
    for (font, new) in rebuilt {
        new.install(document, font);
    }
    number_tags(document, census, &changed);
    empty_undrawn_content(document, census);
    let retold = streams
        .iter()
        .filter(|stream| {
            let fonts = &census.strings[*stream].fonts;
            let mut fonts = fonts.iter().filter_map(|(_, font)| font.as_ref());
            fonts.any(|font| retold.contains(font))
        })
        .copied()
        .collect();
    Ok(RebuiltFonts {
        fonts: changed,
        streams,
        joined,
        retold,
    })
}

/// A resource name for every changed font that content selects, which no other
/// font of the file has. A viewer that sees the same name and size again may go
/// on with the font it has, also inside a form with fonts of its own. Fonts
/// that draw come first, in the order of their first drawing.
fn new_names(
    document: &Document,
    census: &Census,
    changed: &BTreeSet<ObjectId>,
    budget: &mut Budget,
) -> Result<BTreeMap<ObjectId, String>> {
    // A name that leads to no font has to stay one.
    let mut taken: BTreeSet<Vec<u8>> = census.missing.clone();
    for list in census.lists.keys() {
        let fonts = fonts_in(document, *list);
        budget.spend(64 * fonts.len())?;
        let others = fonts
            .iter()
            .filter(|(_, font)| !font_id(font).is_some_and(|font| changed.contains(&font)));
        taken.extend(others.map(|(name, _)| name.clone()));
    }
    let mut names = BTreeMap::new();
    let mut number = 0;
    for font in census.order.iter().chain(census.fonts.keys()) {
        if !changed.contains(font) || names.contains_key(font) {
            continue;
        }
        let name = loop {
            number += 1;
            let name = format!("F{number}");
            if !taken.contains(name.as_bytes()) && !taken.contains(&second_name(&name).into_bytes())
            {
                break name;
            }
        };
        names.insert(*font, name);
    }
    Ok(names)
}

/// The new name for a font that content selects as `old`. One that was the
/// second name of a font stays that: viewers start a new piece of text there.
fn renamed(old: &[u8], new: &str) -> String {
    if is_second_name(old) {
        second_name(new)
    } else {
        new.to_string()
    }
}

/// The fonts in a list, by their names.
fn fonts_in(document: &Document, list: FontList) -> Dictionary {
    let resources = match list {
        FontList::Object(id) => return document.get_dictionary(id).cloned().unwrap_or_default(),
        FontList::InResources(id) => document.get_dictionary(id).ok(),
        FontList::InHolder(id) => match document.get_object(id) {
            Ok(Object::Dictionary(dict)) => dict_entry(document, dict, b"Resources"),
            Ok(Object::Stream(stream)) => dict_entry(document, &stream.dict, b"Resources"),
            _ => None,
        },
        FontList::Borrowed { page, .. } => page_resources(document, page)
            .map(|resources| resources.dict)
            .or_else(|| document.get_dictionary(page).ok()),
    };
    resources
        .and_then(|resources| dict_entry(document, resources, b"Font"))
        .cloned()
        .unwrap_or_default()
}

/// Lists the changed fonts under their new names, in place of the old ones.
fn list_fonts_by_name(
    document: &mut Document,
    census: &Census,
    names: &BTreeMap<ObjectId, String>,
    budget: &mut Budget,
) -> Result<()> {
    // Every list is read before one of them changes.
    let mut lists = Vec::new();
    for (list, found) in &census.lists {
        let mut fonts = Dictionary::new();
        let mut added: BTreeSet<(usize, String, ObjectId)> = BTreeSet::new();
        for (name, font) in fonts_in(document, *list).iter() {
            match font_id(font).and_then(|font| Some((names.get(&font)?, font))) {
                Some((new, font)) if found.contains(&font) => {
                    let new = renamed(name, new);
                    added.insert((new.len(), new, font));
                }
                Some(_) => {}
                None => fonts.set(name.clone(), font.clone()),
            }
        }
        if added.is_empty() {
            continue;
        }
        for (_, name, font) in added {
            fonts.set(name.into_bytes(), Object::Reference(font));
        }
        budget.spend(64 * fonts.len())?;
        lists.push((*list, fonts));
    }
    for (list, new) in lists {
        let id = match list {
            FontList::Object(id) | FontList::InResources(id) | FontList::InHolder(id) => id,
            FontList::Borrowed { stream, page } => {
                let own = page_resources(document, page)
                    .or_else(|| {
                        let dict = document.get_dictionary(page).ok()?;
                        Some(Resources { dict, holder: page })
                    })
                    .map(|resources| resources.dict.clone())
                    .unwrap_or_default();
                let own = Object::Dictionary(own);
                budget.spend(shallow_size(&own, 0))?;
                if let Ok(Object::Stream(stream)) = document.get_object_mut(stream) {
                    stream.dict.set("Resources", own);
                }
                stream
            }
        };
        let dict = match document.objects.get_mut(&id) {
            Some(Object::Dictionary(dict)) => dict,
            Some(Object::Stream(stream)) => &mut stream.dict,
            _ => continue,
        };
        match list {
            FontList::Object(_) => *dict = new,
            FontList::InResources(_) => dict.set("Font", new),
            FontList::InHolder(_) | FontList::Borrowed { .. } => {
                if let Ok(resources) = dict.get_mut(b"Resources").and_then(Object::as_dict_mut) {
                    resources.set("Font", new);
                }
            }
        }
    }
    Ok(())
}

/// The answer for every font the pages draw if one of them had lost letters:
/// what kind it is, and why it would be refused, if it would be.
pub(crate) fn font_verdicts(document: &Document) -> Result<Vec<(String, Option<String>)>> {
    let census = census(document, Extent::Drawn)?;
    let mut budget = census.left.clone();
    let mut verdicts = Vec::new();
    let syllables = &census.syllables;
    let compared = Compared::new(syllables, syllables, BTreeSet::new(), |_| [0, 0]);
    for font in &census.order {
        let source = (&census, &compared, *font);
        let verdict = match new_font(document, source, "AAAAAA", &mut budget) {
            Ok(_) => None,
            Err(PdfCoreError::TextUnsupported { message, .. }) => Some(message),
            Err(error) => return Err(error),
        };
        verdicts.push((font_kind(document, *font), verdict));
    }
    Ok(verdicts)
}

/// `/Subtype` and the key of the font program, as in `Type0 FontFile2`.
fn font_kind(document: &Document, font: ObjectId) -> String {
    let Ok(font) = document.get_dictionary(font) else {
        return "not a font".to_string();
    };
    let holder = descendant_of(document, font)
        .and_then(|(font, _)| font.as_dict().ok())
        .unwrap_or(font);
    let program = dict_entry(document, holder, b"FontDescriptor").and_then(|descriptor| {
        ["FontFile", "FontFile2", "FontFile3"]
            .into_iter()
            .find(|key| descriptor.has(key.as_bytes()))
    });
    let kind = name_entry(document, font, b"Subtype").unwrap_or(b"none");
    let kind = String::from_utf8_lossy(kind);
    format!("{kind} {}", program.unwrap_or("not embedded"))
}

/// New codes by font and old code.
type NewCodes = BTreeMap<ObjectId, BTreeMap<CodeKey, Vec<u8>>>;

/// Stands in for a font that draws nothing any more but is still named.
fn plain_font() -> Object {
    Object::Dictionary(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    })
}

/// A subset tag that only counts: AAAAAA, AAAAAB and so on.
fn subset_tag(index: usize) -> String {
    let mut tag = [b'A'; 6];
    let mut rest = index;
    for letter in tag.iter_mut().rev() {
        *letter = b'A' + (rest % 26) as u8;
        rest /= 26;
    }
    tag.iter().map(|letter| char::from(*letter)).collect()
}

/// Gives the changed fonts tags that count them, also those that are not
/// embedded. An old tag can stand for the letters that were in use.
fn number_tags(document: &mut Document, census: &Census, changed: &BTreeSet<ObjectId>) {
    let mut done = BTreeSet::new();
    for (index, font) in census.order.iter().enumerate() {
        if !changed.contains(font) {
            continue;
        }
        let tag = subset_tag(index);
        let mut open = vec![*font];
        while let Some(id) = open.pop() {
            if done.insert(id)
                && let Some(object) = document.objects.get_mut(&id)
            {
                set_tag(object, &tag, &mut open, 0);
            }
        }
    }
}

/// Sets the tag of every font name in a font, and lists the objects of the
/// font where it goes on.
fn set_tag(object: &mut Object, tag: &str, parts: &mut Vec<ObjectId>, depth: usize) {
    match object {
        Object::Reference(id) => parts.push(*id),
        Object::Array(items) if depth < 4 => {
            for item in items {
                set_tag(item, tag, parts, depth + 1);
            }
        }
        Object::Dictionary(dict) if depth < 4 => {
            for (key, value) in dict.iter_mut() {
                match (key.as_slice(), &mut *value) {
                    (b"BaseFont" | b"FontName", Object::Name(name)) if has_tag(name) => {
                        name[..6].copy_from_slice(tag.as_bytes());
                    }
                    (b"DescendantFonts" | b"FontDescriptor", _) => {
                        set_tag(value, tag, parts, depth + 1);
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn has_tag(name: &[u8]) -> bool {
    name.len() > 7 && name[6] == b'+' && name[..6].iter().all(u8::is_ascii_uppercase)
}

/// A font name without its subset tag.
fn plain_name(name: &[u8]) -> String {
    let name = if has_tag(name) { &name[7..] } else { name };
    String::from_utf8_lossy(name).into_owned()
}

/// A font to install, in parts.
#[derive(Default)]
struct NewFont {
    font: Dictionary,
    descendant: Option<Dictionary>,
    descriptor: Option<Dictionary>,
    program: Option<NewProgram>,
    to_unicode: Option<Vec<u8>>,
    /// Type 3 glyphs by name.
    glyphs: Vec<(String, Vec<u8>)>,
    /// `None` when all codes keep their meaning.
    codes: Option<BTreeMap<CodeKey, Vec<u8>>>,
    /// The texts of a simple font by the old codes.
    texts: BTreeMap<CodeKey, String>,
}

/// A font program and how a descriptor names it.
struct NewProgram {
    key: &'static str,
    dict: Dictionary,
    data: Vec<u8>,
}

fn add_stream(document: &mut Document, dict: Dictionary, data: Vec<u8>) -> ObjectId {
    let mut stream = Stream::new(dict, data);
    // Data that does not get smaller stays plain.
    let _ = stream.compress();
    document.add_object(stream)
}

impl NewFont {
    fn install(mut self, document: &mut Document, id: ObjectId) {
        if let Some(mut descriptor) = self.descriptor {
            if let Some(program) = self.program {
                let stream = add_stream(document, program.dict, program.data);
                descriptor.set(program.key, stream);
            }
            let descriptor = document.add_object(descriptor);
            self.descendant
                .as_mut()
                .unwrap_or(&mut self.font)
                .set("FontDescriptor", descriptor);
        }
        if let Some(descendant) = self.descendant {
            let descendant = document.add_object(descendant);
            self.font
                .set("DescendantFonts", vec![Object::Reference(descendant)]);
        }
        if !self.glyphs.is_empty() {
            let mut glyphs = Dictionary::new();
            for (name, content) in self.glyphs {
                glyphs.set(name, add_stream(document, Dictionary::new(), content));
            }
            self.font.set("CharProcs", glyphs);
        }
        if let Some(to_unicode) = self.to_unicode {
            let to_unicode = add_stream(document, Dictionary::new(), to_unicode);
            self.font.set("ToUnicode", to_unicode);
        }
        document.objects.insert(id, Object::Dictionary(self.font));
    }
}

/// What is drawn now, what the texts on the pages say, and the font.
type DrawnFont<'a> = (&'a Census, &'a Compared<'a>, ObjectId);

fn new_font(
    document: &Document,
    drawn: DrawnFont<'_>,
    tag: &str,
    budget: &mut Budget,
) -> Result<NewFont> {
    let (census, _, id) = drawn;
    if let Some(obstacle) = census.obstacles.get(&id) {
        return Err(refuse(*obstacle));
    }
    if census.may_be_used_unread(id) {
        return Err(refuse("content that may use it cannot be read"));
    }
    let dict = document
        .get_dictionary(id)
        .map_err(|_| refuse("it is not a dictionary"))?;
    budget.spend_on(document, dict)?;
    let codes = census
        .code_order
        .get(&id)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let spaced = census.spaced.contains(&id);
    match name_entry(document, dict, b"Subtype") {
        Some(b"Type3") => type3_font(document, (drawn, dict), codes, spaced, budget),
        Some(b"Type0") => {
            let metrics = census
                .metrics
                .get(&id)
                .ok_or_else(|| refuse("its metrics cannot be read"))?;
            composite_font(document, (drawn, dict), codes, metrics, tag, budget)
        }
        Some(b"Type1" | b"MMType1" | b"TrueType") => {
            simple_font(document, (drawn, dict), codes, spaced, tag, budget)
        }
        _ => Err(refuse("its kind is not supported")),
    }
}

/// The part of an embedded Type 1 or CFF font that says which glyph a one-byte
/// code draws, when the PDF file does not say it.
pub(crate) fn encoding_program<'a>(
    document: &'a Document,
    font: &'a Dictionary,
) -> Option<&'a Object> {
    let has_base = match entry(document, font, b"Encoding") {
        Some(Object::Dictionary(encoding)) => encoding.has(b"BaseEncoding"),
        encoding => encoding.is_some(),
    };
    if has_base
        || !matches!(
            name_entry(document, font, b"Subtype"),
            Some(b"Type1" | b"MMType1")
        )
    {
        return None;
    }
    let descriptor = dict_entry(document, font, b"FontDescriptor")?;
    [b"FontFile".as_slice(), b"FontFile3"]
        .into_iter()
        .find_map(|key| descriptor.get(key).ok())
}

/// The names that a font program itself gives to one-byte codes, when they
/// count. `None` when the program does not say.
pub(crate) fn built_in_glyph_names(
    document: &Document,
    font: &Dictionary,
) -> Option<BTreeMap<u8, Vec<u8>>> {
    let program = follow(document, encoding_program(document, font)?);
    let program = decode_bounded(document, program.as_stream().ok()?, Leftovers::Skip).ok()?;
    if program.starts_with(b"%!") {
        return redact_type1::built_in_encoding(&program);
    }
    let font = CffFont::read(&program).ok()?;
    let names = font.encoding().into_iter();
    Some(names.map(|(code, name)| (code, name.to_vec())).collect())
}

/// Whether a simple or descendant font has a program.
fn is_embedded(document: &Document, font: &Dictionary) -> bool {
    dict_entry(document, font, b"FontDescriptor").is_some_and(|descriptor| {
        [b"FontFile".as_slice(), b"FontFile2", b"FontFile3"]
            .iter()
            .any(|key| descriptor.has(key))
    })
}

/// The font's program; `None` when the font is not embedded.
fn embedded_program(
    document: &Document,
    descriptor: Option<&Dictionary>,
    budget: &mut Budget,
) -> Result<Option<Vec<u8>>> {
    let Some(descriptor) = descriptor else {
        return Ok(None);
    };
    let mut programs = [b"FontFile".as_slice(), b"FontFile2", b"FontFile3"]
        .into_iter()
        .filter(|key| {
            *key == b"FontFile2" && descriptor.has(key)
                || entry(document, descriptor, key).is_some()
        });
    let Some(key) = programs.next() else {
        return Ok(None);
    };
    if programs.next().is_some() {
        return Err(refuse("it has more than one program"));
    }
    let program = entry(document, descriptor, key)
        .and_then(|program| program.as_stream().ok())
        .ok_or_else(|| refuse("its program is missing"))?;
    let program = decode_bounded(document, program, Leftovers::Skip)
        .ok()
        .filter(|program| program.len() <= redact_truetype::MAX_PROGRAM_BYTES)
        .ok_or_else(|| refuse("its program cannot be decoded"))?;
    budget.spend(program.len())?;
    Ok(Some(program))
}

/// A font program, by what its data says it is. Viewers do not go by the key
/// in the descriptor either.
enum Outlines<'a> {
    TrueType(&'a [u8]),
    Cff {
        font: Box<CffFont<'a>>,
        /// The program is a table of an OpenType font, which can have other
        /// ways to find a glyph.
        in_open_type: bool,
    },
    Type1(Type1Font),
}

impl<'a> Outlines<'a> {
    fn read(program: &'a [u8]) -> Result<Self> {
        if program.starts_with(b"%!") {
            return Type1Font::read(program).map(Self::Type1).map_err(refuse);
        }
        let table = cff_table(program);
        if table.is_none() && program.first() != Some(&1) {
            return Ok(Self::TrueType(program));
        }
        let font = CffFont::read(table.unwrap_or(program)).map_err(refuse)?;
        Ok(Self::Cff {
            font: Box::new(font),
            in_open_type: table.is_some(),
        })
    }

    /// Writes a program with `glyphs` only, behind an empty glyph 0. `codes`:
    /// their one-byte codes, for a simple font.
    fn reduced(
        &self,
        name: &str,
        glyphs: &[u16],
        codes: Option<&[u8]>,
        budget: &mut Budget,
    ) -> Result<(Reduced, NewProgram)> {
        let (mut reduced, key, mut dict) = match (self, codes) {
            (Self::TrueType(program), _) => {
                let reduced = redact_truetype::reduce(program, glyphs, codes).map_err(refuse)?;
                let dict = dictionary! { "Length1" => reduced.program.len() as i64 };
                (reduced, "FontFile2", dict)
            }
            (Self::Cff { font, .. }, _) => {
                let keys = codes.map_or(Keys::Numbers, Keys::Codes);
                let reduced = font.reduce(name, glyphs, keys).map_err(refuse)?;
                let kind = match codes {
                    Some(_) => "Type1C",
                    None => "CIDFontType0C",
                };
                (reduced, "FontFile3", dictionary! { "Subtype" => kind })
            }
            (Self::Type1(font), Some(codes)) => {
                let new = font.reduce(name, glyphs, codes).map_err(refuse)?;
                let [open, secret] = new.lengths.map(|length| length as i64);
                let dict = dictionary! {
                    "Length1" => open,
                    "Length2" => secret,
                    "Length3" => 0,
                };
                (new.reduced, "FontFile", dict)
            }
            (Self::Type1(_), None) => return Err(refuse("its kind does not fit its program")),
        };
        budget.spend(reduced.program.len())?;
        budget.spend_points(reduced.points)?;
        let data = std::mem::take(&mut reduced.program);
        dict.set("Length", data.len() as i64);
        Ok((reduced, NewProgram { key, dict, data }))
    }
}

/// The descriptor of a reduced font, from its new program. The old line height
/// may have been measured on letters that are gone. Readers take the boxes of
/// a composite font's letters from its program, so there the line height is
/// what the program declares, if it does. The letters of a simple font all get
/// the line height as their box; measured on the kept letters, no box gets
/// higher than it was. A program that declares nothing about the whole font
/// leaves the slant to the old descriptor.
fn embedded_descriptor(
    document: &Document,
    old: Option<&Dictionary>,
    name: &str,
    new: &Reduced,
    is_composite: bool,
) -> Dictionary {
    let old_number = |key: &[u8]| old.and_then(|old| number_of(document, old.get(key).ok()?));
    let declared = new.declared.as_ref();
    let (mut ascent, mut descent) = match declared {
        Some(line) if is_composite => (line.ascent.trunc(), line.descent.trunc()),
        _ => (new.bbox[3].ceil(), new.bbox[1].floor()),
    };
    if ascent - descent < MIN_LINE_HEIGHT {
        ascent = ascent.max(FLAT_LINE.0);
        descent = descent.min(FLAT_LINE.1);
    }
    let fixed_pitch = declared.is_some_and(|new| new.fixed_pitch);
    let italic_angle = declared.map_or_else(
        || old_number(b"ItalicAngle").unwrap_or(0.0),
        |new| new.italic_angle,
    );
    let mut flags = 4;
    if fixed_pitch {
        flags |= 1;
    }
    if italic_angle != 0.0 {
        flags |= 64;
    }
    dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => Object::Name(name.as_bytes().to_vec()),
        "Flags" => flags,
        "FontBBox" => vec![
            number_object(new.bbox[0].floor()),
            number_object(new.bbox[1].floor()),
            number_object(new.bbox[2].ceil()),
            number_object(new.bbox[3].ceil()),
        ],
        "ItalicAngle" => number_object(italic_angle),
        "Ascent" => number_object(ascent),
        "Descent" => number_object(descent),
        "CapHeight" => number_object(ascent),
        "StemV" => 80,
    }
}

/// The descriptor of a font that is not embedded: what helps a viewer to pick
/// a similar font, and nothing about the letters in use. A font with a subset
/// tag once held these letters only, and its heights may be theirs.
fn plain_descriptor(document: &Document, old: &Dictionary) -> Dictionary {
    let keys = [
        b"Type".as_slice(),
        b"FontName",
        b"FontFamily",
        b"FontStretch",
        b"FontWeight",
        b"Flags",
        b"ItalicAngle",
        b"StemV",
        b"StemH",
    ];
    let heights = [
        b"FontBBox".as_slice(),
        b"Ascent",
        b"Descent",
        b"Leading",
        b"CapHeight",
        b"XHeight",
    ];
    let is_whole = !name_entry(document, old, b"FontName").is_some_and(has_tag);
    let mut new = Dictionary::new();
    for key in keys
        .into_iter()
        .chain(heights.into_iter().filter(|_| is_whole))
    {
        if let Some(value) = entry(document, old, key) {
            new.set(key, direct_copy(document, value, 0));
        }
    }
    new
}

/// One-byte codes 1, 2, 3 and so on for `codes`, in their order. Code 32 takes
/// word spacing, so it only ever stands for an old code 32 that is a space.
fn fresh_codes(
    codes: &[CodeKey],
    taken: &BTreeSet<u8>,
    has_space: bool,
) -> Result<BTreeMap<CodeKey, u8>> {
    let mut free = (1..=u8::MAX)
        .chain([0])
        .filter(|code| *code != SPACE && !taken.contains(code));
    codes
        .iter()
        .map(|code| {
            let new = if has_space && code.value == u32::from(SPACE) {
                Some(SPACE)
            } else {
                free.next()
            };
            Ok((*code, new.ok_or_else(|| refuse("it has too many codes"))?))
        })
        .collect()
}

/// Whether code 32 of a simple font is a space. In a font whose codes only
/// count its letters it can be any letter, which then is counted again like
/// the others. `spaced`: word spacing applies to the code.
fn code_32_is_space(texts: &Texts, spaced: bool) -> Result<bool> {
    match texts.get(code_key(&[SPACE])) {
        Some(text) if is_blank(text) => Ok(true),
        Some(_) if spaced => Err(refuse("word spacing applies to one of its letters")),
        Some(_) => Ok(false),
        None => Ok(spaced),
    }
}

/// A character that a reader would copy and see.
fn is_visible(character: Option<char>) -> bool {
    character.is_some_and(|character| !character.is_control() && !character.is_whitespace())
}

fn is_blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

fn as_new_codes(codes: &BTreeMap<CodeKey, u8>) -> BTreeMap<CodeKey, Vec<u8>> {
    codes.iter().map(|(old, new)| (*old, vec![*new])).collect()
}

/// Sets `/FirstChar`, `/LastChar` and `/Widths` from the drawn codes. Codes in
/// between that are not drawn get the width 0.
fn set_simple_widths(font: &mut Dictionary, widths: &BTreeMap<u8, f64>) {
    let (Some((first, _)), Some((last, _))) = (widths.first_key_value(), widths.last_key_value())
    else {
        return;
    };
    font.set("FirstChar", i64::from(*first));
    font.set("LastChar", i64::from(*last));
    let all: Vec<Object> = (*first..=*last)
        .map(|code| number_object(widths.get(&code).copied().unwrap_or(0.0)))
        .collect();
    font.set("Widths", all);
}

/// A code-to-text table for exactly these codes.
fn to_unicode<'a>(
    spaces: &[(String, String)],
    texts: impl Iterator<Item = (Vec<u8>, &'a str)>,
) -> Vec<u8> {
    let hex = |bytes: &[u8]| -> String { bytes.iter().map(|byte| format!("{byte:02X}")).collect() };
    let mut out = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n",
    );
    out.push_str(&format!("{} begincodespacerange\n", spaces.len()));
    for (first, last) in spaces {
        out.push_str(&format!("<{first}> <{last}>\n"));
    }
    out.push_str("endcodespacerange\n");
    let mut lines: Vec<(Vec<u8>, String)> = texts
        .map(|(code, text)| {
            let text: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            (code, hex(&text))
        })
        .collect();
    lines.sort_unstable();
    for lines in lines.chunks(100) {
        out.push_str(&format!("{} beginbfchar\n", lines.len()));
        for (code, text) in lines {
            out.push_str(&format!("<{}> <{text}>\n", hex(code)));
        }
        out.push_str("endbfchar\n");
    }
    out.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    out.into_bytes()
}

fn one_byte_codes() -> [(String, String); 1] {
    [("00".to_string(), "FF".to_string())]
}

// ---------------------------------------------------------------------------
// Simple fonts
// ---------------------------------------------------------------------------

/// The upper half of MacRomanEncoding, codes 128 to 255.
const MAC_ROMAN_HIGH: &str = "ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü†°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø\
    ¿¡¬√ƒ≈∆«»…\u{A0}ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄¤‹›ﬁﬂ‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{F8FF}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";

fn mac_code(character: char) -> Option<u8> {
    if character.is_ascii() {
        return u8::try_from(character).ok();
    }
    let index = MAC_ROMAN_HIGH.chars().position(|high| high == character)?;
    u8::try_from(index + 128).ok()
}

/// The `/Encoding` of a simple or Type 3 font.
#[derive(Default)]
struct SimpleEncoding {
    present: bool,
    base: Option<Vec<u8>>,
    /// `/Differences`.
    names: BTreeMap<u8, Vec<u8>>,
}

impl SimpleEncoding {
    fn read(document: &Document, font: &Dictionary) -> Self {
        let mut encoding = Self::default();
        match entry(document, font, b"Encoding") {
            Some(Object::Name(name)) => encoding.base = Some(name.clone()),
            Some(Object::Dictionary(dict)) => {
                encoding.base = name_entry(document, dict, b"BaseEncoding").map(<[u8]>::to_vec);
                let mut next = None;
                for item in array_entry(document, dict, b"Differences")
                    .into_iter()
                    .flatten()
                {
                    match follow(document, item) {
                        Object::Integer(code) => next = u8::try_from(*code).ok(),
                        Object::Name(name) => {
                            if let Some(code) = next {
                                encoding.names.insert(code, name.clone());
                                next = code.checked_add(1);
                            }
                        }
                        _ => next = None,
                    }
                }
            }
            _ => return encoding,
        }
        encoding.present = true;
        encoding
    }

    fn base_character(&self, code: u8) -> Option<char> {
        match self.base.as_deref() {
            Some(b"MacRomanEncoding") if code >= 128 => {
                MAC_ROMAN_HIGH.chars().nth(usize::from(code) - 128)
            }
            Some(base) => base_encoding_char(base, code),
            None => base_encoding_char(b"StandardEncoding", code),
        }
    }

    /// The glyph name of a code, where one is given or standard.
    fn glyph_name(&self, code: u8) -> Option<&[u8]> {
        self.names.get(&code).map(Vec::as_slice).or_else(|| {
            let base = self.base.as_deref()?;
            base_encoding_glyph_name(base, code).map(str::as_bytes)
        })
    }
}

/// The text of a font's codes.
#[derive(Debug)]
struct Texts {
    listed: BTreeMap<CodeKey, String>,
    /// The codes only count the letters, from 1 on, so a code without a text
    /// does not tell one.
    only_count: bool,
    /// Codes without a text of their own; the page gives the text.
    given_by_page: BTreeSet<CodeKey>,
}

impl Texts {
    fn new(listed: BTreeMap<CodeKey, String>) -> Self {
        Self {
            only_count: listed.iter().any(|(code, text)| {
                code.value < u32::from(SPACE) && text.chars().any(char::is_alphanumeric)
            }),
            listed,
            given_by_page: BTreeSet::new(),
        }
    }

    /// Replaces texts that a letter only had because of text that is gone.
    fn keep_known(&mut self, drawn: DrawnFont<'_>, codes: &[CodeKey]) -> Result<()> {
        let (census, compared, font) = drawn;
        for code in codes {
            match compared.text((font, *code), census.count(font, *code)) {
                KnownText::AsListed => {}
                KnownText::Given(text) => {
                    for len in [1, 2, code.len] {
                        let value = code.value;
                        self.listed.remove(&CodeKey { len, value });
                    }
                    match text {
                        Some(text) => drop(self.listed.insert(*code, text)),
                        None => drop(self.given_by_page.insert(*code)),
                    }
                }
                KnownText::Unknown => return Err(refuse("the text of a letter is not known")),
            }
        }
        Ok(())
    }

    /// `own_codes`: the codes are an embedded font's own and say nothing about
    /// the letters, so only `/ToUnicode` counts.
    fn of_simple(
        document: &Document,
        font: &Dictionary,
        encoding: &SimpleEncoding,
        own_codes: bool,
    ) -> Self {
        let mut texts = if own_codes {
            BTreeMap::new()
        } else {
            simple_font_text(document, font)
        };
        for code in 128..=u8::MAX {
            if encoding.base.as_deref() == Some(b"MacRomanEncoding")
                && !encoding.names.contains_key(&code)
                && let Some(character) = encoding.base_character(code)
            {
                texts.insert(code_key(&[code]), character.to_string());
            }
        }
        texts.extend(lenient_to_unicode(document, font));
        Self::new(texts)
    }

    /// Viewers take code 32 for a space when nothing tells its text. That is
    /// right when its glyph is blank.
    fn note_blank_space(
        &mut self,
        codes: &[CodeKey],
        is_blank: impl FnOnce() -> Result<bool>,
    ) -> Result<()> {
        let space = code_key(&[SPACE]);
        if codes.contains(&space) && self.get(space).is_none() && is_blank()? {
            self.listed.insert(space, " ".to_string());
        }
        Ok(())
    }

    /// Some tables list one-byte codes with two bytes, or the other way round.
    fn get(&self, code: CodeKey) -> Option<&str> {
        [code.len, 1, 2]
            .into_iter()
            .find_map(|len| {
                self.listed.get(&CodeKey {
                    len,
                    value: code.value,
                })
            })
            .map(String::as_str)
    }

    /// Like [`Self::get`]. Refuses when a viewer may take the text of the code
    /// from its glyph name or from its number, which the new font does not keep.
    fn of_glyph(&self, code: CodeKey, name: Option<&[u8]>) -> Result<Option<&str>> {
        let text = self.get(code);
        let telling = name.is_some_and(|name| {
            // Names with a number usually only count the glyphs, except in the
            // public lists of Cyrillic, Hebrew and Arabic letters.
            name.starts_with(b"afii")
                || name != b".notdef" && !name.iter().any(u8::is_ascii_digit) && !name.is_empty()
        });
        let number = !self.only_count && is_visible(char::from_u32(code.value));
        if text.is_none() && (telling || number) && !self.given_by_page.contains(&code) {
            return Err(refuse("the text of a letter would be lost"));
        }
        Ok(text)
    }
}

fn simple_font(
    document: &Document,
    (drawn, old): (DrawnFont<'_>, &Dictionary),
    codes: &[CodeKey],
    spaced: bool,
    tag: &str,
    budget: &mut Budget,
) -> Result<NewFont> {
    let descriptor = dict_entry(document, old, b"FontDescriptor");
    let base_name = name_entry(document, old, b"BaseFont").unwrap_or(b"Font");
    let program = embedded_program(document, descriptor, budget)?;
    // A viewer has its own widths for a font that it has to find itself.
    let metrics = match program.is_none() && !old.has(b"Widths") {
        true => None,
        false => Some(
            parse_font(document, &Object::Reference(drawn.2), 0)
                .map_err(|_| refuse("its metrics cannot be read"))?,
        ),
    };
    let width = |code: u8| {
        let metrics = metrics
            .as_ref()
            .ok_or_else(|| refuse("a letter has no width"))?;
        let mut width = None;
        metrics
            .for_each_code(&[code], 0, |code| {
                width = Some(code.width);
                Ok(())
            })
            .ok();
        width.ok_or_else(|| refuse("a letter has no width"))
    };
    let encoding = SimpleEncoding::read(document, old);
    let symbolic = descriptor
        .and_then(|descriptor| entry(document, descriptor, b"Flags"))
        .and_then(|flags| flags.as_i64().ok())
        .is_some_and(|flags| flags & 4 != 0);
    let own_codes = program.is_some() && symbolic && !encoding.present;
    let mut texts = Texts::of_simple(document, old, &encoding, own_codes);
    texts.keep_known(drawn, codes)?;
    let Some(program) = program else {
        let has_space = code_32_is_space(&texts, spaced)?;
        return plain_simple_font(document, old, codes, has_space, &encoding, &texts, width);
    };

    let outlines = Outlines::read(&program)?;
    let mut keeps_codes = false;
    let glyphs = if let Outlines::TrueType(program) = &outlines {
        let lookup = Lookup::new(program).map_err(refuse)?;
        let finder = lookup.face().map_err(refuse)?;
        keeps_codes = own_codes
            && !old.has(b"ToUnicode")
            && texts.listed.is_empty()
            && texts.given_by_page.is_empty()
            && codes_are_characters(&finder);
        let glyph = |code: &CodeKey| {
            let has_blank = texts
                .get(*code)
                .map_or(code.value == u32::from(SPACE), |text| {
                    !text.is_empty() && is_blank(text)
                });
            let kind = (symbolic, has_blank);
            let glyph = simple_glyph(&finder, &encoding, kind, code.value as u8)?;
            let name = encoding.names.get(&(code.value as u8)).cloned();
            Ok(SimpleGlyph::of_true_type(&finder, glyph, name))
        };
        codes.iter().map(glyph).collect::<Result<Vec<_>>>()?
    } else {
        if name_entry(document, old, b"Subtype") == Some(b"TrueType") {
            return Err(refuse("its kind does not fit its program"));
        }
        texts = Texts::new(lenient_to_unicode(document, old));
        texts.keep_known(drawn, codes)?;
        let named = NamedGlyphs::read(&outlines)?;
        let mut glyphs = Vec::with_capacity(codes.len());
        for code in codes {
            let glyph = named.glyph(&encoding, symbolic, code.value as u8)?;
            if texts.get(*code).is_none()
                && !texts.given_by_page.contains(code)
                && let Some(text) = glyph.name.as_deref().and_then(glyph_name_text)
            {
                texts.listed.insert(*code, text);
            }
            glyphs.push(glyph);
        }
        budget.spend_points(named.work.borrow().done())?;
        glyphs
    };
    texts.note_blank_space(codes, || {
        let space = codes.iter().position(|code| code.value == SPACE.into());
        Ok(space.is_some_and(|space| glyphs[space].is_blank))
    })?;
    let new_codes = match keeps_codes {
        true => codes.iter().map(|code| (*code, code.value as u8)).collect(),
        false => fresh_codes(codes, &BTreeSet::new(), code_32_is_space(&texts, spaced)?)?,
    };
    let mut widths = BTreeMap::new();
    let mut lines = Vec::new();
    let mut texts_by_code = BTreeMap::new();
    for (code, glyph) in codes.iter().zip(&glyphs) {
        let byte = code.value as u8;
        let new = new_codes[code];
        let text = match keeps_codes {
            true => texts.get(*code),
            false => texts.of_glyph(*code, glyph.name.as_deref())?,
        };
        if glyph.is_picture && !text.is_some_and(is_blank) {
            return Err(refuse(ONLY_A_PICTURE));
        }
        widths.insert(new, width(byte)?);
        lines.extend(text.map(|text| (vec![new], text)));
        texts_by_code.extend(text.map(|text| (*code, text.to_string())));
    }
    let numbers: Vec<u16> = glyphs.iter().map(|glyph| glyph.number).collect();
    let slots: Vec<u8> = codes.iter().map(|code| new_codes[code]).collect();
    let name = format!("{tag}+{}", plain_name(base_name));
    let (reduced, program) = outlines.reduced(&name, &numbers, Some(&slots), budget)?;
    let mut font = dictionary! {
        "Type" => "Font",
        "Subtype" => "TrueType",
        "BaseFont" => Object::Name(name.as_bytes().to_vec()),
    };
    if !matches!(outlines, Outlines::TrueType(_)) {
        font.set("Subtype", "Type1");
        font.set("Encoding", new_encoding(&slots));
    }
    set_simple_widths(&mut font, &widths);
    Ok(NewFont {
        font,
        descriptor: Some(embedded_descriptor(
            document, descriptor, &name, &reduced, false,
        )),
        program: Some(program),
        to_unicode: (!keeps_codes).then(|| to_unicode(&one_byte_codes(), lines.into_iter())),
        codes: Some(as_new_codes(&new_codes)),
        texts: texts_by_code,
        ..NewFont::default()
    })
}

/// Whether the codes of a font that does not tell their text are characters.
/// Viewers do not agree on those above 126, so such codes stay as they are and
/// every viewer reads them as before. Codes that count the letters would show
/// the order in which these were first drawn. They leave out no number except
/// some that strings have to escape or that have no letter.
fn codes_are_characters(finder: &GlyphFinder<'_>) -> bool {
    let is_held = |code: &u8| {
        let glyph = finder.by_symbol_code(*code);
        *code != SPACE && glyph.or_else(|| finder.by_mac_code(*code)).is_some()
    };
    let held: Vec<u8> = (0..=u8::MAX).filter(is_held).collect();
    let (Some(first), Some(last)) = (held.first(), held.last()) else {
        return true;
    };
    let may_be_left_out = |code| matches!(code, b'(' | b')' | b'\\' | 0x7F..=0xA0 | 0xAD);
    *first > SPACE
        && (first == last
            || (*first..*last).any(|code| !held.contains(&code) && !may_be_left_out(code)))
}

const ONLY_A_PICTURE: &str = "a letter is stored only as a picture";

/// The glyph of a one-byte code.
struct SimpleGlyph {
    number: u16,
    /// It draws nothing.
    is_blank: bool,
    /// It has no outline, but the font also stores glyphs as pictures.
    is_picture: bool,
    /// The name that may tell its text.
    name: Option<Vec<u8>>,
}

impl SimpleGlyph {
    fn of_true_type(finder: &GlyphFinder<'_>, number: u16, name: Option<Vec<u8>>) -> Self {
        let has_outline = finder.has_outline(number);
        Self {
            number,
            is_blank: !has_outline && !finder.has_bitmaps(),
            is_picture: !has_outline && finder.has_bitmaps(),
            name,
        }
    }
}

/// `/Encoding` with the names that glyphs have in new programs.
fn new_encoding(codes: &[u8]) -> Dictionary {
    let mut codes = codes.to_vec();
    codes.sort_unstable();
    let names: Vec<Object> = codes
        .into_iter()
        .flat_map(|code| {
            [
                Object::Integer(code.into()),
                Object::Name(glyph_name(code).into_bytes()),
            ]
        })
        .collect();
    dictionary! { "Type" => "Encoding", "Differences" => names }
}

/// The glyphs of a Type 1 or CFF font, which are found by their names.
struct NamedGlyphs<'a> {
    outlines: &'a Outlines<'a>,
    numbers: BTreeMap<&'a [u8], u16>,
    /// The names that the program itself gives to codes.
    encoding: BTreeMap<u8, &'a [u8]>,
    work: RefCell<Work>,
}

impl<'a> NamedGlyphs<'a> {
    fn read(outlines: &'a Outlines<'a>) -> Result<Self> {
        let (numbers, encoding) = match outlines {
            Outlines::TrueType(_) => return Err(refuse("its glyphs have no names")),
            Outlines::Type1(font) => (font.names(), font.encoding()),
            Outlines::Cff { font, in_open_type } => {
                let numbers = font
                    .names()
                    .ok_or_else(|| refuse("the names of its glyphs are not clear"))?;
                // Viewers do not agree on the encoding of an OpenType font.
                let encoding = match in_open_type {
                    true => BTreeMap::new(),
                    false => font.encoding(),
                };
                (numbers, encoding)
            }
        };
        Ok(Self {
            outlines,
            numbers,
            encoding,
            work: RefCell::default(),
        })
    }

    fn is_blank(&self, glyph: u16) -> Result<bool> {
        let mut work = self.work.borrow_mut();
        match self.outlines {
            Outlines::TrueType(_) => return Ok(false),
            Outlines::Cff { font, .. } => font.is_blank(glyph, &mut work),
            Outlines::Type1(font) => font.is_blank(glyph, &mut work),
        }
        .map_err(refuse)
    }

    /// How high a glyph reaches in thousandths of the text size, if it draws
    /// something.
    fn top(&self, glyph: u16) -> Option<f64> {
        let mut work = self.work.borrow_mut();
        let bounds = match self.outlines {
            Outlines::TrueType(_) => None,
            Outlines::Cff { font, .. } => font.bounds(glyph, &mut work),
            Outlines::Type1(font) => font.bounds(glyph, &mut work),
        };
        bounds.map(|bounds| bounds[3])
    }

    /// The glyph of a code. The names that different viewers may go by must
    /// lead to the same one.
    fn glyph(&self, encoding: &SimpleEncoding, symbolic: bool, code: u8) -> Result<SimpleGlyph> {
        let mut names: Vec<&[u8]> = Vec::new();
        if let Some(name) = encoding.names.get(&code) {
            names.push(name);
        } else if let Some(base) = encoding.base.as_deref() {
            names.extend(encoding_glyph_name(base, code).map(str::as_bytes));
        } else {
            names.extend(self.encoding.get(&code).copied());
            if !symbolic {
                names.extend(encoding_glyph_name(b"StandardEncoding", code).map(str::as_bytes));
            }
        }
        let mut found = names
            .iter()
            .filter_map(|name| Some((*self.numbers.get(name)?, *name)));
        let first = found.next();
        if first.is_some_and(|(glyph, _)| found.any(|(other, _)| other != glyph)) {
            return Err(refuse("its tables disagree about a letter"));
        }
        let name = first.map(|(_, name)| name).or(names.first().copied());
        let text = name.and_then(glyph_name_text);
        let has_text = text.is_some_and(|text| !is_blank(&text));
        let number = match first {
            Some((glyph, _)) => glyph,
            // A blank that the font does not have.
            None if !has_text && self.has_blank_notdef()? => self
                .numbers
                .get(b".notdef".as_slice())
                .copied()
                .unwrap_or(0),
            None => return Err(refuse("a letter has no glyph")),
        };
        Ok(SimpleGlyph {
            number,
            is_blank: self.is_blank(number)?,
            is_picture: false,
            name: name.map(<[u8]>::to_vec),
        })
    }

    /// Some viewers draw the glyph `.notdef` for a letter without a glyph.
    fn has_blank_notdef(&self) -> Result<bool> {
        match self.outlines {
            Outlines::Cff { .. } => self.is_blank(0),
            _ => self
                .numbers
                .get(b".notdef".as_slice())
                .map_or(Ok(false), |glyph| self.is_blank(*glyph)),
        }
    }
}

/// The glyph of a one-byte code. Viewers do not agree on which table of the
/// program counts when a file is not clear about it, so all tables that may
/// count must lead to the same glyph. `has_blank`: the text of the code is a
/// blank, so nothing is missing when the font has no glyph for it.
fn simple_glyph(
    finder: &GlyphFinder<'_>,
    encoding: &SimpleEncoding,
    (symbolic, has_blank): (bool, bool),
    code: u8,
) -> Result<u16> {
    let mut found = BTreeSet::new();
    if encoding.present {
        let name = encoding.names.get(&code);
        let character = match name {
            Some(name) => glyph_name_text(name).and_then(|text| single_character(&text)),
            None => encoding.base_character(code),
        };
        if let Some(character) = character {
            found.extend(finder.by_character(character));
            found.extend(mac_code(character).and_then(|code| finder.by_mac_code(code)));
        }
        if let Some(name) = name.and_then(|name| std::str::from_utf8(name).ok()) {
            found.extend(finder.by_name(name));
        }
        found.extend(finder.by_symbol_code(code));
    }
    if symbolic || !encoding.present {
        found.extend(finder.by_symbol_code(code));
        found.extend(finder.by_mac_code(code));
    }
    if symbolic && !encoding.present && !finder.has_code_tables() {
        // Viewers then look the code up as a character.
        found.extend(finder.by_character(char::from(code)));
    }
    if !symbolic && !encoding.present {
        // Nothing says how to read the codes; Latin letters are the usual case.
        found.extend(
            encoding
                .base_character(code)
                .and_then(|c| finder.by_character(c)),
        );
    }
    let mut found = found.into_iter();
    match (found.next(), found.next()) {
        (Some(glyph), None) => Ok(glyph),
        (Some(_), Some(_)) => Err(refuse("its tables disagree about a letter")),
        (None, _) if has_blank && !finder.has_outline(0) => Ok(0),
        (None, _) => Err(refuse("a letter has no glyph")),
    }
}

/// How high the letters of an embedded simple font reach by their outlines, by
/// code, in thousandths of the text size; `None` for one that draws nothing. A
/// code is missing when it is not clear which glyph it draws, and all are when
/// the font cannot be read with little work.
pub(crate) fn letter_tops(document: &Document, font: &Dictionary) -> LetterTops {
    read_letter_tops(document, font).unwrap_or_default()
}

pub(crate) type LetterTops = BTreeMap<u8, Option<f64>>;

fn read_letter_tops(document: &Document, font: &Dictionary) -> Option<LetterTops> {
    let descriptor = dict_entry(document, font, b"FontDescriptor");
    let program = embedded_program(document, descriptor, &mut Budget::default()).ok()??;
    let encoding = SimpleEncoding::read(document, font);
    let flags = entry(document, descriptor?, b"Flags").and_then(|flags| flags.as_i64().ok());
    let symbolic = flags.is_some_and(|flags| flags & 4 != 0);
    let is_true_type = name_entry(document, font, b"Subtype") == Some(b"TrueType");
    let mut tops = BTreeMap::new();
    match Outlines::read(&program).ok()? {
        Outlines::TrueType(program) => {
            if !redact_truetype::takes_little_work(program) {
                return None;
            }
            let lookup = Lookup::new(program).ok()?;
            let finder = lookup.face().ok()?;
            for code in 0..=255 {
                let kind = (symbolic, false);
                if let Ok(glyph) = simple_glyph(&finder, &encoding, kind, code)
                    && !finder.has_bitmaps()
                    && !finder.is_variable()
                {
                    tops.insert(code, finder.top(glyph));
                }
            }
        }
        _ if is_true_type => return None,
        outlines => {
            let mut named = NamedGlyphs::read(&outlines).ok()?;
            let steps = program.len().saturating_mul(CFF_STEPS_PER_BYTE);
            named.work = RefCell::new(Work::of(steps));
            for code in 0..=255 {
                if let Ok(glyph) = named.glyph(&encoding, symbolic, code) {
                    tops.insert(code, named.top(glyph.number));
                }
                if named.work.borrow().is_used_up() {
                    return None;
                }
            }
        }
    }
    Some(tops)
}

/// The character of a text; a ligature has one of its own.
fn single_character(text: &str) -> Option<char> {
    match text {
        "ff" => Some('\u{FB00}'),
        "fi" => Some('\u{FB01}'),
        "fl" => Some('\u{FB02}'),
        "ffi" => Some('\u{FB03}'),
        "ffl" => Some('\u{FB04}'),
        _ => {
            let mut characters = text.chars();
            characters.next().filter(|_| characters.next().is_none())
        }
    }
}

/// A simple font that is not embedded. Codes that a public encoding defines
/// keep their meaning; codes that the file defines get new numbers.
fn plain_simple_font(
    document: &Document,
    old: &Dictionary,
    codes: &[CodeKey],
    has_space: bool,
    encoding: &SimpleEncoding,
    texts: &Texts,
    width: impl Fn(u8) -> Result<f64>,
) -> Result<NewFont> {
    let own_name = |code: &CodeKey| encoding.names.get(&(code.value as u8));
    let is_public = |code: &&CodeKey| {
        own_name(code).is_none_or(|name| {
            encoding.base_character(code.value as u8).map(String::from) == glyph_name_text(name)
        })
    };
    let public: BTreeSet<CodeKey> = codes.iter().filter(is_public).copied().collect();
    let own: Vec<CodeKey> = codes
        .iter()
        .filter(|code| !public.contains(code))
        .copied()
        .collect();
    let taken = public.iter().map(|code| code.value as u8).collect();
    let mut new_codes = fresh_codes(&own, &taken, has_space)?;
    new_codes.extend(public.iter().map(|code| (*code, code.value as u8)));

    let mut font = Dictionary::new();
    font.set("Type", "Font");
    for key in [b"Subtype".as_slice(), b"BaseFont"] {
        if let Some(value) = entry(document, old, key) {
            font.set(key, value.clone());
        }
    }
    if encoding.names.is_empty() {
        if let Some(base) = &encoding.base {
            font.set("Encoding", Object::Name(base.clone()));
        }
    } else {
        let mut new = dictionary! { "Type" => "Encoding" };
        if let Some(base) = &encoding.base {
            new.set("BaseEncoding", Object::Name(base.clone()));
        }
        let mut names: Vec<(u8, &Vec<u8>)> = codes
            .iter()
            .filter_map(|code| Some((new_codes[code], own_name(code)?)))
            .collect();
        names.sort_unstable();
        let names = names
            .into_iter()
            .flat_map(|(code, name)| [Object::Integer(code.into()), Object::Name(name.clone())])
            .collect::<Vec<_>>();
        new.set("Differences", names);
        font.set("Encoding", new);
    }
    if old.has(b"Widths") {
        let widths = codes
            .iter()
            .map(|code| Ok((new_codes[code], width(code.value as u8)?)))
            .collect::<Result<_>>()?;
        set_simple_widths(&mut font, &widths);
    }
    let to_unicode = old.has(b"ToUnicode").then(|| {
        let lines = codes
            .iter()
            .filter_map(|code| Some((vec![new_codes[code]], texts.get(*code)?)));
        to_unicode(&one_byte_codes(), lines)
    });
    Ok(NewFont {
        font,
        descriptor: dict_entry(document, old, b"FontDescriptor")
            .map(|descriptor| plain_descriptor(document, descriptor)),
        to_unicode,
        codes: (!own.is_empty()).then(|| as_new_codes(&new_codes)),
        ..NewFont::default()
    })
}

// ---------------------------------------------------------------------------
// Composite fonts
// ---------------------------------------------------------------------------

/// One drawn code of a composite font.
struct CompositeLetter {
    code: CodeKey,
    cid: u16,
    width: f64,
    /// Vertical advance and position, for vertical writing.
    vertical: [f64; 3],
}

fn composite_font(
    document: &Document,
    (drawn, old): (DrawnFont<'_>, &Dictionary),
    codes: &[CodeKey],
    metrics: &FontMetrics,
    tag: &str,
    budget: &mut Budget,
) -> Result<NewFont> {
    let descendant = descendant_of(document, old)
        .and_then(|(font, _)| font.as_dict().ok())
        .ok_or_else(|| refuse("its descendant font is missing"))?;
    let vertical = metrics.writing_mode() == WritingMode::Vertical;
    let letters = composite_letters(document, descendant, codes, metrics, vertical)?;
    let listed = glyph_text_map(document, &Object::Reference(drawn.2), metrics);
    let mut texts = Texts::new(listed);
    texts.keep_known(drawn, codes)?;
    let descriptor = dict_entry(document, descendant, b"FontDescriptor");
    let Some(program) = embedded_program(document, descriptor, budget)? else {
        let parts = (old, descendant);
        return plain_composite_font(document, parts, &letters, metrics, &texts, vertical);
    };

    // Some collections have a known text for every glyph number.
    let ordering = cid_system_ordering(document, old, 0).ok().flatten();
    let known_text = matches!(
        ordering.as_deref(),
        Some(b"Japan1" | b"GB1" | b"CNS1" | b"Korea1" | b"KR")
    );
    let glyph_map = match entry(document, descendant, b"CIDToGIDMap") {
        None => None,
        Some(Object::Name(name)) if name == b"Identity" => None,
        Some(Object::Stream(map)) => Some(
            decode_bounded(document, map, Leftovers::Skip)
                .map_err(|_| refuse("its glyph map cannot be decoded"))?,
        ),
        Some(_) => return Err(refuse("its glyph map cannot be read")),
    };
    let outlines = Outlines::read(&program)?;
    let is_true_type = matches!(outlines, Outlines::TrueType(_));
    let kind = name_entry(document, descendant, b"Subtype");
    let characters = character_glyphs(&outlines, kind == Some(b"CIDFontType0"))?;
    let lookup = match &outlines {
        Outlines::TrueType(program) => Some(Lookup::new(program).map_err(refuse)?),
        _ => None,
    };
    let finder = lookup.as_ref().map(Lookup::face).transpose();
    let finder = finder.map_err(refuse)?;
    // Without a table, readers can only take codes that do not number the
    // glyphs for characters.
    let has_own_codes = glyph_map.is_some()
        || !matches!(
            name_entry(document, old, b"Encoding"),
            Some(b"Identity-H" | b"Identity-V")
        );
    let codes_tell = has_own_codes && !old.has(b"ToUnicode");
    let mut glyphs = Vec::with_capacity(letters.len());
    for letter in &letters {
        let glyph = match (&characters, &glyph_map) {
            (Some(characters), _) => *characters
                .get(&letter.cid)
                .ok_or_else(|| refuse("a letter has no glyph"))?,
            (None, None) => letter.cid,
            (None, Some(map)) => map
                .get(usize::from(letter.cid) * 2..usize::from(letter.cid) * 2 + 2)
                .map_or(0, |glyph| u16::from_be_bytes([glyph[0], glyph[1]])),
        };
        glyphs.push(glyph);
        let character = char::from_u32(letter.code.value);
        if codes_tell
            && texts.get(letter.code).is_none()
            && let Some(character) = character.filter(|character| !character.is_control())
        {
            let found = finder
                .as_ref()
                .and_then(|finder| finder.by_character(character));
            if found == Some(glyph) {
                texts.listed.insert(letter.code, character.to_string());
            } else if is_visible(Some(character)) {
                return Err(refuse("the text of a letter would be lost"));
            }
        }
    }
    let mut new_codes = BTreeMap::new();
    let mut lines = Vec::new();
    for (index, (letter, glyph)) in letters.iter().zip(&glyphs).enumerate() {
        let new = u16::try_from(index + 1).map_err(|_| refuse("it has too many codes"))?;
        let text = texts.get(letter.code);
        if text.is_none() && known_text && !texts.given_by_page.contains(&letter.code) {
            return Err(refuse("the text of a letter would be lost"));
        }
        let is_picture = |finder| SimpleGlyph::of_true_type(finder, *glyph, None).is_picture;
        if finder.as_ref().is_some_and(is_picture) && !text.is_some_and(is_blank) {
            return Err(refuse(ONLY_A_PICTURE));
        }
        new_codes.insert(letter.code, new.to_be_bytes().to_vec());
        lines.extend(text.map(|text| (new.to_be_bytes().to_vec(), text)));
    }

    let base_name = name_entry(document, descendant, b"BaseFont")
        .or_else(|| name_entry(document, old, b"BaseFont"))
        .unwrap_or(b"Font");
    let name = format!("{tag}+{}", plain_name(base_name));
    let (reduced, program) = outlines.reduced(&name, &glyphs, None, budget)?;
    let widths = letters.iter().map(|letter| number_object(letter.width));
    let mut new_descendant = dictionary! {
        "Type" => "Font",
        "Subtype" => if is_true_type { "CIDFontType2" } else { "CIDFontType0" },
        "BaseFont" => Object::Name(name.as_bytes().to_vec()),
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "DW" => 0,
        "W" => vec![Object::Integer(1), Object::Array(widths.collect())],
    };
    if is_true_type {
        new_descendant.set("CIDToGIDMap", "Identity");
    }
    if vertical {
        let metrics = letters
            .iter()
            .flat_map(|letter| letter.vertical)
            .map(number_object);
        new_descendant.set(
            "W2",
            vec![Object::Integer(1), Object::Array(metrics.collect())],
        );
    }
    let two_bytes = [("0000".to_string(), "FFFF".to_string())];
    Ok(NewFont {
        font: dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => Object::Name(name.as_bytes().to_vec()),
            "Encoding" => if vertical { "Identity-V" } else { "Identity-H" },
        },
        descendant: Some(new_descendant),
        descriptor: Some(embedded_descriptor(
            document, descriptor, &name, &reduced, true,
        )),
        program: Some(program),
        to_unicode: Some(to_unicode(&two_bytes, lines.into_iter())),
        codes: Some(new_codes),
        ..NewFont::default()
    })
}

/// The glyphs of a CFF font by character number; `None` when character numbers
/// lead to glyphs in another way. `by_character`: the PDF file asks for glyphs
/// by character number, not by glyph number.
fn character_glyphs(
    outlines: &Outlines<'_>,
    by_character: bool,
) -> Result<Option<BTreeMap<u16, u16>>> {
    match outlines {
        Outlines::TrueType(_) => Ok(None),
        Outlines::Cff { font, in_open_type } => {
            let characters = font.characters();
            // For an OpenType font, some viewers take the numbers of the glyphs.
            let is_clear = !in_open_type || characters.iter().all(|(id, glyph)| id == glyph);
            match (by_character, in_open_type) {
                (true, _) if is_clear => Ok(Some(characters)),
                (true, _) => Err(refuse("its tables disagree about a letter")),
                (false, true) => Ok(None),
                (false, false) => Err(refuse("its kind does not fit its program")),
            }
        }
        Outlines::Type1(_) => Err(refuse("its kind does not fit its program")),
    }
}

fn composite_letters(
    document: &Document,
    descendant: &Dictionary,
    codes: &[CodeKey],
    metrics: &FontMetrics,
    vertical: bool,
) -> Result<Vec<CompositeLetter>> {
    let FontWidths::Cid { encoding, .. } = &metrics.widths else {
        return Err(refuse("its metrics cannot be read"));
    };
    let positions = if vertical {
        vertical_metrics(document, descendant)
            .ok_or_else(|| refuse("its vertical metrics cannot be read"))?
    } else {
        VerticalMetrics::default()
    };
    codes
        .iter()
        .map(|code| {
            let cid = match encoding {
                CidCodeMap::IdentityH | CidCodeMap::IdentityV => u16::try_from(code.value).ok(),
                CidCodeMap::Embedded(map) => map.cid_map.get(code).copied(),
            };
            let bytes = &code.value.to_be_bytes()[4 - usize::from(code.len.min(4))..];
            let mut width = None;
            metrics
                .for_each_code(bytes, 0, |code| {
                    width = Some(code.width);
                    Ok(())
                })
                .ok();
            let (Some(cid), Some(width)) = (cid, width) else {
                return Err(refuse("a letter has no width"));
            };
            Ok(CompositeLetter {
                code: *code,
                cid,
                width,
                vertical: positions.of(cid, width),
            })
        })
        .collect()
}

/// `/W2` and `/DW2`.
#[derive(Default)]
struct VerticalMetrics {
    listed: BTreeMap<u16, [f64; 3]>,
    /// The default height of the position, and the default advance.
    default: [f64; 2],
}

impl VerticalMetrics {
    fn of(&self, cid: u16, width: f64) -> [f64; 3] {
        let [position, advance] = self.default;
        self.listed
            .get(&cid)
            .copied()
            .unwrap_or([advance, width / 2.0, position])
    }
}

fn vertical_metrics(document: &Document, descendant: &Dictionary) -> Option<VerticalMetrics> {
    let number = |object: &Object| number_of(document, object);
    let cid = |object: &Object| u16::try_from(follow(document, object).as_i64().ok()?).ok();
    let triple = |values: &[Object]| -> Option<[f64; 3]> {
        Some([
            number(values.first()?)?,
            number(values.get(1)?)?,
            number(values.get(2)?)?,
        ])
    };
    let mut metrics = VerticalMetrics {
        listed: BTreeMap::new(),
        default: [880.0, -1000.0],
    };
    if let Some(default) = array_entry(document, descendant, b"DW2") {
        metrics.default = [number(default.first()?)?, number(default.get(1)?)?];
    }
    let mut rest = array_entry(document, descendant, b"W2").map_or(&[][..], Vec::as_slice);
    while let [first, second, after @ ..] = rest {
        let first = cid(first)?;
        if let Object::Array(values) = follow(document, second) {
            for (cid, values) in (first..=u16::MAX).zip(values.chunks(3)) {
                metrics.listed.insert(cid, triple(values)?);
            }
            rest = after;
        } else {
            let values = triple(after)?;
            for cid in first..=cid(second)? {
                metrics.listed.insert(cid, values);
            }
            rest = &after[3..];
        }
    }
    Some(metrics)
}

/// A composite font that is not embedded. Its codes belong to a public
/// character collection or to the viewer's own font, so they stay.
fn plain_composite_font(
    document: &Document,
    (old, descendant): (&Dictionary, &Dictionary),
    letters: &[CompositeLetter],
    metrics: &FontMetrics,
    texts: &Texts,
    vertical: bool,
) -> Result<NewFont> {
    let encoding = name_entry(document, old, b"Encoding")
        .ok_or_else(|| refuse("it is not embedded and has a code table of its own"))?;
    let glyph_map = entry(document, descendant, b"CIDToGIDMap");
    if glyph_map.is_some_and(|map| map.as_name().is_err()) {
        return Err(refuse("it is not embedded and has a glyph map of its own"));
    }
    let mut new_descendant = Dictionary::new();
    new_descendant.set("Type", "Font");
    for key in [
        b"Subtype".as_slice(),
        b"BaseFont",
        b"CIDSystemInfo",
        b"CIDToGIDMap",
    ] {
        if let Some(value) = entry(document, descendant, key) {
            new_descendant.set(key, direct_copy(document, value, 0));
        }
    }
    let by_cid: BTreeMap<u16, &CompositeLetter> =
        letters.iter().map(|letter| (letter.cid, letter)).collect();
    let per_cid = |values: fn(&CompositeLetter) -> Vec<f64>| -> Vec<Object> {
        by_cid
            .iter()
            .flat_map(|(cid, letter)| {
                let values = values(letter).into_iter().map(number_object).collect();
                [Object::Integer((*cid).into()), Object::Array(values)]
            })
            .collect()
    };
    new_descendant.set("W", per_cid(|letter| vec![letter.width]));
    if vertical {
        new_descendant.set("W2", per_cid(|letter| letter.vertical.to_vec()));
    }
    let base_name = entry(document, old, b"BaseFont").cloned();
    let mut font = dictionary! { "Type" => "Font", "Subtype" => "Type0" };
    font.set("BaseFont", base_name.unwrap_or(Object::Null));
    font.set("Encoding", Object::Name(encoding.to_vec()));
    let to_unicode = old.has(b"ToUnicode").then(|| {
        // The same code ranges as in the encoding.
        let spaces: Vec<(String, String)> = match &metrics.widths {
            FontWidths::Cid {
                encoding: CidCodeMap::Embedded(map),
                ..
            } => map
                .codespaces
                .iter()
                .map(|space| {
                    let digits = usize::from(space.len) * 2;
                    (
                        format!("{:0digits$X}", space.start),
                        format!("{:0digits$X}", space.end),
                    )
                })
                .collect(),
            _ => vec![("0000".to_string(), "FFFF".to_string())],
        };
        let lines = letters.iter().filter_map(|letter| {
            let bytes = letter.code.value.to_be_bytes();
            let code = bytes[4 - usize::from(letter.code.len.min(4))..].to_vec();
            Some((code, texts.get(letter.code)?))
        });
        to_unicode(&spaces, lines)
    });
    Ok(NewFont {
        font,
        descendant: Some(new_descendant),
        descriptor: dict_entry(document, descendant, b"FontDescriptor")
            .map(|descriptor| plain_descriptor(document, descriptor)),
        to_unicode,
        ..NewFont::default()
    })
}

// ---------------------------------------------------------------------------
// Type 3 fonts
// ---------------------------------------------------------------------------

fn type3_font(
    document: &Document,
    (drawn, old): (DrawnFont<'_>, &Dictionary),
    codes: &[CodeKey],
    spaced: bool,
    budget: &mut Budget,
) -> Result<NewFont> {
    let encoding = SimpleEncoding::read(document, old);
    let mut texts = Texts::of_simple(document, old, &encoding, false);
    texts.keep_known(drawn, codes)?;
    let glyphs = dict_entry(document, old, b"CharProcs")
        .ok_or_else(|| refuse("its glyphs cannot be read"))?;
    let matrix = entry(document, old, b"FontMatrix")
        .filter(|matrix| matrix.as_array().is_ok_and(|matrix| matrix.len() == 6))
        .ok_or_else(|| refuse("it has no font matrix"))?;
    let first = entry(document, old, b"FirstChar")
        .and_then(|first| first.as_i64().ok())
        .ok_or_else(|| refuse("its widths cannot be read"))?;
    let old_widths =
        array_entry(document, old, b"Widths").ok_or_else(|| refuse("its widths cannot be read"))?;

    let old_resources = dict_entry(document, old, b"Resources");
    texts.note_blank_space(codes, || {
        let (_, content) = type3_glyph(document, glyphs, &encoding, SPACE)?;
        Ok(painted_box(document, &content, old_resources)?.is_none())
    })?;
    let new_codes = fresh_codes(codes, &BTreeSet::new(), code_32_is_space(&texts, spaced)?)?;
    let mut resources = GlyphResources {
        document,
        old: old_resources,
        names: BTreeMap::new(),
        new: Dictionary::new(),
    };
    let mut new_glyphs = Vec::with_capacity(codes.len());
    let mut widths = BTreeMap::new();
    let mut names = BTreeMap::new();
    let mut lines = Vec::new();
    let mut bounds: Option<[f64; 4]> = None;
    let old_width = |code: u8| {
        usize::try_from(i64::from(code) - first)
            .ok()
            .and_then(|index| number_of(document, old_widths.get(index)?))
            .ok_or_else(|| refuse("a letter has no width"))
    };
    let declared_box = |content: &[u8], resources: Option<&Dictionary>| -> Result<_> {
        let declared = parse_type3_glyph_prefix(content, 0)
            .map_err(|_| refuse("a glyph does not declare its size"))?;
        match declared.bbox {
            Some([x0, y0, x1, y1]) => Ok(Some([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])),
            None => painted_box(document, content, resources),
        }
    };
    // Some programs start every font of a typeface with the box for letters
    // that are missing. Readers take the height of a line from it, so without
    // it the letters of one word could have different heights.
    let has_filler = matches!(encoding.glyph_name(0), Some(b"g0" | b".notdef"))
        && !codes.contains(&code_key(&[0]))
        && !new_codes.values().any(|code| *code == 0);
    if has_filler && let Ok((_, content)) = type3_glyph(document, glyphs, &encoding, 0) {
        budget.spend(content.len())?;
        bounds = declared_box(&content, resources.old)?;
        widths.insert(0, old_width(0)?);
        names.insert(0, glyph_name(0));
        new_glyphs.push((glyph_name(0), resources.renamed(&content)?));
    }
    for code in codes {
        let byte = code.value as u8;
        let new = new_codes[code];
        let (name, content) = type3_glyph(document, glyphs, &encoding, byte)?;
        budget.spend(content.len())?;
        if let Some(own) = declared_box(&content, resources.old)? {
            bounds = Some(bounds.map_or(own, |all| join(all, own)));
        }
        widths.insert(new, old_width(byte)?);
        let text = texts.of_glyph(*code, Some(name))?;
        lines.extend(text.map(|text| (vec![new], text)));
        names.insert(new, glyph_name(new));
        new_glyphs.push((glyph_name(new), resources.renamed(&content)?));
    }
    // A box without a size is not valid; one unit keeps it small.
    let bounds = bounds
        .filter(|bounds| bounds[0] < bounds[2] && bounds[1] < bounds[3])
        .unwrap_or([0.0, 0.0, 1.0, 1.0]);
    let differences: Vec<Object> = names
        .into_iter()
        .flat_map(|(code, name)| {
            [
                Object::Integer(code.into()),
                Object::Name(name.into_bytes()),
            ]
        })
        .collect();
    let mut font = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "FontBBox" => bounds.into_iter().map(number_object).collect::<Vec<_>>(),
        "FontMatrix" => direct_copy(document, matrix, 0),
        "Encoding" => dictionary! { "Type" => "Encoding", "Differences" => differences },
        "Resources" => resources.new,
    };
    set_simple_widths(&mut font, &widths);
    Ok(NewFont {
        font,
        to_unicode: Some(to_unicode(&one_byte_codes(), lines.into_iter())),
        glyphs: new_glyphs,
        codes: Some(as_new_codes(&new_codes)),
        ..NewFont::default()
    })
}

/// The name of a code's glyph, and its content.
fn type3_glyph<'a>(
    document: &Document,
    glyphs: &Dictionary,
    encoding: &'a SimpleEncoding,
    code: u8,
) -> Result<(&'a [u8], Vec<u8>)> {
    let name = encoding.glyph_name(code);
    let glyph = name.and_then(|name| entry(document, glyphs, name)?.as_stream().ok());
    let (Some(name), Some(glyph)) = (name, glyph) else {
        return Err(refuse("a letter has no glyph"));
    };
    let content = decode_bounded(document, glyph, Leftovers::Skip)
        .map_err(|_| refuse("a glyph cannot be decoded"))?;
    Ok((name, content))
}

/// The resources that the kept glyphs of a Type 3 font use, under new names
/// in the order of their use.
struct GlyphResources<'a> {
    document: &'a Document,
    old: Option<&'a Dictionary>,
    names: BTreeMap<(&'static str, Vec<u8>), String>,
    new: Dictionary,
}

impl GlyphResources<'_> {
    fn old_entry(&self, category: &str, name: &[u8]) -> Option<&Object> {
        dict_entry(self.document, self.old?, category.as_bytes())?
            .get(name)
            .ok()
    }

    /// The glyph with the new names in it.
    fn renamed(&mut self, content: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(content.len());
        let mut copied = 0;
        let mut operations = Operations::new(content);
        while let Some(operator) = operations
            .next()
            .map_err(|_| refuse("a glyph is damaged"))?
        {
            let (category, prefix) = match operator {
                b"Do" => ("XObject", "X"),
                b"gs" => ("ExtGState", "G"),
                b"sh" => ("Shading", "S"),
                b"cs" | b"CS" => ("ColorSpace", "C"),
                b"scn" | b"SCN" => ("Pattern", "P"),
                _ => {
                    let foreign = operations.names().any(|name| {
                        ["ColorSpace", "Font", "Properties"]
                            .iter()
                            .any(|category| self.old_entry(category, &name).is_some())
                    });
                    if foreign {
                        return Err(refuse("a glyph uses resources in an unusual way"));
                    }
                    continue;
                }
            };
            let Some(name) = operations.last_name() else {
                continue;
            };
            let Some(resource) = self.old_entry(category, &name).cloned() else {
                let device = matches!(
                    name.as_slice(),
                    b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK" | b"Pattern"
                );
                if category == "ColorSpace" && device {
                    continue;
                }
                return Err(refuse("a glyph uses a resource that is missing"));
            };
            let known = self.names.len();
            let new_name = self
                .names
                .entry((category, name))
                .or_insert_with(|| format!("{prefix}{}", known + 1))
                .clone();
            if self.names.len() > known {
                let mut entries = self
                    .new
                    .remove(category.as_bytes())
                    .and_then(|entries| entries.as_dict().cloned().ok())
                    .unwrap_or_default();
                entries.set(new_name.clone(), resource);
                self.new.set(category, entries);
            }
            if let Some(operand) = operations.operands.last() {
                out.extend_from_slice(&content[copied..operand.start]);
                out.push(b'/');
                out.extend_from_slice(new_name.as_bytes());
                copied = operand.end;
            }
        }
        out.extend_from_slice(&content[copied..]);
        Ok(out)
    }
}

/// The box around what a glyph paints; `None` when it paints nothing. Knows
/// paths and pictures; anything else is refused.
pub(crate) fn painted_box(
    document: &Document,
    content: &[u8],
    resources: Option<&Dictionary>,
) -> Result<Option<[f64; 4]>> {
    let odd = || refuse("a glyph of unknown size is not a plain drawing");
    let mut matrix = Matrix::IDENTITY;
    let mut line_width = 1.0f64;
    let mut saved = Vec::new();
    // With and without what lines reach beyond their points.
    let mut bounds: [Option<[f64; 4]>; 2] = [None; 2];
    let mut has_lines = false;
    let mut operations = Operations::new(content);
    while let Some(operator) = operations.next().map_err(|_| odd())? {
        let mut points: Vec<(f64, f64)> = Vec::new();
        let mut margin = line_width / 2.0;
        match operator {
            b"q" if saved.len() < MAX_CONTENT_DEPTH => saved.push((matrix, line_width)),
            b"Q" => (matrix, line_width) = saved.pop().ok_or_else(odd)?,
            b"cm" => {
                let [a, b, c, d, e, f] = operations.numbers().ok_or_else(odd)?;
                matrix = matrix.concat(Matrix { a, b, c, d, e, f });
            }
            b"w" => [line_width] = operations.numbers().ok_or_else(odd)?,
            b"m" | b"l" => {
                let [x, y] = operations.numbers().ok_or_else(odd)?;
                points.push((x, y));
            }
            b"v" | b"y" => {
                let [x1, y1, x2, y2] = operations.numbers().ok_or_else(odd)?;
                points.extend([(x1, y1), (x2, y2)]);
            }
            b"c" => {
                let [x1, y1, x2, y2, x3, y3] = operations.numbers().ok_or_else(odd)?;
                points.extend([(x1, y1), (x2, y2), (x3, y3)]);
            }
            b"re" => {
                let [x, y, width, height] = operations.numbers().ok_or_else(odd)?;
                points.extend([
                    (x, y),
                    (x + width, y),
                    (x, y + height),
                    (x + width, y + height),
                ]);
            }
            b"ID" => {
                margin = 0.0;
                points.extend([(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]);
            }
            b"Do" => {
                let name = operations.last_name().ok_or_else(odd)?;
                let picture = resources
                    .and_then(|resources| dict_entry(document, resources, b"XObject"))
                    .and_then(|pictures| entry(document, pictures, &name)?.as_stream().ok())
                    .filter(|picture| {
                        name_entry(document, &picture.dict, b"Subtype") == Some(b"Image")
                    });
                picture.ok_or_else(odd)?;
                margin = 0.0;
                points.extend([(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]);
            }
            b"S" | b"s" | b"B" | b"B*" | b"b" | b"b*" => has_lines = true,
            b"sh" | b"scn" | b"SCN" | b"BT" => return Err(odd()),
            _ => {}
        }
        for (x, y) in points {
            for (index, dx, dy) in [
                (0, -margin, -margin),
                (0, margin, margin),
                (0, -margin, margin),
                (0, margin, -margin),
                (1, 0.0, 0.0),
            ] {
                let (x, y) = matrix.point(x + dx, y + dy);
                if !x.is_finite() || !y.is_finite() {
                    return Err(odd());
                }
                let all = &mut bounds[index];
                *all = Some(all.map_or([x, y, x, y], |all| join(all, [x, y, x, y])));
            }
        }
    }
    Ok(bounds[usize::from(!has_lines)])
}

// ---------------------------------------------------------------------------
// Strings and leftovers
// ---------------------------------------------------------------------------

/// Replaces the names of fonts, and every string that uses a font with new
/// codes. All other bytes of the streams stay as they are.
///
/// Lines of fonts with texts around their letters are written again as a whole.
fn give_new_codes(
    document: &mut Document,
    census: &Census,
    new: (
        &NewCodes,
        &BTreeMap<ObjectId, String>,
        &BTreeMap<ObjectId, ToldTexts>,
    ),
) -> Result<(BTreeSet<ObjectId>, BTreeSet<ObjectId>)> {
    let (new_codes, names, told) = new;
    let mut changed = BTreeSet::new();
    let mut joined = BTreeSet::new();
    let widths = RefCell::default();
    for (id, strings) in &census.strings {
        let has_font = |is_wanted: &dyn Fn(&ObjectId) -> bool| {
            let mut fonts = strings.fonts.iter().filter_map(|(_, font)| font.as_ref());
            fonts.any(is_wanted)
        };
        let is_renamed = strings.names.values().any(|font| names.contains_key(font));
        if !is_renamed && !has_font(&|font| new_codes.contains_key(font)) {
            continue;
        }
        let Ok(Object::Stream(stream)) = document.get_object(*id) else {
            continue;
        };
        let content = decode_bounded(document, stream, Leftovers::Skip)
            .map_err(|_| refuse("content that uses it cannot be read"))?;
        let content = if has_font(&|font| told.contains_key(font)) {
            if strings.goes_on || strings.ends_in.is_some() {
                return Err(refuse("its lines are written in an unusual way"));
            }
            let fonts = StreamFonts {
                document,
                census,
                strings,
                new,
                widths: &widths,
            };
            let (content, places) = write_lines(&content, &fonts).map_err(refuse)?;
            let places = places.into_iter().fold(0, Strings::next_place);
            if places != strings.places {
                return Err(refuse("a string changed while it was read"));
            }
            joined.insert(*id);
            content
        } else {
            with_new_codes(&content, strings, (new_codes, names), &census.metrics)?
        };
        if let Ok(Object::Stream(stream)) = document.get_object_mut(*id) {
            stream.set_plain_content(content);
            let _ = stream.compress();
            changed.insert(*id);
        }
    }
    Ok((changed, joined))
}

/// What [`write_lines`] needs to know for one stream.
struct StreamFonts<'a> {
    document: &'a Document,
    census: &'a Census,
    strings: &'a Strings,
    new: (
        &'a NewCodes,
        &'a BTreeMap<ObjectId, String>,
        &'a BTreeMap<ObjectId, ToldTexts>,
    ),
    /// The widths of simple fonts read so far.
    widths: &'a RefCell<HashMap<ObjectId, Option<Rc<FontMetrics>>>>,
}

impl redact_lines::Fonts for StreamFonts<'_> {
    fn font_at(&self, place: usize) -> Option<ObjectId> {
        self.strings.font_at(place)
    }

    fn new_name(&self, name: &[u8]) -> Option<String> {
        let font = self.strings.names.get(name)?;
        self.new.1.get(font).map(|new| renamed(name, new))
    }

    fn letters(
        &self,
        font: ObjectId,
        text: &[u8],
    ) -> std::result::Result<Vec<Letter>, redact_lines::Refusal> {
        const UNKNOWN: redact_lines::Refusal = "the widths of its letters are not known";
        let simple;
        let metrics = match self.census.metrics.get(&font) {
            Some(metrics) => metrics,
            None => {
                let mut widths = self.widths.borrow_mut();
                let known = widths.entry(font).or_insert_with(|| {
                    let metrics = parse_font(self.document, &Object::Reference(font), 0);
                    metrics.ok().map(Rc::new)
                });
                simple = known.clone().ok_or(UNKNOWN)?;
                &simple
            }
        };
        if metrics.writing_mode() == WritingMode::Vertical {
            return Err("its lines run downwards");
        }
        let codes = self.new.0.get(&font);
        let mut letters = Vec::with_capacity(text.len());
        let mut is_known = true;
        let read = metrics.for_each_code(text, 0, |code| {
            let old = &text[code.start..code.end];
            let key = code_key(old);
            let new = codes.map_or(Some(old), |codes| Some(codes.get(&key)?.as_slice()));
            is_known &= new.is_some();
            letters.push(Letter {
                code: key,
                bytes: new.unwrap_or_default().to_vec(),
                width: code.width,
                is_space: code.is_space,
            });
            Ok(())
        });
        match read.is_ok() && is_known {
            true => Ok(letters),
            false => Err(UNKNOWN),
        }
    }

    fn told(&self, font: ObjectId) -> Option<&ToldTexts> {
        self.new.2.get(&font)
    }

    fn marked_text(&self, name: &[u8]) -> Option<&[u8]> {
        self.strings.marks.get(name).map(Vec::as_slice)
    }
}

/// The texts of the drawn codes of a font before and after.
fn told_texts(document: &Document, census: &Census, font: ObjectId, new: &NewFont) -> ToldTexts {
    let old = document.get_dictionary(font).ok();
    let old = Texts::new(old.map_or_else(BTreeMap::new, |old| lenient_to_unicode(document, old)));
    let codes = census.code_order.get(&font).into_iter().flatten();
    ToldTexts {
        old: codes
            .filter_map(|code| Some((*code, old.get(*code)?.to_string())))
            .collect(),
        new: new.texts.clone(),
    }
}

fn with_new_codes(
    content: &[u8],
    strings: &Strings,
    (new_codes, names): (&NewCodes, &BTreeMap<ObjectId, String>),
    metrics: &BTreeMap<ObjectId, FontMetrics>,
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(content.len());
    let mut copied = 0;
    let mut places = 0;
    let mut operations = Operations::new(content);
    let mut is_done = false;
    while !is_done {
        let operator = operations
            .next()
            .map_err(|_| refuse("content that uses it cannot be read"))?;
        is_done = operator.is_none();
        let use_of_operands = match operator {
            Some(b"Tf") => Some(Unfinished::Selection),
            Some(operator) => is_show(operator).then_some(Unfinished::Show),
            None => strings.ends_in,
        };
        if use_of_operands == Some(Unfinished::Selection)
            && let Some(operand) = operations
                .operands
                .iter()
                .find(|operand| operand.kind == OperandKind::Name)
            && let old = operations.name(operand)
            && let Some(name) = strings
                .names
                .get(&old)
                .and_then(|font| Some(renamed(&old, names.get(font)?)))
        {
            out.extend_from_slice(&content[copied..operand.start]);
            out.push(b'/');
            out.extend_from_slice(name.as_bytes());
            copied = operand.end;
        }
        if use_of_operands != Some(Unfinished::Show) {
            continue;
        }
        for text in operations.texts() {
            places = Strings::next_place(places, text.start);
            let font = strings.font_at(text.start);
            let Some((font, codes)) = font.and_then(|font| Some((font, new_codes.get(&font)?)))
            else {
                continue;
            };
            let old = string_bytes(&content[text.start..text.end]);
            let mut new = Vec::with_capacity(old.len());
            let mut add = |code: &[u8]| {
                let code = codes
                    .get(&code_key(code))
                    .ok_or_else(|| refuse("a string changed while it was read"))?;
                new.extend_from_slice(code);
                Ok(())
            };
            match metrics.get(&font) {
                Some(metrics) => {
                    metrics.for_each_code(&old, 0, |code| add(&old[code.start..code.end]))?;
                }
                None => old.chunks(1).try_for_each(&mut add)?,
            }
            out.extend_from_slice(&content[copied..text.start]);
            out.push(b'<');
            out.extend(new.iter().flat_map(|byte| {
                let digit = |value: u8| b"0123456789ABCDEF"[usize::from(value)];
                [digit(byte >> 4), digit(byte & 15)]
            }));
            out.push(b'>');
            copied = text.end;
        }
    }
    if places != strings.places {
        return Err(refuse("a string changed while it was read"));
    }
    out.extend_from_slice(&content[copied..]);
    Ok(out)
}

/// Form fields draw new text with the fonts of the form's default resources.
/// Those have to be whole fonts, so each one that changed becomes a font that is
/// not embedded and lists no letters.
fn replace_form_field_fonts(document: &mut Document, changed: &BTreeSet<ObjectId>) {
    let is_changed = |font: &Object| font_id(font).is_some_and(|font| changed.contains(&font));
    let Some(form) = document
        .catalog()
        .ok()
        .and_then(|catalog| dict_entry(document, catalog, b"AcroForm"))
    else {
        return;
    };
    let Some(resources) = dict_entry(document, form, b"DR") else {
        return;
    };
    let Some(fonts) = dict_entry(document, resources, b"Font") else {
        return;
    };
    if !fonts.iter().any(|(_, font)| is_changed(font)) {
        return;
    }
    let plain: Vec<(Vec<u8>, Object)> = fonts
        .iter()
        .filter(|(_, font)| is_changed(font))
        .map(|(name, font)| {
            let font = follow(document, font).as_dict().ok();
            let plain = font.and_then(|font| field_font(document, font));
            (name.clone(), plain.unwrap_or_else(plain_font))
        })
        .collect();
    let mut fonts = fonts.clone();
    let (mut form, mut resources) = (form.clone(), resources.clone());
    for (name, font) in plain {
        fonts.set(name, document.add_object(font));
    }
    // The page may use the same dictionaries, so the form gets its own.
    resources.set("Font", fonts);
    form.set("DR", resources);
    if let Ok(catalog) = document.catalog_mut() {
        catalog.set("AcroForm", form);
    }
}

/// The font by its name and public encoding, when it is one that a viewer has
/// to find itself anyway.
fn field_font(document: &Document, old: &Dictionary) -> Option<Object> {
    let kind = name_entry(document, old, b"Subtype")
        .filter(|kind| matches!(*kind, b"Type1" | b"TrueType"))?;
    if is_embedded(document, old) {
        return None;
    }
    let mut font = dictionary! {
        "Type" => "Font",
        "Subtype" => Object::Name(kind.to_vec()),
        "BaseFont" => Object::Name(plain_name(name_entry(document, old, b"BaseFont")?).into_bytes()),
    };
    let encoding = SimpleEncoding::read(document, old);
    if encoding.present {
        let base = encoding.base.unwrap_or_else(|| b"WinAnsiEncoding".to_vec());
        font.set("Encoding", Object::Name(base));
    }
    Some(font.into())
}

/// Empties forms, patterns and pages that the census of drawn content did not
/// reach.
fn empty_undrawn_content(document: &mut Document, census: &Census) {
    let pages: BTreeSet<ObjectId> = document.get_pages().into_values().collect();
    let undrawn: Vec<ObjectId> = document
        .objects
        .iter()
        .filter(|(id, object)| match object {
            Object::Stream(stream) => {
                holds_content(document, &stream.dict)
                    && !census.strings.contains_key(id)
                    && !census.unreadable.streams.contains(id)
            }
            Object::Dictionary(dict) => is_page(dict) && !pages.contains(id),
            _ => false,
        })
        .map(|(id, _)| *id)
        .collect();
    for id in undrawn {
        match document.objects.get_mut(&id) {
            Some(Object::Stream(stream)) => {
                stream.set_plain_content(Vec::new());
                stream.dict.set("Resources", Dictionary::new());
            }
            Some(Object::Dictionary(page)) => {
                for key in [b"Contents".as_slice(), b"Resources", b"Annots"] {
                    page.remove(key);
                }
            }
            _ => {}
        }
    }
}
