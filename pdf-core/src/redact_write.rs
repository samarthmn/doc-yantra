//! Writes page content from the list that `redact_ir` reads.
//!
//! The writer sees only the list. It writes a layer, clip or setting when an
//! item needs it and not before, so nothing in the output stands for content
//! that is not there. Its operators are few:
//!
//! - text is `BT`, `Tf`, and for each piece of a line one `Tm` with one `TJ`;
//!   rise and horizontal scaling are part of `Tm`, spacing is part of `TJ`;
//! - Hebrew and Arabic stay apart from what marked content parted them from:
//!   viewers turn each piece of such text round as a whole, so what is joined
//!   would be read in another order. A new piece starts with another font, and
//!   that can be the same one by another name;
//! - paths and clips are written in the coordinates of the page or form. `cm`
//!   appears only right before a picture, form or shading, and without an
//!   offset before a line that is thicker in one direction;
//! - settings go into `q`..`Q` together with what they apply to;
//! - a replacement text stands inside the clips and settings of its letters, so
//!   that nothing comes between the letters of a word. Where it stands for
//!   things under different ones, it is around them.
//!
//! The black shapes of a redaction close the page, in a `q`..`Q` of their own.
//! Resources are named in the order the output uses them.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::error::Result;
use crate::redact_bars::Shape;
use crate::redact_ir::{
    COLOR_SPACE, Colour, ContentList, Context, FONT, FormItem, Glyph, GraphicsScope, ImageItem,
    ImageSource, Item, Keys, MarkedScope, PATTERN, PaintState, PathItem, Point, Resource,
    ResourceKey, SETTINGS, SHADING, SHAPE_DECIMALS, Segment, Settings, ShadingItem, TextRun,
    XOBJECT, dictionary_of, digits, fills_text, inverse, keys, object_size, round, strokes_text,
};
use crate::redact_pure::{
    ClipRule, MAX_DECODED_CONTENT_BYTES, Matrix, deref, encode_operations, number_array,
    unsupported,
};

/// Text is placed on this many decimals of a point, on the page.
const TEXT_DECIMALS: i32 = 2;
/// Digits of the numbers that scale and turn.
const LINEAR_DIGITS: i32 = 6;
/// A gap wider than this many times the font size starts a new piece of text.
const WIDEST_GAP: f64 = 1.0;

/// Entries of a form that say how it is drawn. The rest is left out.
const FORM_ENTRIES: [&[u8]; 7] = [
    b"Type",
    b"Subtype",
    b"FormType",
    b"BBox",
    b"Matrix",
    b"Group",
    b"OC",
];

/// Most bytes of the copies of soft masks in one document, and what a copy and
/// each of its entries count for beside the content.
const MAX_MASK_BYTES: usize = 64 * 1024 * 1024;
const MASK_COPY_BYTES: usize = 4096;
const MASK_ENTRY_BYTES: usize = 64;

/// Replaces the content and resources of a page with what the list draws, and
/// draws `black` over it.
pub(crate) fn write_page(
    document: &mut Document,
    page_id: ObjectId,
    page_index: u32,
    content: &ContentList,
    black: &[Shape],
    masks: &mut Masks,
) -> Result<()> {
    masks.placed.clear();
    let mut forms = Forms {
        document,
        page_index,
        written: BTreeMap::new(),
        masks,
        bytes_left: MAX_DECODED_CONTENT_BYTES,
    };
    let mut written = Writer::new(&mut forms, content, PaintState::default(), 0).write(content)?;
    push_black(&mut written.bytes, black);
    let mut stream = Stream::new(Dictionary::new(), written.bytes);
    let _ = stream.compress();
    let stream_id = document.add_object(stream);
    let page = document.get_dictionary_mut(page_id).map_err(|error| {
        unsupported(
            page_index,
            format!("page content cannot be replaced: {error}"),
        )
    })?;
    page.set("Contents", Object::Reference(stream_id));
    page.set("Resources", Object::Dictionary(written.resources));
    Ok(())
}

fn push_black(out: &mut Vec<u8>, shapes: &[Shape]) {
    if shapes.is_empty() {
        return;
    }
    let mut push = |values: &[f64], operator: &str| {
        for value in values {
            push_number(out, *value, TEXT_DECIMALS);
            out.push(b' ');
        }
        out.extend_from_slice(operator.as_bytes());
        out.push(b'\n');
    };
    push(&[], "q");
    push(&[0.0, 0.0, 0.0], "rg");
    for shape in shapes {
        if let Some([left, bottom, right, top]) = shape.upright() {
            push(&[left, bottom, right - left, top - bottom], "re");
        } else {
            let [first, rest @ ..] = shape.corners();
            push(&[first.0, first.1], "m");
            for (x, y) in rest {
                push(&[x, y], "l");
            }
            push(&[], "h");
        }
        push(&[], "f");
    }
    push(&[], "Q");
}

/// Takes the shapes off the end of the content of a written page. Says whether
/// all are there, black and not covered by a clip, layer or setting.
pub(crate) fn take_black(content: &mut ContentList, shapes: &[Shape]) -> bool {
    let Some(start) = content.items.len().checked_sub(shapes.len()) else {
        return false;
    };
    content
        .items
        .drain(start..)
        .zip(shapes)
        .all(|(item, shape)| matches!(item, Item::Path(path) if is_black(&path, shape)))
}

fn is_black(path: &PathItem, shape: &Shape) -> bool {
    let near = |a: Point, b: Point| (a.0 - b.0).abs() < 0.002 && (a.1 - b.1).abs() < 0.002;
    let corners = shape.corners();
    let same_place = match path.shape.as_slice() {
        [Segment::Rect(corner, width, height)] => {
            shape.upright().is_some_and(|[left, bottom, right, top]| {
                near(*corner, (left, bottom))
                    && near((corner.0 + width, corner.1 + height), (right, top))
            })
        }
        [
            Segment::Move(a),
            Segment::Line(b),
            Segment::Line(c),
            Segment::Line(d),
            Segment::Close,
        ] => [*a, *b, *c, *d]
            .into_iter()
            .zip(corners)
            .all(|(a, b)| near(a, b)),
        _ => false,
    };
    same_place
        && path.operator == "f"
        && path.context.marked.is_empty()
        && path.context.scopes.is_empty()
        && *path.context.state.fill
            == Colour::Device {
                operator: "rg",
                values: vec![0.0; 3],
            }
}

/// A written form: its new box, its resources and its object.
type FormCopy = (Option<[f64; 4]>, Dictionary, ObjectId);

/// Copies of soft masks for the places where they are used.
pub(crate) struct Masks {
    /// Settings whose soft mask was placed anew on this page, with what they were.
    placed: Vec<(Rc<Settings>, ObjectId)>,
    /// How many bytes the copies in the document may still have.
    bytes_left: usize,
}

impl Default for Masks {
    fn default() -> Self {
        Self {
            placed: Vec::new(),
            bytes_left: MAX_MASK_BYTES,
        }
    }
}

/// The document that written forms are added to.
struct Forms<'d> {
    document: &'d mut Document,
    page_index: u32,
    /// Forms written before, by original and content, with their resources: a
    /// form that is drawn twice is written once.
    written: BTreeMap<(ObjectId, Vec<u8>), Vec<FormCopy>>,
    masks: &'d mut Masks,
    /// How much may still be written for the page and its forms. Few source
    /// operators can ask for many: each change of layer repeats every clip.
    bytes_left: usize,
}

impl Forms<'_> {
    /// A soft mask is placed in the coordinates that apply where it is chosen. A
    /// written page has only its own there, so the mask gets the others in its
    /// matrix. `None` for settings that can stay as they are.
    fn with_placed_mask(&mut self, settings: &Rc<Settings>) -> Result<Option<ObjectId>> {
        let Some(mask) = &settings.mask else {
            return Ok(None);
        };
        if mask.place == Matrix::IDENTITY {
            return Ok(None);
        }
        let mut known = self.masks.placed.iter();
        if let Some((_, id)) = known.find(|(known, _)| known == settings) {
            return Ok(Some(*id));
        }
        let refuse = || unsupported(self.page_index, "a soft mask cannot be placed");
        let document = &*self.document;
        let form = document.get_object(mask.form).and_then(Object::as_stream);
        let form = form.map_err(|_| refuse())?;
        let dict = dictionary_of(document, settings.resource.object()).ok_or_else(refuse)?;
        let entries = dict.iter().chain(form.dict.iter());
        let size = entries
            .map(|(_, value)| MASK_ENTRY_BYTES * object_size(value))
            .fold(form.content.len() + MASK_COPY_BYTES, usize::saturating_add);
        self.masks.bytes_left = self.masks.bytes_left.checked_sub(size).ok_or_else(|| {
            unsupported(self.page_index, "soft masks are used in too many places")
        })?;
        let (mut form, mut dict) = (form.clone(), dict.clone());
        let place = match form.dict.get(b"Matrix") {
            Ok(matrix) => {
                let matrix = deref(document, matrix)?.as_array().map_err(|_| refuse())?;
                let [a, b, c, d, e, f] =
                    number_array(document, matrix, self.page_index, "Form XObject /Matrix")?;
                mask.place.concat(Matrix { a, b, c, d, e, f })
            }
            Err(_) => mask.place,
        };
        let Matrix { a, b, c, d, e, f } = place;
        form.dict
            .set("Matrix", [a, b, c, d, e, f].map(Object::from).to_vec());
        let mut entry = dict
            .get(b"SMask")
            .ok()
            .and_then(|entry| dictionary_of(document, entry))
            .ok_or_else(refuse)?
            .clone();
        entry.set("G", self.document.add_object(form));
        dict.set("SMask", entry);
        let id = self.document.add_object(dict);
        self.masks.placed.push((Rc::clone(settings), id));
        Ok(Some(id))
    }

    fn add(
        &mut self,
        original: ObjectId,
        bbox: Option<[f64; 4]>,
        written: Written,
    ) -> Result<ObjectId> {
        let copies = self
            .written
            .entry((original, written.bytes.clone()))
            .or_default();
        if let Some((.., id)) = copies
            .iter()
            .find(|(other, resources, _)| *other == bbox && *resources == written.resources)
        {
            return Ok(*id);
        }
        let source = self
            .document
            .get_object(original)
            .and_then(Object::as_stream)
            .map_err(|_| unsupported(self.page_index, "Form XObject is not a stream"))?;
        let mut dict = Dictionary::new();
        for key in FORM_ENTRIES {
            if let Ok(value) = source.dict.get(key) {
                dict.set(key, value.clone());
            }
        }
        if let Some(bbox) = bbox {
            dict.set("BBox", bbox.map(Object::from).to_vec());
        }
        dict.set("Resources", Object::Dictionary(written.resources.clone()));
        let mut stream = Stream::new(dict, written.bytes);
        let _ = stream.compress();
        let id = self.document.add_object(stream);
        copies.push((bbox, written.resources, id));
        Ok(id)
    }
}

/// The written content of a page or form.
struct Written {
    bytes: Vec<u8>,
    resources: Dictionary,
    /// What it takes from the state it is drawn in.
    reads: Keys,
}

/// The resources that the output names, in order of first use.
#[derive(Default)]
struct Names {
    names: BTreeMap<(&'static [u8], ResourceKey), String>,
    /// Second names of fonts.
    other_names: BTreeMap<ResourceKey, String>,
    resources: Dictionary,
}

impl Names {
    fn of(&mut self, resource: &Resource) -> String {
        self.name(resource.category(), resource.key(), resource.object())
    }

    /// One of the two names of a font.
    fn of_font(&mut self, font: &Resource, other: bool) -> String {
        if !other {
            return self.of(font);
        }
        if let Some(name) = self.other_names.get(font.key()) {
            return name.clone();
        }
        let name = second_name(&self.of(font));
        self.set(FONT, name.as_bytes(), font.object().clone());
        self.other_names.insert(font.key().clone(), name.clone());
        name
    }

    fn name(&mut self, category: &'static [u8], key: &ResourceKey, object: &Object) -> String {
        if let Some(name) = self.names.get(&(category, key.clone())) {
            return name.clone();
        }
        let prefix = match category {
            FONT => 'F',
            XOBJECT => 'X',
            SETTINGS => 'G',
            SHADING => 'S',
            COLOR_SPACE => 'C',
            PATTERN => 'T',
            _ => 'P',
        };
        let count = self
            .resources
            .get(category)
            .and_then(Object::as_dict)
            .map_or(0, Dictionary::len);
        let name = format!("{prefix}{}", count + 1);
        self.set(category, name.as_bytes(), object.clone());
        self.names.insert((category, key.clone()), name.clone());
        name
    }

    fn set(&mut self, category: &[u8], name: &[u8], object: Object) {
        if !self.resources.has(category) {
            self.resources.set(category, Dictionary::new());
        }
        if let Ok(entries) = self
            .resources
            .get_mut(category)
            .and_then(Object::as_dict_mut)
        {
            entries.set(name, object);
        }
    }
}

/// The settings that the output has made so far.
#[derive(Clone)]
struct Made {
    state: PaintState,
    /// Settings that still are those of the place a form is drawn in.
    inherited: Keys,
    /// The font and its size, and whether it is used by its other name.
    font: Option<(Resource, f64, bool)>,
}

enum LevelScope {
    Marked(MarkedScope),
    Graphics(GraphicsScope),
}

/// A layer, text, clip or setting that an item needs.
#[derive(Clone, Copy)]
enum Wanted<'c> {
    /// Around the clips and settings.
    Outer(&'c MarkedScope),
    Graphics(&'c GraphicsScope),
    Inner(&'c MarkedScope),
}

/// Whether an item shows what is set for filling and for stroking.
fn paints(item: &Item) -> (bool, bool) {
    match item {
        Item::Glyph(glyph) => {
            let run = &glyph.run;
            let mode = run.context.state.text_mode;
            match run.font.procedures_read {
                // Glyph procedures draw with whatever applies.
                Some(_) => (true, true),
                None => (fills_text(mode), strokes_text(mode)),
            }
        }
        Item::Path(path) => (path.fills(), path.strokes()),
        Item::Image(_) | Item::Shading(_) => (true, false),
        Item::Form(_) | Item::TextClip(..) => (true, true),
    }
}

/// The clips and settings that show in something that is filled or stroked.
fn graphics_of(
    context: &Context,
    (filled, stroked): (bool, bool),
) -> impl Iterator<Item = &GraphicsScope> {
    context.scopes.iter().filter(move |scope| {
        !matches!(scope, GraphicsScope::Settings(settings) if !settings.matters(filled, stroked))
    })
}

/// The replacement texts, by address, whose items all are under the same layers,
/// clips and settings.
fn inner_texts(content: &ContentList) -> BTreeSet<usize> {
    let layers = |context: &'_ Context| -> Vec<Resource> {
        let layers = context.marked.iter().filter_map(|scope| match scope {
            MarkedScope::Layer(layer) => Some(layer.clone()),
            MarkedScope::ActualText(_) => None,
        });
        layers.collect()
    };
    let mut first: BTreeMap<usize, (&Context, (bool, bool), bool)> = BTreeMap::new();
    let mut last = None;
    for item in &content.items {
        let context = item.context();
        let paints = paints(item);
        let key = (
            Rc::as_ptr(&context.marked),
            Rc::as_ptr(&context.scopes),
            paints,
        );
        if context.marked.is_empty() || last.replace(key) == Some(key) {
            continue;
        }
        for scope in context.marked.iter() {
            let MarkedScope::ActualText(text) = scope else {
                continue;
            };
            let (start, started, same) = first
                .entry(address(text))
                .or_insert((context, paints, true));
            *same = *same
                && graphics_of(start, *started).eq(graphics_of(context, paints))
                && (Rc::ptr_eq(&start.marked, &context.marked) || layers(start) == layers(context));
        }
    }
    let same = first.into_iter().filter(|(_, (.., same))| *same);
    same.map(|(text, _)| text).collect()
}

/// The other name of the font that a written page calls `name`.
pub(crate) fn second_name(name: &str) -> String {
    format!("{name}b")
}

/// Whether `name` is such a name.
pub(crate) fn is_second_name(name: &[u8]) -> bool {
    matches!(name, [b'F', digits @ .., b'b']
        if !digits.is_empty() && digits.iter().all(u8::is_ascii_digit))
}

/// Whether a letter belongs to a script that is written from right to left.
pub(crate) fn runs_leftward(letter: char) -> bool {
    matches!(letter,
        '\u{590}'..='\u{8FF}'
        | '\u{FB1D}'..='\u{FDFF}'
        | '\u{FE70}'..='\u{FEFE}'
        | '\u{10800}'..='\u{10FFF}'
        | '\u{1E800}'..='\u{1EFFF}')
}

/// Viewers take a piece of text for one that runs from right to left when this
/// share of its characters does.
const LEFTWARD: f64 = 0.3;

/// Puts the pieces of a text from right to left in the order in which they are
/// read. Such a text is often drawn from left to right as a whole. Viewers turn it
/// round, but where letters went out of its middle they turn each piece by itself.
pub(crate) fn order_leftward_pieces(document: &Document, content: &mut ContentList) {
    let items = &mut content.items;
    let mut start = 0;
    while start < items.len() {
        if let Item::Form(form) = &mut items[start]
            && form.rewrite
            && let Ok(content) = &mut form.content
        {
            order_leftward_pieces(document, content);
        }
        let mut end = start + 1;
        if let Item::Glyph(first) = &items[start] {
            let chunk = first.run.chunk;
            while matches!(items.get(end), Some(Item::Glyph(glyph)) if glyph.run.chunk == chunk) {
                end += 1;
            }
            order_pieces(document, &mut items[start..end]);
        }
        start = end;
    }
}

/// The same for the letters of one text.
fn order_pieces(document: &Document, items: &mut [Item]) {
    let glyph = |item: &Item| match item {
        Item::Glyph(glyph) => Some((glyph.piece, glyph.start, glyph.run.line.along)),
        _ => None,
    };
    let mut ends = Vec::new();
    let mut last: Option<(u32, f64)> = None;
    for (index, item) in items.iter().enumerate() {
        let Some((piece, (x, y), along)) = glyph(item) else {
            return;
        };
        let place = x * along.0 + y * along.1;
        match last {
            Some((known, _)) if known == piece => {}
            // Not one that is drawn in the order of reading already.
            Some((_, before)) if place <= before => return,
            Some(_) => {
                ends.push(index);
                last = Some((piece, place));
            }
            None => last = Some((piece, place)),
        }
    }
    if ends.is_empty() {
        return;
    }
    let (mut all, mut leftward) = (0u32, 0u32);
    for item in items.iter() {
        if let Item::Glyph(glyph) = item {
            for letter in glyph.text(document).unwrap_or_default().chars() {
                all += 1;
                leftward += u32::from(runs_leftward(letter));
            }
        }
    }
    if f64::from(leftward) < LEFTWARD * f64::from(all) || leftward == 0 {
        return;
    }
    // All of it backwards, and then each piece.
    let count = items.len();
    items.reverse();
    let mut start = 0;
    for end in ends.iter().rev().map(|end| count - end).chain([count]) {
        items[start..end].reverse();
        start = end;
    }
}

/// The [`TextRun::chunk`]s with such letters.
fn leftward_chunks(document: &Document, content: &ContentList) -> BTreeSet<u32> {
    let glyphs = content.items.iter().flat_map(|item| match item {
        Item::Glyph(glyph) => std::slice::from_ref(glyph),
        Item::TextClip(_, letters) => letters.as_slice(),
        _ => &[],
    });
    glyphs
        .filter(|glyph| {
            let text = glyph.text(document);
            text.is_some_and(|text| text.chars().any(runs_leftward))
        })
        .map(|glyph| glyph.run.chunk)
        .collect()
}

fn address<T>(rc: &Rc<T>) -> usize {
    Rc::as_ptr(rc) as usize
}

/// A layer, clip or setting that is open in the output.
struct Level {
    scope: LevelScope,
    /// What `Q` goes back to; marked content changes no settings.
    before: Option<Made>,
}

/// One piece of a line: a `Tm` and the `TJ` being collected.
struct Piece {
    run: Rc<TextRun>,
    /// The [`Glyph::piece`] of its glyphs.
    number: u32,
    linear: [f64; 4],
    inverse: Option<[f64; 4]>,
    origin: Point,
    /// How far the pen of a viewer has moved along the line, in text space.
    along: f64,
    array: Vec<u8>,
    string: Vec<u8>,
    long_codes: bool,
}

impl Piece {
    /// The `TJ` number that takes the pen to `glyph`, zero for none; `None`
    /// when the glyph does not continue this piece.
    fn step_to(&self, glyph: &Glyph, tolerance: f64) -> Option<f64> {
        let run = &glyph.run;
        if glyph.piece != self.number {
            return None;
        }
        if !Rc::ptr_eq(run, &self.run)
            && (run.vertical != self.run.vertical || rounded_linear(run.linear) != self.linear)
        {
            return None;
        }
        let [ia, ib, ic, id] = self.inverse?;
        let (x, y) = (glyph.pen.0 - self.origin.0, glyph.pen.1 - self.origin.1);
        let (x, y) = (ia * x + ic * y, ib * x + id * y);
        let [a, b, c, d] = self.linear;
        let (across_line, x_length, y_length) = (run.vertical, a.hypot(b), c.hypot(d));
        let (along, length, across) = if across_line {
            (y, y_length, x * x_length)
        } else {
            (x, x_length, y * y_length)
        };
        let gap = along - self.along;
        if across.abs() > tolerance || gap.abs() > WIDEST_GAP * run.size.abs() {
            return None;
        }
        // The number as it will be read again, so that writing a written page
        // comes to the same answer.
        let step = round(-gap * 1000.0 / run.size, 1);
        let moved = step / 1000.0 * run.size * length;
        Some(if moved.abs() <= tolerance { 0.0 } else { step })
    }

    fn end_string(&mut self) {
        if !self.string.is_empty() {
            push_string(&mut self.array, &self.string, self.long_codes);
            self.string.clear();
            self.long_codes = false;
        }
    }
}

struct Writer<'f, 'd> {
    forms: &'f mut Forms<'d>,
    page_index: u32,
    out: Vec<u8>,
    names: Names,
    /// The replacement texts that are written inside clips and settings.
    inner_texts: BTreeSet<usize>,
    /// The chunks that hold letters which run from right to left.
    leftward: BTreeSet<u32>,
    /// The string and piece of the last letter.
    last: Option<(Rc<TextRun>, u32)>,
    levels: Vec<Level>,
    made: Made,
    /// Inherited settings that something drawn here uses.
    reads: Keys,
    in_text: bool,
    piece: Option<Piece>,
    text_decimals: i32,
    shape_decimals: i32,
}

impl<'f, 'd> Writer<'f, 'd> {
    fn new(
        forms: &'f mut Forms<'d>,
        content: &ContentList,
        state: PaintState,
        inherited: Keys,
    ) -> Self {
        let leftward = leftward_chunks(forms.document, content);
        Self {
            page_index: forms.page_index,
            forms,
            out: Vec::new(),
            names: Names::default(),
            inner_texts: inner_texts(content),
            leftward,
            last: None,
            levels: Vec::new(),
            made: Made {
                state,
                inherited,
                font: None,
            },
            reads: 0,
            in_text: false,
            piece: None,
            text_decimals: TEXT_DECIMALS + content.more_decimals(),
            shape_decimals: SHAPE_DECIMALS + content.more_decimals(),
        }
    }

    fn write(mut self, content: &ContentList) -> Result<Written> {
        for item in &content.items {
            if !matches!(item, Item::Form(_)) {
                self.enter(item.context(), paints(item))?;
            }
            match item {
                Item::Glyph(glyph) => self.draw_glyph(glyph),
                Item::Path(path) => self.path(path)?,
                Item::Image(image) => self.image(image)?,
                Item::Shading(shading) => self.shading(shading)?,
                Item::Form(form) => self.form(form)?,
                Item::TextClip(_, letters) => self.text_clip(letters),
            }
            self.check_size()?;
        }
        self.end_text();
        self.close_levels(0);
        for (name, space) in &content.default_spaces {
            self.names.set(COLOR_SPACE, name, space.clone());
        }
        self.forms.bytes_left -= self.out.len().min(self.forms.bytes_left);
        Ok(Written {
            bytes: self.out,
            resources: self.names.resources,
            reads: self.reads,
        })
    }

    fn check_size(&self) -> Result<()> {
        if self.out.len() > self.forms.bytes_left {
            return Err(unsupported(
                self.page_index,
                "the page is too large to write",
            ));
        }
        Ok(())
    }

    /// Writes one operator with its operands before it.
    fn operator(&mut self, operator: &str) {
        self.out.extend_from_slice(operator.as_bytes());
        self.out.push(b'\n');
    }

    fn number(&mut self, value: f64, decimals: i32) {
        push_number(&mut self.out, value, decimals);
        self.out.push(b' ');
    }

    fn named(&mut self, name: &str) {
        self.out.push(b'/');
        self.out.extend_from_slice(name.as_bytes());
        self.out.push(b' ');
    }

    fn point(&mut self, (x, y): Point, decimals: i32) {
        self.number(x, decimals);
        self.number(y, decimals);
    }

    // -- Levels -------------------------------------------------------------

    /// Opens and closes layers, clips and settings until those of `context`
    /// apply, leaving out settings that do not show in what is drawn.
    fn enter(&mut self, context: &Context, paints: (bool, bool)) -> Result<()> {
        let inner_texts = &self.inner_texts;
        let is_inner = |scope: &&MarkedScope| {
            matches!(scope, MarkedScope::ActualText(text)
                if inner_texts.contains(&address(text)))
        };
        let outer = context.marked.iter().filter(|scope| !is_inner(scope));
        let inner = context.marked.iter().filter(is_inner);
        let mut wanted = outer
            .map(Wanted::Outer)
            .chain(graphics_of(context, paints).map(Wanted::Graphics))
            .chain(inner.map(Wanted::Inner))
            .peekable();
        let mut kept = 0;
        for level in &mut self.levels {
            let fits = match (&mut level.scope, wanted.peek()) {
                (LevelScope::Marked(open), Some(Wanted::Outer(scope) | Wanted::Inner(scope))) => {
                    *scope == open
                }
                (LevelScope::Graphics(open), Some(Wanted::Graphics(scope))) if *scope == open => {
                    // Taking the item's own copy makes the next comparison a
                    // cheap one.
                    *open = (*scope).clone();
                    true
                }
                (LevelScope::Graphics(GraphicsScope::Settings(open)), next)
                    if !matches!(next, Some(Wanted::Outer(_)))
                        && !open.matters(paints.0, paints.1) =>
                {
                    kept += 1;
                    continue;
                }
                _ => false,
            };
            if !fits {
                break;
            }
            wanted.next();
            kept += 1;
        }
        let missing: Vec<Wanted<'_>> = wanted.collect();
        if kept < self.levels.len() || !missing.is_empty() {
            self.end_text();
            self.close_levels(kept);
        }
        for scope in missing {
            match scope {
                Wanted::Outer(scope) | Wanted::Inner(scope) => self.open_marked(scope),
                Wanted::Graphics(scope) => self.open_scope(scope)?,
            }
            self.check_size()?;
        }
        Ok(())
    }

    fn close_levels(&mut self, kept: usize) {
        while self.levels.len() > kept {
            match self.levels.pop().and_then(|level| level.before) {
                Some(before) => {
                    self.made = before;
                    self.operator("Q");
                }
                None => self.operator("EMC"),
            }
        }
    }

    fn open_marked(&mut self, scope: &MarkedScope) {
        match scope {
            MarkedScope::Layer(resource) => {
                let name = self.names.of(resource);
                self.named("OC");
                self.named(&name);
            }
            MarkedScope::ActualText(text) => {
                self.out.extend_from_slice(b"/Span <</ActualText ");
                push_string(&mut self.out, text, true);
                self.out.extend_from_slice(b">> ");
            }
        }
        self.operator("BDC");
        self.levels.push(Level {
            scope: LevelScope::Marked(scope.clone()),
            before: None,
        });
    }

    fn open_scope(&mut self, scope: &GraphicsScope) -> Result<()> {
        if matches!(scope, GraphicsScope::TextClip(_)) {
            // Its letters would have to be drawn a second time.
            return Err(unsupported(
                self.page_index,
                "letters used as a clip are mixed with other clips or layers",
            ));
        }
        self.open_graphics(scope);
        match scope {
            GraphicsScope::Clip(clip) => {
                self.shape(&clip.shape, self.shape_decimals, |point| point);
                self.operator(match clip.rule {
                    ClipRule::NonZero => "W",
                    ClipRule::EvenOdd => "W*",
                });
                self.operator("n");
            }
            GraphicsScope::Settings(settings) => {
                let name = match self.forms.with_placed_mask(settings)? {
                    Some(id) => {
                        let key = ResourceKey::Indirect(id);
                        self.names.name(SETTINGS, &key, &Object::Reference(id))
                    }
                    None => self.names.of(&settings.resource),
                };
                self.named(&name);
                self.operator("gs");
                let set = settings.lines.apply(&mut self.made.state);
                self.made.inherited &= !set;
            }
            GraphicsScope::TextClip(_) => {}
        }
        Ok(())
    }

    fn open_graphics(&mut self, scope: &GraphicsScope) {
        self.levels.push(Level {
            scope: LevelScope::Graphics(scope.clone()),
            before: Some(self.made.clone()),
        });
        self.operator("q");
    }

    // -- State --------------------------------------------------------------

    /// Writes those of the settings in `uses` that differ from what applies.
    fn set_state(&mut self, state: &PaintState, uses: Keys) {
        for key in keys::PAINT {
            if uses & key == 0 {
                continue;
            }
            if self.made.state.same(state, key) {
                self.reads |= self.made.inherited & key;
                continue;
            }
            self.end_piece();
            self.write_state(state, key);
            self.made.state.copy(state, key);
            self.made.inherited &= !key;
        }
    }

    fn write_state(&mut self, state: &PaintState, key: Keys) {
        match key {
            keys::FILL => self.colour(&state.fill, false),
            keys::STROKE => self.colour(&state.stroke, true),
            keys::LINE_WIDTH => {
                self.length(state.line_width);
                self.operator("w");
            }
            keys::LINE_CAP => {
                self.number(state.line_cap as f64, 0);
                self.operator("J");
            }
            keys::LINE_JOIN => {
                self.number(state.line_join as f64, 0);
                self.operator("j");
            }
            keys::MITER_LIMIT => {
                self.length(state.miter_limit);
                self.operator("M");
            }
            keys::DASH => {
                let (dashes, phase) = &*state.dash;
                self.out.push(b'[');
                for dash in dashes {
                    self.length(*dash);
                }
                self.out.extend_from_slice(b"] ");
                self.length(*phase);
                self.operator("d");
            }
            keys::INTENT => {
                push_name(&mut self.out, &state.intent);
                self.out.push(b' ');
                self.operator("ri");
            }
            keys::FLATNESS => {
                self.length(state.flatness);
                self.operator("i");
            }
            _ => {
                self.number(state.text_mode as f64, 0);
                self.operator("Tr");
            }
        }
    }

    /// A number that is only as large as it is precise.
    fn length(&mut self, value: f64) {
        self.number(value, LINEAR_DIGITS - digits(value));
    }

    fn colour(&mut self, colour: &Colour, stroke: bool) {
        let (operator, values) = match colour {
            Colour::Device { operator, values } => ((*operator).to_string(), values),
            Colour::Space { space, values } => {
                let name = self.names.of(space);
                self.named(&name);
                self.operator(if stroke { "CS" } else { "cs" });
                if values.is_empty() {
                    return;
                }
                ("scn".to_string(), values)
            }
            Colour::Pattern(pattern) => {
                self.out.extend_from_slice(b"/Pattern ");
                self.operator(if stroke { "CS" } else { "cs" });
                if let Some(pattern) = pattern {
                    let name = self.names.of(&pattern.resource);
                    self.named(&name);
                    self.operator(if stroke { "SCN" } else { "scn" });
                }
                return;
            }
        };
        for value in values {
            self.length(*value);
        }
        self.operator(&if stroke {
            operator.to_uppercase()
        } else {
            operator
        });
    }

    // -- Text ---------------------------------------------------------------

    fn draw_glyph(&mut self, glyph: &Glyph) {
        let run = &glyph.run;
        let state = &run.context.state;
        if !self.in_text {
            self.operator("BT");
            self.in_text = true;
        }
        let mut uses = keys::TEXT_MODE | run.font.procedures_read.unwrap_or(0);
        if fills_text(state.text_mode) {
            uses |= keys::FILLING;
        }
        if strokes_text(state.text_mode) {
            uses |= keys::STROKING;
        }
        self.set_state(state, uses);

        // Whether it has to stay apart from the letter before it.
        let is_leftward = |run: &Rc<TextRun>| self.leftward.contains(&run.chunk);
        let is_parted = !self.leftward.is_empty()
            && self.last.as_ref().is_some_and(|(last, piece)| {
                last.chunk != run.chunk
                    && *piece == glyph.piece
                    && (is_leftward(last) || is_leftward(run))
            });
        if !matches!(&self.last, Some((last, piece)) if Rc::ptr_eq(last, run) && *piece == glyph.piece)
        {
            self.last = Some((Rc::clone(run), glyph.piece));
        }
        let font = &run.font.resource;
        let other_name = match &self.made.font {
            Some((made, size, other)) if made == font && *size == run.size => {
                is_parted.then_some(!other)
            }
            _ => Some(false),
        };
        if let Some(other) = other_name {
            self.end_piece();
            let name = self.names.of_font(font, other);
            self.named(&name);
            self.length(run.size);
            self.operator("Tf");
            self.made.font = Some((font.clone(), run.size, other));
        }

        let tolerance = 10f64.powi(-self.text_decimals);
        let step = self
            .piece
            .as_ref()
            .and_then(|piece| piece.step_to(glyph, tolerance));
        if step.is_none() {
            self.start_piece(glyph);
        }
        let Some(piece) = &mut self.piece else {
            return;
        };
        if let Some(step) = step.filter(|step| *step != 0.0) {
            piece.end_string();
            push_number(&mut piece.array, step, 1);
            piece.along -= step / 1000.0 * run.size;
        }
        piece.string.extend_from_slice(glyph.code());
        piece.long_codes |= glyph.code().len() > 1;
        piece.along += glyph.advance;
    }

    fn start_piece(&mut self, glyph: &Glyph) {
        self.end_piece();
        let decimals = self.text_decimals;
        let linear = rounded_linear(glyph.run.linear);
        let origin = (round(glyph.pen.0, decimals), round(glyph.pen.1, decimals));
        self.linear(linear);
        self.point(origin, decimals);
        self.operator("Tm");
        self.piece = Some(Piece {
            run: Rc::clone(&glyph.run),
            number: glyph.piece,
            linear,
            inverse: inverse(linear),
            origin,
            along: 0.0,
            array: Vec::new(),
            string: Vec::new(),
            long_codes: false,
        });
    }

    fn end_piece(&mut self) {
        if let Some(mut piece) = self.piece.take() {
            piece.end_string();
            self.out.push(b'[');
            self.out.extend_from_slice(&piece.array);
            self.out.push(b']');
            self.operator("TJ");
        }
    }

    fn end_text(&mut self) {
        self.end_piece();
        if self.in_text {
            self.operator("ET");
            self.in_text = false;
        }
    }

    fn text_clip(&mut self, letters: &Rc<Vec<Glyph>>) {
        self.end_text();
        self.open_graphics(&GraphicsScope::TextClip(Rc::clone(letters)));
        for glyph in letters.iter() {
            self.draw_glyph(glyph);
        }
        self.end_text();
    }

    // -- Shapes -------------------------------------------------------------

    fn shape(&mut self, shape: &[Segment], decimals: i32, place: impl Fn(Point) -> Point) {
        for segment in shape {
            let operator = match *segment {
                Segment::Move(to) => {
                    self.point(place(to), decimals);
                    "m"
                }
                Segment::Line(to) => {
                    self.point(place(to), decimals);
                    "l"
                }
                Segment::Curve(first, second, to) => {
                    self.point(place(first), decimals);
                    self.point(place(second), decimals);
                    self.point(place(to), decimals);
                    "c"
                }
                Segment::CurveFromCurrent(second, to) => {
                    self.point(place(second), decimals);
                    self.point(place(to), decimals);
                    "v"
                }
                Segment::CurveToEnd(first, to) => {
                    self.point(place(first), decimals);
                    self.point(place(to), decimals);
                    "y"
                }
                Segment::Rect(corner, width, height) => {
                    let (x, y) = place(corner);
                    let (right, top) = place((corner.0 + width, corner.1 + height));
                    self.point((x, y), decimals);
                    self.number(right - x, decimals);
                    self.number(top - y, decimals);
                    "re"
                }
                Segment::Close => "h",
            };
            self.operator(operator);
        }
    }

    fn path(&mut self, path: &PathItem) -> Result<()> {
        self.end_text();
        let mut uses = 0;
        if path.fills() {
            uses |= keys::FILLING;
        }
        if path.strokes() {
            uses |= keys::STROKING;
        }
        self.set_state(&path.context.state, uses);
        let Some(linear) = path.uneven else {
            self.shape(&path.shape, self.shape_decimals, |point| point);
            self.operator(path.operator);
            return Ok(());
        };
        let linear = rounded_linear(linear);
        let Some([a, b, c, d]) = inverse(linear) else {
            return Err(unsupported(
                self.page_index,
                "a line is drawn in a flat coordinate system",
            ));
        };
        self.operator("q");
        self.linear(linear);
        self.operator("0 0 cm");
        let size = linear[0].hypot(linear[1]).max(linear[2].hypot(linear[3]));
        self.shape(
            &path.shape,
            self.shape_decimals + digits(size).max(0),
            |(x, y)| (a * x + c * y, b * x + d * y),
        );
        self.operator(path.operator);
        self.operator("Q");
        Ok(())
    }

    /// Writes `draw` in the coordinate system `matrix`.
    fn placed(&mut self, matrix: Matrix, draw: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        if matrix == Matrix::IDENTITY {
            return draw(self);
        }
        self.operator("q");
        self.linear(rounded_linear([matrix.a, matrix.b, matrix.c, matrix.d]));
        self.point((matrix.e, matrix.f), self.shape_decimals);
        self.operator("cm");
        draw(self)?;
        self.operator("Q");
        Ok(())
    }

    fn linear(&mut self, linear: [f64; 4]) {
        let decimals = linear_decimals(linear);
        for value in linear {
            self.number(value, decimals);
        }
    }

    fn image(&mut self, image: &ImageItem) -> Result<()> {
        self.end_text();
        let uses = keys::INTENT | if image.stencil { keys::FILL } else { 0 };
        self.set_state(&image.context.state, uses);
        self.placed(image.matrix, |writer| {
            match &image.source {
                ImageSource::XObject(resource) => {
                    let name = writer.names.of(resource);
                    writer.named(&name);
                    writer.operator("Do");
                }
                ImageSource::Inline(operation, space) => {
                    let mut operation = operation.clone();
                    if let (Some(space), [Object::Stream(picture)]) =
                        (space, operation.operands.as_mut_slice())
                    {
                        let name = writer.names.of(space);
                        picture.dict.remove(b"ColorSpace");
                        picture.dict.set("CS", Object::Name(name.into_bytes()));
                    }
                    let bytes = encode_operations(&[operation], writer.page_index)?;
                    writer.out.extend_from_slice(&bytes);
                    writer.out.push(b'\n');
                }
            }
            Ok(())
        })
    }

    fn shading(&mut self, shading: &ShadingItem) -> Result<()> {
        self.end_text();
        self.set_state(&shading.context.state, keys::INTENT);
        self.placed(shading.matrix, |writer| {
            let name = writer.names.of(&shading.resource);
            writer.named(&name);
            writer.operator("sh");
            Ok(())
        })
    }

    fn form(&mut self, form: &FormItem) -> Result<()> {
        let (name, reads) = if form.rewrite || form.needs_rewrite {
            let content = form.content.as_ref().map_err(|reason| {
                unsupported(
                    self.page_index,
                    format!("a form depends on the page around it and cannot be read: {reason}"),
                )
            })?;
            let state = PaintState::clone(&form.context.state);
            let written =
                Writer::new(self.forms, content, state, keys::ALL_PAINT).write(content)?;
            if written.bytes.is_empty() {
                return Ok(());
            }
            let reads = written.reads;
            let id = self.forms.add(form.id, form.new_bbox, written)?;
            let key = ResourceKey::Indirect(id);
            (
                self.names.name(XOBJECT, &key, &Object::Reference(id)),
                reads,
            )
        } else {
            (self.names.of(&form.resource), form.reads)
        };
        self.enter(&form.context, (true, true))?;
        self.end_text();
        self.set_state(&form.context.state, reads);
        self.placed(form.matrix, |writer| {
            writer.named(&name);
            writer.operator("Do");
            Ok(())
        })
    }
}

// ---------------------------------------------------------------------------
// Numbers and strings
// ---------------------------------------------------------------------------

/// How many decimals the four numbers of a transformation get: as many as its
/// largest number needs.
fn linear_decimals(linear: [f64; 4]) -> i32 {
    let largest = linear.iter().fold(0.0f64, |a, b| a.max(b.abs()));
    LINEAR_DIGITS - digits(largest)
}

fn rounded_linear(linear: [f64; 4]) -> [f64; 4] {
    let decimals = linear_decimals(linear);
    linear.map(|value| round(value, decimals))
}

fn push_number(out: &mut Vec<u8>, value: f64, decimals: i32) {
    let decimals = decimals.clamp(0, 12);
    let text = format!("{:.*}", decimals as usize, round(value, decimals));
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        &text
    };
    let text = match text {
        "-0" | "" => "0",
        text => text,
    };
    out.extend_from_slice(text.as_bytes());
}

fn push_string(out: &mut Vec<u8>, bytes: &[u8], hexadecimal: bool) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    if hexadecimal {
        out.push(b'<');
        for byte in bytes {
            out.push(HEX[usize::from(byte >> 4)]);
            out.push(HEX[usize::from(byte & 15)]);
        }
        out.push(b'>');
        return;
    }
    out.push(b'(');
    for byte in bytes {
        match byte {
            b'(' | b')' | b'\\' => out.extend_from_slice(&[b'\\', *byte]),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\n' => out.extend_from_slice(b"\\n"),
            _ => out.push(*byte),
        }
    }
    out.push(b')');
}

fn push_name(out: &mut Vec<u8>, name: &[u8]) {
    out.push(b'/');
    for byte in name {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_') {
            out.push(*byte);
        } else {
            out.extend_from_slice(format!("#{byte:02X}").as_bytes());
        }
    }
}
