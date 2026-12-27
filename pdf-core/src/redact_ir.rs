//! Reads page content into a list of the things it draws.
//!
//! The list says what is drawn, where, and with which settings. How the source
//! got there (text operators, `cm`, `q`/`Q`, marked content) is not kept, so a
//! page written from the list alone (`redact_write`) shows only what is in it.
//!
//! Every item carries its own [`Context`]: the layers, clips and settings it is
//! drawn under. Numbers that will be written are in the coordinates of the
//! stream the item came from (page or form); boxes are on the page.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use lopdf::content::Operation;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::error::Result;
use crate::page_text::{MAX_FONT_BYTES_PER_PAGE, font_data_bytes};
use crate::redact_pure::{
    ClipRule, CodeKey, FontMetrics, GraphicsState, MAX_DECODED_CONTENT_BYTES,
    MAX_TEXT_BYTES_PER_OBJECT, MAX_TEXT_SHOWS_PER_OBJECT, MAX_TJ_ITEMS, Matrix, PathGeometry,
    TextLine, WritingMode, analyze_path_construction, code_value, decode_content_strict, deref,
    find_inherited, glyph_cell, glyph_text_map, inflate_stroked_path_bounds,
    inflate_stroked_text_bounds, inline_image_stream, is_device_space, merge_resources, number,
    number_array, operation_matrix, page_box, parse_font, require_operands, resource_entry,
    single_number, strict_page_content, strict_stream_content, tj_translation, transform_box,
    transform_glyph_box, two_numbers, type3_body, union_box, unsupported, validate_marked_tag,
    validate_pattern_color_operation, visible_graphics_bounds, visible_letter_bounds,
};
use crate::redact_shapes::{is_upright, only_contour, plain_box};
use crate::redact_types::BoxPts;

const MAX_FORM_DEPTH: usize = 64;
/// Most clips and graphics-state settings that apply at the same time.
const MAX_SCOPES: usize = 64;
/// How much larger than its Flate data a stream can be at most.
const MAX_FLATE_RATIO: usize = 1032;
/// Largest coordinate that is still written precisely.
const MAX_COORDINATE: f64 = 1e9;
/// How far the two axes of a stroke may differ in scale before the line needs
/// its own coordinate system.
const EVEN_SCALE: f64 = 1e-3;
/// Paths and pictures are placed on this many decimals of a point, on the page.
pub(crate) const SHAPE_DECIMALS: i32 = 3;

const MASK: &[u8] = b"SMask";
const FORM_CONTENT: &str = "Form XObject content stream";
const GLYPH_PROCEDURE: &str = "Type3 CharProc content stream";

pub(crate) const FONT: &[u8] = b"Font";
pub(crate) const XOBJECT: &[u8] = b"XObject";
pub(crate) const SETTINGS: &[u8] = b"ExtGState";
pub(crate) const SHADING: &[u8] = b"Shading";
pub(crate) const COLOR_SPACE: &[u8] = b"ColorSpace";
pub(crate) const PROPERTIES: &[u8] = b"Properties";
pub(crate) const PATTERN: &[u8] = b"Pattern";

// ---------------------------------------------------------------------------
// Graphics state
// ---------------------------------------------------------------------------

/// A set of graphics-state parameters, one bit each.
pub(crate) type Keys = u32;

pub(crate) mod keys {
    use super::Keys;

    pub(crate) const FILL: Keys = 1;
    pub(crate) const STROKE: Keys = 1 << 1;
    pub(crate) const LINE_WIDTH: Keys = 1 << 2;
    pub(crate) const LINE_CAP: Keys = 1 << 3;
    pub(crate) const LINE_JOIN: Keys = 1 << 4;
    pub(crate) const MITER_LIMIT: Keys = 1 << 5;
    pub(crate) const DASH: Keys = 1 << 6;
    pub(crate) const INTENT: Keys = 1 << 7;
    pub(crate) const FLATNESS: Keys = 1 << 8;
    pub(crate) const TEXT_MODE: Keys = 1 << 9;
    pub(crate) const TEXT_FONT: Keys = 1 << 10;
    pub(crate) const CHAR_SPACING: Keys = 1 << 11;
    pub(crate) const WORD_SPACING: Keys = 1 << 12;
    pub(crate) const TEXT_SCALE: Keys = 1 << 13;
    pub(crate) const LEADING: Keys = 1 << 14;
    pub(crate) const RISE: Keys = 1 << 15;

    /// The parameters of [`super::PaintState`].
    pub(crate) const PAINT: [Keys; 10] = [
        FILL,
        STROKE,
        LINE_WIDTH,
        LINE_CAP,
        LINE_JOIN,
        MITER_LIMIT,
        DASH,
        INTENT,
        FLATNESS,
        TEXT_MODE,
    ];
    pub(crate) const ALL_PAINT: Keys = (1 << 10) - 1;
    pub(crate) const FILLING: Keys = FILL | INTENT | FLATNESS;
    pub(crate) const STROKING: Keys =
        STROKE | LINE_WIDTH | LINE_CAP | LINE_JOIN | MITER_LIMIT | DASH | INTENT | FLATNESS;
    /// What a text show reads besides colours and lines.
    pub(crate) const SHOWING: Keys =
        TEXT_MODE | TEXT_FONT | CHAR_SPACING | WORD_SPACING | TEXT_SCALE | RISE;
}

/// An entry of a resource dictionary, known by what it is and not by its name.
#[derive(Debug, Clone)]
pub(crate) struct Resource(Rc<ResourceEntry>);

#[derive(Debug)]
struct ResourceEntry {
    category: &'static [u8],
    key: ResourceKey,
    object: Object,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ResourceKey {
    Indirect(ObjectId),
    /// A direct object: the number of the content that named it, and the name.
    Direct(u32, Vec<u8>),
}

impl Resource {
    pub(crate) fn category(&self) -> &'static [u8] {
        self.0.category
    }

    pub(crate) fn key(&self) -> &ResourceKey {
        &self.0.key
    }

    /// The entry as it stood in the resource dictionary.
    pub(crate) fn object(&self) -> &Object {
        &self.0.object
    }

    pub(crate) fn id(&self) -> Option<ObjectId> {
        match self.0.key {
            ResourceKey::Indirect(id) => Some(id),
            ResourceKey::Direct(..) => None,
        }
    }
}

impl PartialEq for Resource {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
            || (self.0.category == other.0.category && self.0.key == other.0.key)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Colour {
    /// `operator` is the one that sets it for filling: `g`, `rg` or `k`.
    Device {
        operator: &'static str,
        values: Vec<f64>,
    },
    /// No values: the initial colour of the colour space.
    Space { space: Resource, values: Vec<f64> },
    /// None while only the colour space has been chosen.
    Pattern(Option<Pattern>),
}

/// A shading or tiling pattern with colours of its own.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pattern {
    pub(crate) resource: Resource,
    pub(crate) look: Look,
}

/// What a pattern can show.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Look {
    /// A change of colour from one place to another.
    Gradient,
    /// The same, and things behind it may show through.
    Faint,
    /// Something that is repeated, and how far one is from the next on the page.
    Tiles(f64, f64),
    /// Anything else.
    Picture,
}

impl Colour {
    fn device(operator: &'static str) -> Self {
        let values = match operator {
            "g" => vec![0.0],
            "rg" => vec![0.0; 3],
            _ => vec![0.0, 0.0, 0.0, 1.0],
        };
        Self::Device { operator, values }
    }
}

/// The settings that say how something is painted, each written only for the
/// things that use it. Line width and dashes are in stream coordinates.
#[derive(Debug, Clone)]
pub(crate) struct PaintState {
    pub(crate) fill: Rc<Colour>,
    pub(crate) stroke: Rc<Colour>,
    pub(crate) line_width: f64,
    pub(crate) line_cap: i64,
    pub(crate) line_join: i64,
    pub(crate) miter_limit: f64,
    pub(crate) dash: Rc<(Vec<f64>, f64)>,
    pub(crate) intent: Rc<Vec<u8>>,
    pub(crate) flatness: f64,
    pub(crate) text_mode: i64,
}

impl Default for PaintState {
    fn default() -> Self {
        let black = Rc::new(Colour::device("g"));
        Self {
            fill: Rc::clone(&black),
            stroke: black,
            line_width: 1.0,
            line_cap: 0,
            line_join: 0,
            miter_limit: 10.0,
            dash: Rc::new((Vec::new(), 0.0)),
            intent: Rc::new(b"RelativeColorimetric".to_vec()),
            flatness: 1.0,
            text_mode: 0,
        }
    }
}

impl PaintState {
    pub(crate) fn same(&self, other: &Self, key: Keys) -> bool {
        match key {
            keys::FILL => Rc::ptr_eq(&self.fill, &other.fill) || self.fill == other.fill,
            keys::STROKE => Rc::ptr_eq(&self.stroke, &other.stroke) || self.stroke == other.stroke,
            keys::LINE_WIDTH => self.line_width == other.line_width,
            keys::LINE_CAP => self.line_cap == other.line_cap,
            keys::LINE_JOIN => self.line_join == other.line_join,
            keys::MITER_LIMIT => self.miter_limit == other.miter_limit,
            keys::DASH => Rc::ptr_eq(&self.dash, &other.dash) || self.dash == other.dash,
            keys::INTENT => self.intent == other.intent,
            keys::FLATNESS => self.flatness == other.flatness,
            _ => self.text_mode == other.text_mode,
        }
    }

    pub(crate) fn copy(&mut self, from: &Self, key: Keys) {
        match key {
            keys::FILL => self.fill = Rc::clone(&from.fill),
            keys::STROKE => self.stroke = Rc::clone(&from.stroke),
            keys::LINE_WIDTH => self.line_width = from.line_width,
            keys::LINE_CAP => self.line_cap = from.line_cap,
            keys::LINE_JOIN => self.line_join = from.line_join,
            keys::MITER_LIMIT => self.miter_limit = from.miter_limit,
            keys::DASH => self.dash = Rc::clone(&from.dash),
            keys::INTENT => self.intent = Rc::clone(&from.intent),
            keys::FLATNESS => self.flatness = from.flatness,
            _ => self.text_mode = from.text_mode,
        }
    }

    /// The same with line width and dashes `scale` times as large.
    fn scaled(&self, scale: f64) -> Self {
        let (dashes, phase) = &*self.dash;
        Self {
            line_width: self.line_width * scale,
            dash: Rc::new((
                dashes.iter().map(|dash| dash * scale).collect(),
                phase * scale,
            )),
            ..self.clone()
        }
    }
}

/// What the graphics-state parameters of an `ExtGState` that also have an
/// operator are set to.
#[derive(Debug, Clone, Default)]
pub(crate) struct LineSettings {
    state: PaintState,
    keys: Keys,
}

impl LineSettings {
    pub(crate) fn apply(&self, state: &mut PaintState) -> Keys {
        for key in keys::PAINT {
            if self.keys & key != 0 {
                state.copy(&self.state, key);
            }
        }
        self.keys
    }
}

/// A `gs` whose settings have no operator of their own, such as transparency.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    pub(crate) resource: Resource,
    /// The entries without an operator, such as `ca` or `BM`.
    pub(crate) entries: Rc<BTreeSet<Vec<u8>>>,
    /// The entries with one. Writing the `gs` sets them too.
    pub(crate) lines: LineSettings,
    pub(crate) mask: Option<SoftMask>,
}

/// A form whose colours say how much shows of what is drawn under it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SoftMask {
    pub(crate) form: ObjectId,
    /// The coordinates it is placed in, those that apply at the `gs`.
    pub(crate) place: Matrix,
    /// Its box on the page.
    pub(crate) bounds: BoxPts,
    /// It only makes things fade, and has no shape of its own.
    pub(crate) plain: bool,
    /// The boxes of the letters on the page that it lets show, as in text with a
    /// gradient.
    pub(crate) letters: Rc<Vec<BoxPts>>,
}

impl PartialEq for Settings {
    fn eq(&self, other: &Self) -> bool {
        self.resource == other.resource && self.mask == other.mask
    }
}

impl Settings {
    /// Whether they choose a soft mask, or none.
    pub(crate) fn choose_mask(&self) -> bool {
        self.entries.contains(MASK)
    }

    /// Whether any of them shows in something that is filled or stroked.
    pub(crate) fn matters(&self, filled: bool, stroked: bool) -> bool {
        self.entries.iter().any(|entry| match entry.as_slice() {
            b"ca" => filled,
            b"CA" | b"SA" => stroked,
            _ => true,
        })
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct ClipPath {
    pub(crate) shape: Vec<Segment>,
    pub(crate) rule: ClipRule,
}

/// Something that applies until the graphics state is restored.
#[derive(Debug, Clone)]
pub(crate) enum GraphicsScope {
    Clip(Rc<ClipPath>),
    Settings(Rc<Settings>),
    /// Letters used as a clip.
    TextClip(Rc<Vec<Glyph>>),
}

impl PartialEq for GraphicsScope {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Clip(a), Self::Clip(b)) => Rc::ptr_eq(a, b) || a == b,
            (Self::Settings(a), Self::Settings(b)) => Rc::ptr_eq(a, b) || a == b,
            (Self::TextClip(a), Self::TextClip(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// Marked content that is kept.
#[derive(Debug, Clone)]
pub(crate) enum MarkedScope {
    /// An optional-content layer.
    Layer(Resource),
    /// The text that a run of glyphs stands for (`/ActualText`).
    ActualText(Rc<Vec<u8>>),
}

impl PartialEq for MarkedScope {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Layer(a), Self::Layer(b)) => a == b,
            (Self::ActualText(a), Self::ActualText(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// Everything an item is drawn under.
#[derive(Debug, Clone)]
pub(crate) struct Context {
    pub(crate) marked: Rc<Vec<MarkedScope>>,
    pub(crate) scopes: Rc<Vec<GraphicsScope>>,
    pub(crate) state: Rc<PaintState>,
}

// ---------------------------------------------------------------------------
// Items
// ---------------------------------------------------------------------------

pub(crate) type Point = (f64, f64);

/// A piece of a path in stream coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Segment {
    Move(Point),
    Line(Point),
    /// `c`, `v` and `y`.
    Curve(Point, Point, Point),
    CurveFromCurrent(Point, Point),
    CurveToEnd(Point, Point),
    /// Corner, width and height.
    Rect(Point, f64, f64),
    Close,
}

#[derive(Debug)]
pub(crate) struct Font {
    pub(crate) resource: Resource,
    pub(crate) metrics: FontMetrics,
    /// What the glyph procedures of a Type 3 font take from the page.
    pub(crate) procedures_read: Option<Keys>,
    /// What its codes stand for, once something asks.
    text: OnceCell<BTreeMap<CodeKey, String>>,
}

/// What the glyphs of one shown string have in common.
#[derive(Debug, Clone)]
pub(crate) struct TextRun {
    pub(crate) font: Rc<Font>,
    pub(crate) size: f64,
    /// Text space to stream space without the offset, with the horizontal
    /// scaling folded in: `[a, b, c, d]`.
    pub(crate) linear: [f64; 4],
    pub(crate) vertical: bool,
    /// The line on the page, and how far text rise moves the glyphs off it.
    pub(crate) line: TextLine,
    pub(crate) rise: Point,
    pub(crate) context: Context,
    /// Strings with other numbers have marked content, another object or another
    /// font between them, where viewers start a new piece of text.
    pub(crate) chunk: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct Glyph {
    pub(crate) run: Rc<TextRun>,
    code: [u8; 4],
    code_len: u8,
    /// Where the glyph is placed in stream coordinates, text rise included.
    pub(crate) pen: Point,
    /// How far the glyph alone moves the pen along its line, in text space
    /// before [`TextRun::linear`]. Spacing is not part of it.
    pub(crate) advance: f64,
    /// Where its pen cell starts and ends on the page, without text rise.
    pub(crate) start: Point,
    pub(crate) end: Point,
    /// Where the pen goes on, after the spacing that follows the cell.
    pub(crate) after: Point,
    /// Its box on the page, and the part that clips and the page box leave.
    pub(crate) bounds: BoxPts,
    pub(crate) visible: Option<BoxPts>,
    /// The corners of the box before it was made upright, for a letter that is
    /// turned or slanted.
    pub(crate) turned: Option<Box<[Point; 4]>>,
    /// The box is the one of its own outline.
    pub(crate) own_outline: bool,
    /// Glyphs are written as one piece of text only if this is the same.
    pub(crate) piece: u32,
}

impl Glyph {
    pub(crate) fn code(&self) -> &[u8] {
        &self.code[..usize::from(self.code_len)]
    }

    /// The text it stands for, as far as its font says.
    pub(crate) fn text(&self, document: &Document) -> Option<&str> {
        let font = &self.run.font;
        let known = font
            .text
            .get_or_init(|| glyph_text_map(document, font.resource.object(), &font.metrics));
        let key = CodeKey {
            len: self.code_len,
            value: code_value(self.code()),
        };
        known
            .get(&key)
            .map(String::as_str)
            .filter(|text| !text.is_empty() && !text.chars().any(|c| c == '\0' || c == '\u{FFFD}'))
    }
}

#[derive(Debug)]
pub(crate) struct PathItem {
    pub(crate) context: Context,
    pub(crate) shape: Vec<Segment>,
    /// The painting operator: `S`, `s`, `f`, `f*`, `B`, `B*`, `b` or `b*`.
    pub(crate) operator: &'static str,
    /// The coordinate system of a line that is thicker in one direction than
    /// in the other: `[a, b, c, d]`.
    pub(crate) uneven: Option<[f64; 4]>,
    pub(crate) bounds: BoxPts,
    pub(crate) visible: Option<BoxPts>,
}

impl PathItem {
    pub(crate) fn fills(&self) -> bool {
        !matches!(self.operator, "S" | "s")
    }

    pub(crate) fn strokes(&self) -> bool {
        !matches!(self.operator, "f" | "f*")
    }
}

#[derive(Debug)]
pub(crate) enum ImageSource {
    XObject(Resource),
    /// With the colour space of the page that it names.
    Inline(Operation, Option<Resource>),
}

#[derive(Debug)]
pub(crate) struct ImageItem {
    pub(crate) context: Context,
    pub(crate) source: ImageSource,
    pub(crate) matrix: Matrix,
    /// A stencil is painted with the fill colour.
    pub(crate) stencil: bool,
    pub(crate) bounds: BoxPts,
    pub(crate) visible: Option<BoxPts>,
}

impl ImageItem {
    /// The object that it is, unless it stands in the content itself.
    pub(crate) fn id(&self) -> Option<ObjectId> {
        match &self.source {
            ImageSource::XObject(resource) => resource.id(),
            ImageSource::Inline(..) => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct ShadingItem {
    pub(crate) context: Context,
    pub(crate) resource: Resource,
    /// See [`is_gradient`].
    pub(crate) is_gradient: bool,
    pub(crate) matrix: Matrix,
    /// What the clip and the page box leave of it.
    pub(crate) visible: Option<BoxPts>,
}

#[derive(Debug)]
pub(crate) struct FormItem {
    pub(crate) context: Context,
    pub(crate) resource: Resource,
    pub(crate) id: ObjectId,
    pub(crate) matrix: Matrix,
    /// What the form draws, or why it cannot be read.
    pub(crate) content: std::result::Result<ContentList, String>,
    /// What the form reads from the state it is drawn in.
    pub(crate) reads: Keys,
    /// The form cannot stay as it is, because it needs something that a
    /// written page does not hand on.
    pub(crate) needs_rewrite: bool,
    /// Write the form from [`FormItem::content`] instead of keeping it.
    pub(crate) rewrite: bool,
    /// Another `/BBox` for the written form, as it stands there.
    pub(crate) new_bbox: Option<[f64; 4]>,
    /// Its `/BBox` on the page, and what clips and the page box leave of it.
    pub(crate) bounds: BoxPts,
    pub(crate) visible: Option<BoxPts>,
}

#[derive(Debug)]
pub(crate) enum Item {
    Glyph(Glyph),
    Path(PathItem),
    Image(ImageItem),
    Shading(ShadingItem),
    Form(Box<FormItem>),
    /// Letters that later items are clipped to, with what they are drawn under.
    TextClip(Context, Rc<Vec<Glyph>>),
}

impl Item {
    pub(crate) fn context(&self) -> &Context {
        match self {
            Self::Glyph(glyph) => &glyph.run.context,
            Self::TextClip(context, _) => context,
            Self::Path(path) => &path.context,
            Self::Image(image) => &image.context,
            Self::Shading(shading) => &shading.context,
            Self::Form(form) => &form.context,
        }
    }
}

/// The content of a page or form.
#[derive(Debug)]
pub(crate) struct ContentList {
    pub(crate) items: Vec<Item>,
    /// The box of the page it is on.
    pub(crate) page: BoxPts,
    /// From its coordinates to the page.
    pub(crate) base: Matrix,
    /// Points on the page for one unit of its coordinates.
    pub(crate) scale: f64,
    /// Colour spaces that apply to device colours without being named.
    pub(crate) default_spaces: Vec<(Vec<u8>, Object)>,
    /// The texts of marked content, such as `/ActualText` and `/Alt`, also of
    /// that which draws nothing.
    pub(crate) described: Vec<Rc<Vec<u8>>>,
    /// How much marked content is still open at its end.
    open_marks: usize,
}

impl ContentList {
    /// Whether nothing in it has a shape: it fills most of its `place` on the
    /// page with one colour or a gradient.
    fn is_plain(&self, place: BoxPts) -> bool {
        self.items.iter().all(|item| {
            let is_plain_scope = |scope: &GraphicsScope| match scope {
                GraphicsScope::Clip(clip) => self.is_box(&clip.shape),
                GraphicsScope::Settings(settings) => {
                    settings.mask.as_ref().is_none_or(|mask| mask.plain)
                }
                GraphicsScope::TextClip(_) => false,
            };
            // Small boxes can be parts of letters.
            let is_large = |bounds: BoxPts| bounds.overlap_area(&place) >= 0.5 * place.area();
            item.context().scopes.iter().all(is_plain_scope)
                && match item {
                    Item::Path(path) => {
                        let is_smooth = match &*path.context.state.fill {
                            Colour::Pattern(Some(pattern)) => {
                                matches!(pattern.look, Look::Gradient | Look::Faint)
                            }
                            _ => true,
                        };
                        !path.strokes()
                            && is_smooth
                            && self.is_box(&path.shape)
                            && is_large(path.bounds)
                    }
                    Item::Shading(shading) => shading.is_gradient,
                    Item::Form(form) => form
                        .content
                        .as_ref()
                        .is_ok_and(|content| content.is_plain(place)),
                    Item::Glyph(_) | Item::Image(_) | Item::TextClip(..) => false,
                }
        })
    }

    /// Adds the boxes of the letters in it.
    fn add_letters(&self, letters: &mut Vec<BoxPts>) {
        for item in &self.items {
            match item {
                Item::Glyph(glyph) => letters.extend(glyph.visible),
                Item::TextClip(_, own) => letters.extend(own.iter().filter_map(|own| own.visible)),
                Item::Form(form) => {
                    if let Ok(content) = &form.content {
                        content.add_letters(letters);
                    }
                }
                Item::Path(_) | Item::Image(_) | Item::Shading(_) => {}
            }
        }
    }

    fn is_box(&self, shape: &[Segment]) -> bool {
        only_contour(shape).is_some_and(|contour| plain_box(contour, self.base).is_some())
    }

    /// How many decimals more its numbers need than those of a page, because it
    /// is drawn enlarged.
    pub(crate) fn more_decimals(&self) -> i32 {
        more_decimals(self.scale)
    }

    /// Chooses to write every form that can be read, however deep.
    pub(crate) fn rewrite_forms(&mut self) {
        for item in &mut self.items {
            if let Item::Form(form) = item
                && let Ok(content) = &mut form.content
            {
                form.rewrite = true;
                content.rewrite_forms();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// Reads everything a page draws.
pub(crate) fn read_page(
    document: &Document,
    page_id: ObjectId,
    page_index: u32,
) -> Result<ContentList> {
    let mut shared = Shared::new(document, page_id, page_index)?;
    let bytes = strict_page_content(document, page_id, page_index)?;
    let content = decode_content_strict(&bytes, page_index, "page content stream")?;
    drop(bytes);
    let resources = find_inherited(document, page_id, b"Resources")?
        .map(|object| deref(document, object))
        .transpose()?
        .map(|object| {
            object
                .as_dict()
                .map_err(|_| unsupported(page_index, "page /Resources is not a dictionary"))
        })
        .transpose()?;
    let content = Reader::new(
        &mut shared,
        resources,
        resources,
        GraphicsState::default(),
        Rc::new(PaintState::default()),
    )
    .read(content.operations)?;
    if content.open_marks > 0 {
        return shared.refuse("unbalanced marked-content BMC/BDC/EMC stack");
    }
    Ok(content)
}

/// Reads streams that are drawn over a page as forms, each placed on it by its
/// matrix, such as comments. `resources` hold what a stream does not name
/// itself. `None` for one that cannot be read.
pub(crate) fn read_drawings(
    document: &Document,
    page_id: ObjectId,
    page_index: u32,
    drawings: &[(ObjectId, Matrix)],
    resources: Option<&Dictionary>,
) -> Result<Vec<Option<ContentList>>> {
    let mut shared = Shared::new(document, page_id, page_index)?;
    let mut read = Vec::with_capacity(drawings.len());
    for (id, place) in drawings {
        let content = read_drawing(&mut shared, *id, *place, resources);
        shared.budget.check(page_index)?;
        read.push(content.ok());
    }
    Ok(read)
}

fn read_drawing(
    shared: &mut Shared<'_>,
    id: ObjectId,
    place: Matrix,
    resources: Option<&Dictionary>,
) -> Result<ContentList> {
    let document = shared.document;
    let stream = document
        .get_object(id)
        .and_then(Object::as_stream)
        .map_err(|_| unsupported(shared.page_index, "a drawing is not a stream"))?;
    let resource = Resource(Rc::new(ResourceEntry {
        category: XOBJECT,
        key: ResourceKey::Indirect(id),
        object: Object::Reference(id),
    }));
    let graphics = GraphicsState {
        ctm: place,
        ..GraphicsState::default()
    };
    let paint = Rc::new(PaintState::default());
    let mut reader = Reader::new(shared, resources, resources, graphics, paint);
    reader.form(resource, id, stream)?;
    reader.read(Vec::new())
}

/// The limits on what is read from one page, all its forms and glyph
/// procedures included.
#[derive(Clone, Copy)]
enum Limit {
    Glyphs,
    PathSegments,
    /// Operations in forms and glyph procedures.
    Operations,
    /// Content bytes of forms and glyph procedures, also of broken ones.
    ContentBytes,
    /// Forms and glyph procedures that are opened.
    Streams,
    /// Decoded character maps and font programs.
    FontBytes,
    /// Copied parts of resource dictionaries and marked text.
    Entries,
}

/// How much of each [`Limit`] is left. Once one is used up the page is refused,
/// not only the form that met the limit: the forms after it would go on.
struct Budget {
    left: [usize; 7],
    used_up: bool,
}

impl Budget {
    fn new() -> Self {
        let mut left = [0; 7];
        for (limit, most) in [
            (Limit::Glyphs, 500_000),
            (Limit::PathSegments, 2_000_000),
            (Limit::Operations, 1_000_000),
            (Limit::ContentBytes, MAX_DECODED_CONTENT_BYTES),
            (Limit::Streams, 20_000),
            (Limit::FontBytes, MAX_FONT_BYTES_PER_PAGE as usize),
            (Limit::Entries, 10_000_000),
        ] {
            left[limit as usize] = most;
        }
        Self {
            left,
            used_up: false,
        }
    }

    fn left(&self, limit: Limit) -> usize {
        self.left[limit as usize]
    }

    fn take(&mut self, limit: Limit, amount: usize, page_index: u32) -> Result<()> {
        let left = &mut self.left[limit as usize];
        match left.checked_sub(amount) {
            Some(rest) => *left = rest,
            None => {
                *left = 0;
                self.used_up = true;
            }
        }
        self.check(page_index)
    }

    fn check(&self, page_index: u32) -> Result<()> {
        if self.used_up {
            return Err(unsupported(page_index, "the page has too much to read"));
        }
        Ok(())
    }
}

/// What the readers of a page and of its forms have in common.
struct Shared<'a> {
    document: &'a Document,
    page_index: u32,
    page_bounds: BoxPts,
    streams: u32,
    /// Fonts by object; `None` for one that cannot be read.
    fonts: BTreeMap<ObjectId, Option<Rc<Font>>>,
    borrowed: BTreeMap<ObjectId, Borrowed>,
    form_stack: Vec<ObjectId>,
    budget: Budget,
}

impl<'a> Shared<'a> {
    fn new(document: &'a Document, page_id: ObjectId, page_index: u32) -> Result<Self> {
        let (left, bottom, width, height) = page_box(document, page_id, page_index)?;
        let page_bounds = BoxPts {
            left: left as f32,
            right: (left + width) as f32,
            bottom: bottom as f32,
            top: (bottom + height) as f32,
        };
        if !page_bounds.is_finite_and_nonempty() {
            return Err(unsupported(
                page_index,
                "page dimensions exceed supported coordinate precision",
            ));
        }
        Ok(Self {
            document,
            page_index,
            page_bounds,
            streams: 0,
            fonts: BTreeMap::new(),
            borrowed: BTreeMap::new(),
            form_stack: Vec::new(),
            budget: Budget::new(),
        })
    }

    fn refuse<T>(&self, message: impl Into<String>) -> Result<T> {
        Err(unsupported(self.page_index, message))
    }

    fn take(&mut self, limit: Limit, amount: usize) -> Result<()> {
        self.budget.take(limit, amount, self.page_index)
    }

    /// The decoded operations of a form or glyph procedure.
    fn stream_operations(&mut self, stream: &Stream, label: &str) -> Result<Vec<Operation>> {
        let page_index = self.page_index;
        self.take(Limit::Streams, 1)?;
        let most = self.budget.left(Limit::ContentBytes);
        let bytes = match strict_stream_content(stream, page_index, label, most) {
            Ok(bytes) => bytes,
            Err(error) => {
                // Broken data may have been unpacked up to where it breaks.
                let work = stream.content.len().saturating_mul(MAX_FLATE_RATIO);
                self.take(Limit::ContentBytes, work)?;
                return Err(error);
            }
        };
        self.take(Limit::ContentBytes, bytes.len())?;
        let start = if label == GLYPH_PROCEDURE {
            type3_body(&bytes, page_index)?
        } else {
            0
        };
        let operations = decode_content_strict(&bytes[start..], page_index, label)?.operations;
        self.take(Limit::Operations, operations.len())?;
        Ok(operations)
    }
}

/// The text object being read.
struct TextObject {
    matrix: Matrix,
    line_matrix: Matrix,
    shown_bytes: usize,
    shows: usize,
    marked_depth: usize,
    clip: Vec<Glyph>,
}

/// What `q` saves.
struct Saved {
    graphics: GraphicsState,
    local: Matrix,
    paint: Rc<PaintState>,
    scopes: Rc<Vec<GraphicsScope>>,
}

struct Reader<'s, 'a> {
    shared: &'s mut Shared<'a>,
    document: &'a Document,
    page_index: u32,
    /// What names are looked up in: for a form with those of the page.
    resources: Option<&'s Dictionary>,
    own_resources: Option<&'s Dictionary>,
    stream: u32,
    base: Matrix,
    scale: f64,
    shape_decimals: i32,
    named: BTreeMap<(&'static [u8], Vec<u8>), Resource>,
    named_fonts: BTreeMap<Vec<u8>, Rc<Font>>,
    named_settings: BTreeMap<Vec<u8>, Rc<Settings>>,
    named_patterns: BTreeMap<Vec<u8>, Pattern>,
    /// See [`TextRun::chunk`].
    chunk: u32,
    /// The state in page coordinates, for boxes.
    graphics: GraphicsState,
    /// The transformation inside this stream alone.
    local: Matrix,
    paint: Rc<PaintState>,
    scopes: Rc<Vec<GraphicsScope>>,
    stack: Vec<Saved>,
    marked: Vec<Option<MarkedScope>>,
    marked_scopes: Rc<Vec<MarkedScope>>,
    described: Vec<Rc<Vec<u8>>>,
    geometry: PathGeometry,
    shape: Vec<Segment>,
    text: Option<TextObject>,
    items: Vec<Item>,
}

impl<'s, 'a> Reader<'s, 'a> {
    fn new(
        shared: &'s mut Shared<'a>,
        resources: Option<&'s Dictionary>,
        own_resources: Option<&'s Dictionary>,
        graphics: GraphicsState,
        paint: Rc<PaintState>,
    ) -> Self {
        shared.streams += 1;
        let base = graphics.ctm;
        let scale = base.a.hypot(base.b).max(base.c.hypot(base.d));
        Self {
            document: shared.document,
            page_index: shared.page_index,
            stream: shared.streams,
            shared,
            resources,
            own_resources,
            base,
            scale,
            shape_decimals: SHAPE_DECIMALS + more_decimals(scale),
            named: BTreeMap::new(),
            named_fonts: BTreeMap::new(),
            named_settings: BTreeMap::new(),
            named_patterns: BTreeMap::new(),
            chunk: 0,
            graphics,
            local: Matrix::IDENTITY,
            paint,
            scopes: Rc::new(Vec::new()),
            stack: Vec::new(),
            marked: Vec::new(),
            marked_scopes: Rc::new(Vec::new()),
            described: Vec::new(),
            geometry: PathGeometry::default(),
            shape: Vec::new(),
            text: None,
            items: Vec::new(),
        }
    }

    fn refuse<T>(&self, message: impl Into<String>) -> Result<T> {
        Err(unsupported(self.page_index, message))
    }

    fn read(mut self, operations: Vec<Operation>) -> Result<ContentList> {
        for operation in operations {
            if self.text.is_some() {
                self.text_operation(&operation)?;
            } else {
                self.page_operation(operation)?;
            }
        }
        if self.text.is_some() {
            return self.refuse("BT text object has no matching ET");
        }
        if !self.stack.is_empty() {
            return self.refuse("unbalanced q/Q graphics-state stack");
        }
        if self.marked.iter().any(Option::is_some) {
            return self.refuse("unbalanced marked-content BMC/BDC/EMC stack");
        }
        if self.geometry.pending_clip.is_some() {
            return self.refuse("clipping path has no terminating painting or n operator");
        }
        Ok(ContentList {
            default_spaces: self.default_spaces()?,
            items: self.items,
            page: self.shared.page_bounds,
            base: self.base,
            scale: self.scale,
            described: self.described,
            open_marks: self.marked.len(),
        })
    }

    fn default_spaces(&self) -> Result<Vec<(Vec<u8>, Object)>> {
        let Some(spaces) = self
            .own_resources
            .and_then(|resources| resources.get(COLOR_SPACE).ok())
        else {
            return Ok(Vec::new());
        };
        let Ok(spaces) = deref(self.document, spaces)?.as_dict() else {
            return Ok(Vec::new());
        };
        Ok(crate::prune::DEFAULT_COLOR_SPACES
            .iter()
            .filter_map(|name| Some((name.to_vec(), spaces.get(name).ok()?.clone())))
            .collect())
    }

    fn context(&self) -> Context {
        Context {
            marked: Rc::clone(&self.marked_scopes),
            scopes: Rc::clone(&self.scopes),
            state: Rc::clone(&self.paint),
        }
    }

    fn visible(&self, bounds: BoxPts) -> Option<BoxPts> {
        visible_graphics_bounds(bounds, self.graphics.clip, self.shared.page_bounds)
    }

    fn resource(&mut self, category: &'static [u8], name: &[u8]) -> Result<Resource> {
        if let Some(resource) = self.named.get(&(category, name.to_vec())) {
            return Ok(resource.clone());
        }
        let object = resource_entry(
            self.document,
            self.resources,
            category,
            name,
            self.page_index,
        )?;
        let key = match object {
            Object::Reference(id) => ResourceKey::Indirect(*id),
            _ => ResourceKey::Direct(self.stream, name.to_vec()),
        };
        if !matches!(object, Object::Reference(_)) {
            self.shared.take(Limit::Entries, object_size(object))?;
        }
        let resource = Resource(Rc::new(ResourceEntry {
            category,
            key,
            object: object.clone(),
        }));
        self.named
            .insert((category, name.to_vec()), resource.clone());
        Ok(resource)
    }

    fn name_operand<'o>(&self, operation: &'o Operation) -> Result<&'o [u8]> {
        require_operands(operation, 1, self.page_index)?;
        operation.operands[0].as_name().map_err(|_| {
            unsupported(
                self.page_index,
                format!("{} operand is not a name", operation.operator),
            )
        })
    }

    fn integer_operand(&self, operation: &Operation, allowed: i64) -> Result<i64> {
        require_operands(operation, 1, self.page_index)?;
        match deref(self.document, &operation.operands[0])?.as_i64() {
            Ok(value) if (0..=allowed).contains(&value) => Ok(value),
            _ => self.refuse(format!("{} operand is invalid", operation.operator)),
        }
    }

    fn page_operation(&mut self, operation: Operation) -> Result<()> {
        let page_index = self.page_index;
        match operation.operator.as_str() {
            "BT" => {
                require_operands(&operation, 0, page_index)?;
                self.text = Some(TextObject {
                    matrix: Matrix::IDENTITY,
                    line_matrix: Matrix::IDENTITY,
                    shown_bytes: 0,
                    shows: 0,
                    marked_depth: self.marked.len(),
                    clip: Vec::new(),
                });
            }
            "ET" => return self.refuse("ET without matching BT"),
            "q" => {
                require_operands(&operation, 0, page_index)?;
                self.stack.push(Saved {
                    graphics: self.graphics.clone(),
                    local: self.local,
                    paint: Rc::clone(&self.paint),
                    scopes: Rc::clone(&self.scopes),
                });
            }
            "Q" => {
                require_operands(&operation, 0, page_index)?;
                let Some(saved) = self.stack.pop() else {
                    return self.refuse("graphics-state Q underflow");
                };
                self.graphics = saved.graphics;
                self.local = saved.local;
                self.paint = saved.paint;
                self.scopes = saved.scopes;
            }
            "cm" => {
                let matrix = operation_matrix(self.document, &operation, page_index)?;
                self.graphics.ctm = self.graphics.ctm.concat(matrix);
                self.local = self.local.concat(matrix);
                if !self.graphics.ctm.is_finite() || !self.local.is_finite() {
                    return self.refuse("non-finite current transformation matrix");
                }
            }
            "Do" => {
                self.chunk += 1;
                self.draw_xobject(&operation)?;
            }
            "BI" => self.inline_image(operation)?,
            "sh" => self.shading(&operation)?,
            "m" | "l" | "c" | "v" | "y" | "h" | "re" => self.path_segment(&operation)?,
            "W" | "W*" => {
                require_operands(&operation, 0, page_index)?;
                if self.geometry.pending_clip.is_some() {
                    return self
                        .refuse("path has more than one clipping operator before termination");
                }
                self.geometry.pending_clip = Some(if operation.operator == "W" {
                    ClipRule::NonZero
                } else {
                    ClipRule::EvenOdd
                });
            }
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" => {
                require_operands(&operation, 0, page_index)?;
                self.end_path(&operation.operator)?;
            }
            "Tf" | "Tc" | "Tw" | "Tz" | "TL" | "Tr" | "Ts" | "Tm" | "Td" | "TD" | "T*" | "Tj"
            | "TJ" | "'" | "\"" => {
                return self.refuse(format!(
                    "text operator {} appears outside BT..ET",
                    operation.operator
                ));
            }
            _ => self.state_operation(&operation)?,
        }
        Ok(())
    }

    /// Operators that may stand inside and outside a text object. Unknown ones
    /// and marks that say nothing about the page are left out, as in viewers.
    fn state_operation(&mut self, operation: &Operation) -> Result<()> {
        let document = self.document;
        let page_index = self.page_index;
        match operation.operator.as_str() {
            "w" => {
                let width = single_number(document, operation, page_index)?;
                if width < 0.0 {
                    return self.refuse("line width is negative");
                }
                self.graphics.line_width = width;
                Rc::make_mut(&mut self.paint).line_width = width;
            }
            "M" => {
                let limit = single_number(document, operation, page_index)?;
                if limit < 1.0 {
                    return self.refuse("miter limit is less than one");
                }
                self.graphics.miter_limit = limit;
                Rc::make_mut(&mut self.paint).miter_limit = limit;
            }
            "J" => {
                let cap = self.integer_operand(operation, 2)?;
                Rc::make_mut(&mut self.paint).line_cap = cap;
            }
            "j" => {
                let join = self.integer_operand(operation, 2)?;
                Rc::make_mut(&mut self.paint).line_join = join;
            }
            "d" => {
                let dash = dash_pattern(document, &operation.operands, page_index)?;
                Rc::make_mut(&mut self.paint).dash = Rc::new(dash);
            }
            "ri" => {
                let intent = self.name_operand(operation)?.to_vec();
                Rc::make_mut(&mut self.paint).intent = Rc::new(intent);
            }
            "i" => {
                let flatness = single_number(document, operation, page_index)?;
                Rc::make_mut(&mut self.paint).flatness = flatness;
            }
            "g" | "rg" | "k" | "cs" | "sc" | "scn" => {
                let colour = self.colour(operation, &self.paint.fill.clone())?;
                Rc::make_mut(&mut self.paint).fill = Rc::new(colour);
            }
            "G" | "RG" | "K" | "CS" | "SC" | "SCN" => {
                let colour = self.colour(operation, &self.paint.stroke.clone())?;
                Rc::make_mut(&mut self.paint).stroke = Rc::new(colour);
            }
            "gs" => self.settings(operation)?,
            "BMC" => {
                self.chunk += 1;
                validate_marked_tag(document, operation, page_index, 1)?;
                self.marked.push(None);
            }
            "BDC" => {
                self.chunk += 1;
                self.begin_marked_content(operation)?;
            }
            "DP" => {
                if let Some(properties) = operation.operands.last() {
                    self.describe(properties)?;
                }
            }
            "EMC" => {
                require_operands(operation, 0, page_index)?;
                self.chunk += 1;
                let floor = self.text.as_ref().map_or(0, |text| text.marked_depth);
                if self.marked.len() <= floor {
                    return self.refuse("marked-content EMC has no matching begin");
                }
                if let Some(Some(_)) = self.marked.pop() {
                    Rc::make_mut(&mut self.marked_scopes).pop();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn colour(&mut self, operation: &Operation, current: &Colour) -> Result<Colour> {
        let values = |count: usize| -> Result<Vec<f64>> {
            require_operands(operation, count, self.page_index)?;
            operation
                .operands
                .iter()
                .map(|value| number(self.document, value, self.page_index, "colour"))
                .collect()
        };
        let device = |operator: &'static str| -> Result<Colour> {
            let count = match operator {
                "g" => 1,
                "rg" => 3,
                _ => 4,
            };
            Ok(Colour::Device {
                operator,
                values: values(count)?,
            })
        };
        match operation.operator.as_str() {
            "g" | "G" => device("g"),
            "rg" | "RG" => device("rg"),
            "k" | "K" => device("k"),
            "cs" | "CS" => match self.name_operand(operation)? {
                b"DeviceGray" => Ok(Colour::device("g")),
                b"DeviceRGB" => Ok(Colour::device("rg")),
                b"DeviceCMYK" => Ok(Colour::device("k")),
                PATTERN => Ok(Colour::Pattern(None)),
                name => {
                    let space = self.resource(COLOR_SPACE, name)?;
                    if is_pattern_space(self.document, space.object()) {
                        return Ok(Colour::Pattern(None));
                    }
                    Ok(Colour::Space {
                        space,
                        values: Vec::new(),
                    })
                }
            },
            _ => {
                if let (Colour::Pattern(_), [Object::Name(name)]) =
                    (current, operation.operands.as_slice())
                {
                    return Ok(Colour::Pattern(Some(self.pattern(name)?)));
                }
                validate_pattern_color_operation(self.document, operation, self.page_index)?;
                match current {
                    Colour::Pattern(_) => self.refuse("a pattern colour has no pattern"),
                    Colour::Device { operator, .. } => device(operator),
                    Colour::Space { space, .. } => Ok(Colour::Space {
                        space: space.clone(),
                        values: values(operation.operands.len().min(64))?,
                    }),
                }
            }
        }
    }

    fn pattern(&mut self, name: &[u8]) -> Result<Pattern> {
        if let Some(pattern) = self.named_patterns.get(name) {
            return Ok(pattern.clone());
        }
        let resource = self.resource(PATTERN, name)?;
        let look = self.look_of_pattern(&resource)?;
        let pattern = Pattern { resource, look };
        self.named_patterns.insert(name.to_vec(), pattern.clone());
        Ok(pattern)
    }

    fn look_of_pattern(&mut self, resource: &Resource) -> Result<Look> {
        let document = self.document;
        let pattern = deref(document, resource.object())?;
        let Object::Stream(stream) = pattern else {
            let look = pattern.as_dict().ok().and_then(|dict| {
                let shading = dict.get(b"Shading").ok()?;
                let is_smooth = is_gradient(document, shading) || is_formula(document, shading);
                (!dict.has(b"ExtGState") && is_smooth).then_some(Look::Gradient)
            });
            return Ok(look.unwrap_or(Look::Picture));
        };
        let Some(id) = resource.id() else {
            return self.refuse("a tiling pattern is a direct object");
        };
        let graphics = GraphicsState {
            ctm: self.base,
            ..GraphicsState::default()
        };
        // One that cannot be read may show anything.
        let content = self.placed_content(id, stream, graphics);
        self.shared.budget.check(self.page_index)?;
        let Ok((content, place)) = content else {
            return Ok(Look::Picture);
        };
        if content.is_plain(place) {
            return Ok(Look::Faint);
        }
        let step = |key: &[u8]| {
            let step = stream.dict.get(key).ok()?;
            let step = number(document, step, self.page_index, "pattern step").ok()?;
            Some(step.abs() * content.scale)
        };
        Ok(match (step(b"XStep"), step(b"YStep")) {
            (Some(x), Some(y)) if x > 0.0 && y > 0.0 => Look::Tiles(x, y),
            _ => Look::Picture,
        })
    }

    /// Reads a form, pattern or mask that is placed by its own matrix and cut to
    /// its box. Gives that box on the page as well.
    fn placed_content(
        &mut self,
        id: ObjectId,
        stream: &Stream,
        mut graphics: GraphicsState,
    ) -> Result<(ContentList, BoxPts)> {
        let page_index = self.page_index;
        let (matrix, bbox) = self.placement(stream)?;
        graphics.ctm = graphics.ctm.concat(matrix);
        let bounds = transform_box(graphics.ctm, bbox, page_index)?;
        graphics.clip.intersect(Some(bounds), ClipRule::NonZero);
        Ok((self.form_content(id, stream, graphics)?, bounds))
    }

    /// The soft mask of some settings as it applies here.
    fn soft_mask(&mut self, settings: &Settings) -> Result<Option<SoftMask>> {
        let document = self.document;
        let mask = dictionary_of(document, settings.resource.object())
            .and_then(|dict| dictionary_of(document, dict.get(MASK).ok()?));
        let Some(mask) = mask else {
            return Ok(None);
        };
        let form = mask.get(b"G").and_then(Object::as_reference);
        let form = form.ok().and_then(|id| {
            let stream = document.get_object(id).ok()?.as_stream().ok()?;
            Some((id, stream))
        });
        let Some((form, stream)) = form else {
            return self.refuse("a soft mask has no form");
        };
        let graphics = GraphicsState {
            ctm: self.graphics.ctm,
            ..GraphicsState::default()
        };
        let (matrix, bbox) = self.placement(stream)?;
        let bounds = transform_box(graphics.ctm.concat(matrix), bbox, self.page_index)?;
        let content = self.placed_content(form, stream, graphics);
        self.shared.budget.check(self.page_index)?;
        let mut letters = Vec::new();
        if let Ok((content, _)) = &content {
            content.add_letters(&mut letters);
        }
        Ok(Some(SoftMask {
            letters: Rc::new(letters),
            form,
            place: self.local,
            bounds,
            plain: content.is_ok_and(|(content, place)| content.is_plain(place)),
        }))
    }

    /// The settings of the `ExtGState` called `name`.
    fn named_settings(&mut self, name: &[u8]) -> Result<Rc<Settings>> {
        if let Some(settings) = self.named_settings.get(name) {
            return Ok(Rc::clone(settings));
        }
        let page_index = self.page_index;
        let resource = self.resource(SETTINGS, name)?;
        let dict = deref(self.document, resource.object())?
            .as_dict()
            .map_err(|_| unsupported(page_index, "ExtGState resource is not a dictionary"))?;
        self.shared.take(Limit::Entries, dict.len())?;
        let lines = line_settings(self.document, dict, page_index)?;
        let mut entries = BTreeSet::new();
        for (key, value) in dict.iter() {
            match key.as_slice() {
                b"Type" | b"LW" | b"LC" | b"LJ" | b"ML" | b"D" | b"RI" | b"FL" => {}
                b"Font" => {
                    return self.refuse("ExtGState /Font is outside the safe redaction envelope");
                }
                MASK if !matches!(deref(self.document, value)?, Object::Name(name) if name == b"None")
                    && dictionary_of(self.document, value).is_none() =>
                {
                    return self.refuse("ExtGState /SMask is invalid");
                }
                _ => {
                    entries.insert(key.clone());
                }
            }
        }
        let settings = Rc::new(Settings {
            resource,
            entries: Rc::new(entries),
            lines,
            mask: None,
        });
        self.named_settings
            .insert(name.to_vec(), Rc::clone(&settings));
        Ok(settings)
    }

    fn settings(&mut self, operation: &Operation) -> Result<()> {
        let name = self.name_operand(operation)?;
        let mut settings = self.named_settings(name)?;
        if settings.choose_mask()
            && let Some(mask) = self.soft_mask(&settings)?
        {
            Rc::make_mut(&mut settings).mask = Some(mask);
        }
        settings.lines.apply(Rc::make_mut(&mut self.paint));
        self.graphics.line_width = self.paint.line_width;
        self.graphics.miter_limit = self.paint.miter_limit;
        if settings.entries.is_empty() {
            return Ok(());
        }

        // Settings that are already in force are not added again, and settings
        // that the new ones replace no longer apply.
        for scope in self.scopes.iter().rev() {
            let GraphicsScope::Settings(active) = scope else {
                continue;
            };
            if *active == settings {
                return Ok(());
            }
            if !active.entries.is_disjoint(&settings.entries) {
                break;
            }
        }
        let scopes = Rc::make_mut(&mut self.scopes);
        scopes.retain(|scope| {
            !matches!(scope, GraphicsScope::Settings(old) if old.entries.is_subset(&settings.entries))
        });
        self.push_scope(GraphicsScope::Settings(settings))
    }

    fn push_scope(&mut self, scope: GraphicsScope) -> Result<()> {
        if self.scopes.len() >= MAX_SCOPES {
            return self.refuse("too many clips or settings apply at the same time");
        }
        Rc::make_mut(&mut self.scopes).push(scope);
        Ok(())
    }

    fn begin_marked_content(&mut self, operation: &Operation) -> Result<()> {
        validate_marked_tag(self.document, operation, self.page_index, 2)?;
        let is_layer = deref(self.document, &operation.operands[0])?
            .as_name()
            .is_ok_and(|tag| tag == b"OC");
        let scope = match &operation.operands[1] {
            Object::Name(name) if is_layer => {
                Some(MarkedScope::Layer(self.resource(PROPERTIES, name)?))
            }
            _ if is_layer => None,
            properties => self.describe(properties)?.map(MarkedScope::ActualText),
        };
        if let Some(scope) = &scope {
            if self.marked_scopes.len() >= MAX_SCOPES {
                return self.refuse("marked content is nested too deeply");
            }
            Rc::make_mut(&mut self.marked_scopes).push(scope.clone());
        }
        self.marked.push(scope);
        Ok(())
    }

    /// Notes the texts in the properties of marked content. Gives the one that
    /// stands for its letters.
    fn describe(&mut self, properties: &Object) -> Result<Option<Rc<Vec<u8>>>> {
        let mut replacement = None;
        let mut texts = Vec::new();
        let mut size = 0;
        for (key, value) in self.marked_properties(properties).into_iter().flatten() {
            let value = deref(self.document, value)?;
            size += object_size(value);
            if let (b"ActualText", Object::String(text, _)) = (key.as_slice(), value) {
                size += text.len();
                let text = Rc::new(text.clone());
                replacement = Some(Rc::clone(&text));
                texts.push(text);
            } else {
                collect_texts(value, &mut texts);
            }
        }
        self.shared.take(Limit::Entries, size)?;
        self.described.append(&mut texts);
        Ok(replacement)
    }

    fn marked_properties<'o>(&self, object: &'o Object) -> Option<&'o Dictionary>
    where
        'a: 'o,
        's: 'o,
    {
        match object {
            Object::Name(name) => {
                let entry = resource_entry(
                    self.document,
                    self.resources,
                    PROPERTIES,
                    name,
                    self.page_index,
                )
                .ok()?;
                deref(self.document, entry).ok()?.as_dict().ok()
            }
            object => deref(self.document, object).ok()?.as_dict().ok(),
        }
    }

    // -- Paths --------------------------------------------------------------

    /// A point of a path in stream coordinates, rounded as it will be written:
    /// two clips that are written alike are one clip.
    fn stream_point(&self, x: f64, y: f64) -> Result<Point> {
        let (x, y) = self.local.point(x, y);
        let (x, y) = self.checked_point(x, y)?;
        Ok((round(x, self.shape_decimals), round(y, self.shape_decimals)))
    }

    fn checked_point(&self, x: f64, y: f64) -> Result<Point> {
        if !(x.abs() <= MAX_COORDINATE && y.abs() <= MAX_COORDINATE) {
            return self.refuse("coordinates exceed supported precision");
        }
        Ok((x, y))
    }

    fn path_segment(&mut self, operation: &Operation) -> Result<()> {
        let bounds = analyze_path_construction(
            self.document,
            operation,
            self.graphics.ctm,
            &mut self.geometry,
            self.page_index,
        )?;
        let ctm = self.graphics.ctm;
        let geometry = &mut self.geometry;
        geometry.stroke_scale_x = geometry.stroke_scale_x.max(ctm.a.abs() + ctm.c.abs());
        geometry.stroke_scale_y = geometry.stroke_scale_y.max(ctm.b.abs() + ctm.d.abs());
        if let Some(bounds) = bounds {
            geometry.bounds = Some(match geometry.bounds {
                Some(existing) => union_box(existing, bounds),
                None => bounds,
            });
        }

        let mut values = [0.0; 6];
        for (value, operand) in values.iter_mut().zip(&operation.operands) {
            *value = number(self.document, operand, self.page_index, "path")?;
        }
        let [x1, y1, x2, y2, x3, y3] = values;
        let first = self.stream_point(x1, y1)?;
        let mut added = Vec::with_capacity(5);
        match operation.operator.as_str() {
            "m" => added.push(Segment::Move(first)),
            "l" => added.push(Segment::Line(first)),
            "c" => added.push(Segment::Curve(
                first,
                self.stream_point(x2, y2)?,
                self.stream_point(x3, y3)?,
            )),
            "v" => added.push(Segment::CurveFromCurrent(first, self.stream_point(x2, y2)?)),
            "y" => added.push(Segment::CurveToEnd(first, self.stream_point(x2, y2)?)),
            "h" => added.push(Segment::Close),
            // `re`: x, y, width, height.
            _ if self.local.b == 0.0 && self.local.c == 0.0 => {
                let far = self.stream_point(x1 + x2, y1 + y2)?;
                let size = |near: f64, far: f64| round(far - near, self.shape_decimals);
                added.push(Segment::Rect(
                    first,
                    size(first.0, far.0),
                    size(first.1, far.1),
                ));
            }
            _ => added.extend([
                Segment::Move(first),
                Segment::Line(self.stream_point(x1 + x2, y1)?),
                Segment::Line(self.stream_point(x1 + x2, y1 + y2)?),
                Segment::Line(self.stream_point(x1, y1 + y2)?),
                Segment::Close,
            ]),
        }
        self.shared.take(Limit::PathSegments, added.len())?;
        self.shape.append(&mut added);
        Ok(())
    }

    /// Refuses to paint with a pattern that was never chosen.
    fn check_colours(&self, fills: bool, strokes: bool) -> Result<()> {
        let is_missing = |colour: &Colour| matches!(colour, Colour::Pattern(None));
        if fills && is_missing(&self.paint.fill) || strokes && is_missing(&self.paint.stroke) {
            return self.refuse("a pattern colour has no pattern");
        }
        Ok(())
    }

    fn end_path(&mut self, operator: &str) -> Result<()> {
        let geometry = std::mem::take(&mut self.geometry);
        let mut shape = std::mem::take(&mut self.shape);
        let clip = geometry.pending_clip;
        let operator = match operator {
            "S" => "S",
            "s" => "s",
            "f" | "F" => "f",
            "f*" => "f*",
            "B" => "B",
            "B*" => "B*",
            "b" => "b",
            "b*" => "b*",
            _ => "n",
        };
        if clip.is_some() && geometry.bounds.is_none() {
            return self.refuse("clipping path has no points");
        }
        if let Some(bounds) = geometry.bounds.filter(|_| operator != "n") {
            let strokes = !matches!(operator, "f" | "f*");
            self.check_colours(!matches!(operator, "S" | "s"), strokes)?;
            let bounds = if strokes {
                inflate_stroked_path_bounds(bounds, &self.graphics, &geometry, self.page_index)?
            } else {
                bounds
            };
            let mut context = self.context();
            let mut uneven = None;
            if strokes {
                match even_scale(self.local) {
                    Some(1.0) => {}
                    Some(scale) => context.state = Rc::new(self.paint.scaled(scale)),
                    None => {
                        let Matrix { a, b, c, d, .. } = self.local;
                        if inverse([a, b, c, d]).is_none() {
                            return self.refuse("a line is drawn in a flat coordinate system");
                        }
                        uneven = Some([a, b, c, d]);
                    }
                }
            }
            self.items.push(Item::Path(PathItem {
                context,
                shape: if clip.is_some() {
                    shape.clone()
                } else {
                    std::mem::take(&mut shape)
                },
                operator,
                uneven,
                bounds,
                visible: self.visible(bounds),
            }));
        }
        if let Some(rule) = clip {
            self.graphics.clip.intersect(geometry.bounds, rule);
            let scope = GraphicsScope::Clip(Rc::new(ClipPath { shape, rule }));
            // The same clip twice clips no more than once.
            if !self.scopes.contains(&scope) {
                self.push_scope(scope)?;
            }
        }
        Ok(())
    }

    // -- Images, shadings and forms -----------------------------------------

    fn inline_image(&mut self, operation: Operation) -> Result<()> {
        let stream = inline_image_stream(&operation, self.page_index)?;
        let stencil = is_stencil(self.document, &stream.dict);
        let space = [b"CS".as_slice(), b"ColorSpace"]
            .iter()
            .find_map(|key| stream.dict.get(key).ok()?.as_name().ok())
            .filter(|name| !is_device_space(name) && !stencil)
            .map(|name| self.resource(COLOR_SPACE, name))
            .transpose()?;
        self.image(ImageSource::Inline(operation, space), stencil)
    }

    fn image(&mut self, source: ImageSource, stencil: bool) -> Result<()> {
        self.check_colours(stencil, false)?;
        let bounds = transform_box(self.graphics.ctm, [0.0, 0.0, 1.0, 1.0], self.page_index)?;
        self.items.push(Item::Image(ImageItem {
            context: self.context(),
            source,
            matrix: self.local,
            stencil,
            bounds,
            visible: self.visible(bounds),
        }));
        Ok(())
    }

    fn shading(&mut self, operation: &Operation) -> Result<()> {
        let resource = {
            let name = self.name_operand(operation)?;
            self.resource(SHADING, name)?
        };
        if !matches!(
            deref(self.document, resource.object())?,
            Object::Dictionary(_) | Object::Stream(_)
        ) {
            return self.refuse("shading resource is neither a dictionary nor a stream");
        }
        self.items.push(Item::Shading(ShadingItem {
            context: self.context(),
            is_gradient: is_gradient(self.document, resource.object()),
            resource,
            matrix: self.local,
            visible: self
                .graphics
                .clip
                .conservative_bounds(self.shared.page_bounds),
        }));
        Ok(())
    }

    fn draw_xobject(&mut self, operation: &Operation) -> Result<()> {
        let page_index = self.page_index;
        let name = self.name_operand(operation)?;
        let resource = self.resource(XOBJECT, name)?;
        let Some(id) = resource.id() else {
            return self.refuse("XObject is a direct object");
        };
        let stream = self
            .document
            .get_object(id)
            .and_then(Object::as_stream)
            .map_err(|_| unsupported(page_index, "Do resource is not a stream"))?;
        let subtype = stream
            .dict
            .get(b"Subtype")
            .map_err(|_| unsupported(page_index, "XObject has no /Subtype"))?;
        match deref(self.document, subtype)?.as_name() {
            Ok(b"Image") => {
                let stencil = is_stencil(self.document, &stream.dict);
                self.image(ImageSource::XObject(resource), stencil)
            }
            Ok(b"Form") => self.form(resource, id, stream),
            _ => self.refuse("unsupported XObject subtype"),
        }
    }

    /// The matrix and the box of a form.
    fn placement(&self, stream: &Stream) -> Result<(Matrix, [f64; 4])> {
        let page_index = self.page_index;
        let array = |key: &str| -> Result<Option<&[Object]>> {
            let Ok(object) = stream.dict.get(key.as_bytes()) else {
                return Ok(None);
            };
            match deref(self.document, object)?.as_array() {
                Ok(array) => Ok(Some(array)),
                Err(_) => self.refuse(format!("Form XObject /{key} is not an array")),
            }
        };
        let Some(bbox) = array("BBox")? else {
            return self.refuse("Form XObject has no /BBox");
        };
        let bbox = number_array::<4>(self.document, bbox, page_index, "Form XObject /BBox")?;
        if bbox[0] == bbox[2] || bbox[1] == bbox[3] {
            return self.refuse("Form XObject /BBox is degenerate");
        }
        let matrix = match array("Matrix")? {
            Some(values) => {
                let [a, b, c, d, e, f] =
                    number_array::<6>(self.document, values, page_index, "Form XObject /Matrix")?;
                Matrix { a, b, c, d, e, f }
            }
            None => Matrix::IDENTITY,
        };
        Ok((matrix, bbox))
    }

    fn form(&mut self, resource: Resource, id: ObjectId, stream: &Stream) -> Result<()> {
        let page_index = self.page_index;
        let (matrix, bbox) = self.placement(stream)?;
        let mut graphics = self.graphics.clone();
        graphics.ctm = graphics.ctm.concat(matrix);
        let bounds = transform_box(graphics.ctm, bbox, page_index)?;
        if bounds.area() <= 0.0 {
            return self.refuse("Form XObject has a degenerate placed /BBox");
        }
        graphics.clip.intersect(Some(bounds), ClipRule::NonZero);
        let visible = graphics.clip.conservative_bounds(self.shared.page_bounds);

        let borrowed = borrowed_by_form(self.shared, id, stream);
        let is_pattern = |colour: &Colour| matches!(colour, Colour::Pattern(_));
        let takes_pattern = borrowed.keys & keys::FILL != 0 && is_pattern(&self.paint.fill)
            || borrowed.keys & keys::STROKE != 0 && is_pattern(&self.paint.stroke);
        let content = if takes_pattern {
            // It is placed in the coordinates of the page and not of the form.
            Err("a form takes a pattern from the page".to_string())
        } else {
            self.form_content(id, stream, graphics)
                .map_err(|error| error.to_string())
        };
        self.shared.budget.check(page_index)?;
        let mut reads = borrowed.keys & keys::ALL_PAINT;
        if borrowed.shows_in_inherited_mode && strokes_text(self.paint.text_mode) {
            reads |= keys::STROKING;
        }
        // LibreOffice ends some marks of a form on the page around it.
        let open_marks = content.as_ref().map_or(0, |content| content.open_marks);
        self.marked.extend(vec![None; open_marks]);
        let needs_rewrite = borrowed.resources
            || open_marks > 0
            || self.hands_on_text_state(borrowed.keys)
            || content.as_ref().is_ok_and(|content| {
                content
                    .items
                    .iter()
                    .any(|item| matches!(item, Item::Form(form) if form.needs_rewrite))
            });
        self.items.push(Item::Form(Box::new(FormItem {
            context: self.context(),
            resource,
            id,
            matrix: self.local,
            content,
            reads,
            needs_rewrite,
            rewrite: false,
            new_bbox: None,
            bounds,
            visible,
        })));
        Ok(())
    }

    /// Whether one of the text parameters in `borrowed` has a value here that a
    /// written page does not set.
    fn hands_on_text_state(&self, borrowed: Keys) -> bool {
        let text = &self.graphics.text;
        [
            (keys::TEXT_FONT, text.font.is_some()),
            (keys::CHAR_SPACING, text.char_spacing != 0.0),
            (keys::WORD_SPACING, text.word_spacing != 0.0),
            (keys::TEXT_SCALE, text.horizontal_scale != 1.0),
            (keys::LEADING, text.leading != 0.0),
            (keys::RISE, text.rise != 0.0),
        ]
        .iter()
        .any(|(key, set)| *set && borrowed & key != 0)
    }

    fn form_content(
        &mut self,
        id: ObjectId,
        stream: &Stream,
        graphics: GraphicsState,
    ) -> Result<ContentList> {
        if self.shared.form_stack.len() >= MAX_FORM_DEPTH {
            return self.refuse("Form XObject nesting exceeds 64 levels");
        }
        if self.shared.form_stack.contains(&id) {
            return self.refuse("cyclic Form XObject invocation cannot be rewritten safely");
        }
        let own = own_resources(self.document, &stream.dict);
        for dict in [self.resources, own].into_iter().flatten() {
            let size = resources_size(self.document, dict);
            self.shared.take(Limit::Entries, size)?;
        }
        let resources = merge_resources(self.document, self.resources, own, self.page_index)?;
        let operations = self.shared.stream_operations(stream, FORM_CONTENT)?;
        self.shared.form_stack.push(id);
        let paint = Rc::clone(&self.paint);
        let content = Reader::new(
            self.shared,
            Some(&resources),
            own.or(self.own_resources),
            graphics,
            paint,
        )
        .read(operations);
        self.shared.form_stack.pop();
        content
    }

    // -- Text ---------------------------------------------------------------

    fn text_operation(&mut self, operation: &Operation) -> Result<()> {
        let document = self.document;
        let page_index = self.page_index;
        let single = || single_number(document, operation, page_index);
        match operation.operator.as_str() {
            "BT" => return self.refuse("nested BT text object"),
            "ET" => {
                require_operands(operation, 0, page_index)?;
                return self.end_text();
            }
            "Tf" => {
                require_operands(operation, 2, page_index)?;
                let name = operation.operands[0]
                    .as_name()
                    .map_err(|_| unsupported(page_index, "Tf font operand is not a name"))?;
                let size = number(document, &operation.operands[1], page_index, "Tf font size")?;
                if size == 0.0 {
                    return self.refuse("Tf font size is zero");
                }
                self.font(name)?;
                let text = &self.graphics.text;
                if text.font.as_deref() != Some(name) || text.size != size {
                    self.chunk += 1;
                }
                self.graphics.text.font = Some(name.to_vec());
                self.graphics.text.size = size;
            }
            "Tc" => self.graphics.text.char_spacing = single()?,
            "Tw" => self.graphics.text.word_spacing = single()?,
            "Tz" => {
                let scale = single()? / 100.0;
                if scale == 0.0 {
                    return self.refuse("Tz horizontal scale is zero");
                }
                self.graphics.text.horizontal_scale = scale;
            }
            "TL" => self.graphics.text.leading = single()?,
            "Ts" => self.graphics.text.rise = single()?,
            "Tr" => {
                let mode = self.integer_operand(operation, 7)?;
                self.graphics.text.rendering_mode = mode;
                Rc::make_mut(&mut self.paint).text_mode = mode;
            }
            "Tm" => {
                let matrix = operation_matrix(document, operation, page_index)?;
                self.set_line(matrix);
            }
            "Td" | "TD" => {
                let [x, y] = two_numbers(document, operation, page_index)?;
                if operation.operator == "TD" {
                    self.graphics.text.leading = -y;
                }
                self.move_line(x, y);
            }
            "T*" => {
                require_operands(operation, 0, page_index)?;
                self.next_line();
            }
            "Tj" => {
                require_operands(operation, 1, page_index)?;
                self.show_operand(&operation.operands[0])?;
            }
            "'" => {
                require_operands(operation, 1, page_index)?;
                self.next_line();
                self.show_operand(&operation.operands[0])?;
            }
            "\"" => {
                require_operands(operation, 3, page_index)?;
                let spacing = |index: usize| {
                    number(
                        document,
                        &operation.operands[index],
                        page_index,
                        "\" spacing",
                    )
                };
                self.graphics.text.word_spacing = spacing(0)?;
                self.graphics.text.char_spacing = spacing(1)?;
                self.next_line();
                self.show_operand(&operation.operands[2])?;
            }
            "TJ" => {
                require_operands(operation, 1, page_index)?;
                let Ok(array) = operation.operands[0].as_array() else {
                    return self.refuse("TJ operand is not an array");
                };
                if array.len() > MAX_TJ_ITEMS {
                    return self.refuse("TJ array exceeds safe analysis complexity limits");
                }
                for item in array {
                    match deref(document, item)? {
                        Object::String(bytes, _) => self.show(bytes)?,
                        Object::Integer(_) | Object::Real(_) => {
                            let adjustment = number(document, item, page_index, "TJ adjustment")?;
                            self.adjust(adjustment)?;
                        }
                        _ => {
                            return self.refuse("TJ array contains a non-string, non-number item");
                        }
                    }
                }
            }
            "q" | "Q" | "cm" | "Do" | "BI" | "sh" | "m" | "l" | "c" | "v" | "y" | "h" | "re"
            | "W" | "W*" | "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" => {
                return self.refuse(format!(
                    "graphics operator {} inside BT..ET is outside the safe redaction envelope",
                    operation.operator
                ));
            }
            _ => self.state_operation(operation)?,
        }
        Ok(())
    }

    fn end_text(&mut self) -> Result<()> {
        let Some(text) = self.text.take() else {
            return Ok(());
        };
        if self.marked.len() != text.marked_depth {
            return self.refuse("marked-content scope crosses a BT..ET boundary");
        }
        if !text.clip.is_empty() {
            let letters = Rc::new(text.clip);
            self.items
                .push(Item::TextClip(self.context(), Rc::clone(&letters)));
            self.push_scope(GraphicsScope::TextClip(letters))?;
        }
        Ok(())
    }

    fn set_line(&mut self, matrix: Matrix) {
        if let Some(text) = &mut self.text {
            text.line_matrix = matrix;
            text.matrix = matrix;
        }
    }

    fn move_line(&mut self, x: f64, y: f64) {
        if let Some(text) = &self.text {
            self.set_line(text.line_matrix.concat(Matrix::translation(x, y)));
        }
    }

    fn next_line(&mut self) {
        self.move_line(0.0, -self.graphics.text.leading);
    }

    fn current_font(&mut self) -> Result<Rc<Font>> {
        let Some(name) = self.graphics.text.font.take() else {
            return self.refuse("text-show operation has no selected font");
        };
        let font = self.font(&name);
        self.graphics.text.font = Some(name);
        font
    }

    fn font(&mut self, name: &[u8]) -> Result<Rc<Font>> {
        if let Some(font) = self.named_fonts.get(name) {
            return Ok(Rc::clone(font));
        }
        let resource = self.resource(FONT, name)?;
        let known = resource
            .id()
            .and_then(|id| self.shared.fonts.get(&id).cloned());
        let font = match known {
            Some(Some(font)) => font,
            Some(None) => return self.refuse("font cannot be read"),
            None => {
                let id = resource.id();
                let font = read_font(self.shared, resource).map(Rc::new);
                if let Some(id) = id {
                    self.shared.fonts.insert(id, font.as_ref().ok().cloned());
                }
                font?
            }
        };
        self.named_fonts.insert(name.to_vec(), Rc::clone(&font));
        Ok(font)
    }

    fn adjust(&mut self, adjustment: f64) -> Result<()> {
        let mode = self.current_font()?.metrics.writing_mode();
        let step = tj_translation(&self.graphics.text, mode, adjustment);
        if let Some(text) = &mut self.text {
            text.matrix = text.matrix.concat(step);
        }
        Ok(())
    }

    fn show_operand(&mut self, operand: &Object) -> Result<()> {
        match operand.as_str() {
            Ok(bytes) => self.show(bytes),
            Err(_) => self.refuse("text-show operand is not a string"),
        }
    }

    fn show(&mut self, bytes: &[u8]) -> Result<()> {
        let page_index = self.page_index;
        let font = self.current_font()?;
        let Some(text) = &mut self.text else {
            return self.refuse("text is shown outside BT..ET");
        };
        text.shown_bytes = text.shown_bytes.saturating_add(bytes.len());
        text.shows += 1;
        if text.shown_bytes > MAX_TEXT_BYTES_PER_OBJECT || text.shows > MAX_TEXT_SHOWS_PER_OBJECT {
            return self.refuse("text object exceeds safe analysis complexity limits");
        }
        if bytes.is_empty() {
            return Ok(());
        }

        let mode = self.graphics.text.rendering_mode;
        let strokes = strokes_text(mode);
        self.check_colours(fills_text(mode), strokes)?;
        let Some(text) = &mut self.text else {
            return self.refuse("text is shown outside BT..ET");
        };
        let style = &self.graphics.text;
        let mut context = Context {
            marked: Rc::clone(&self.marked_scopes),
            scopes: Rc::clone(&self.scopes),
            state: Rc::clone(&self.paint),
        };
        if strokes {
            match even_scale(self.local) {
                Some(1.0) => {}
                Some(scale) => context.state = Rc::new(self.paint.scaled(scale)),
                None => {
                    return self.refuse("outlined text is scaled differently in each direction");
                }
            }
        }
        // Horizontal scaling and rise become part of the text matrix.
        let place = |matrix: Matrix, rise: f64| {
            matrix.concat(Matrix {
                a: style.horizontal_scale,
                f: rise,
                ..Matrix::IDENTITY
            })
        };
        let to_stream = |matrix: Matrix| place(self.local.concat(matrix), style.rise);
        let Matrix { a, b, c, d, .. } = to_stream(text.matrix);
        let run = Rc::new(TextRun {
            size: style.size,
            linear: [a, b, c, d],
            vertical: font.metrics.writing_mode() == WritingMode::Vertical,
            line: TextLine::new(self.graphics.ctm.concat(text.matrix), style, &font.metrics),
            rise: {
                let turn = self.graphics.ctm.concat(text.matrix);
                (turn.c * style.rise, turn.d * style.rise)
            },
            font: Rc::clone(&font),
            context,
            chunk: self.chunk,
        });
        let vertical = run.vertical;
        let budget = &mut self.shared.budget;
        let ctm = self.graphics.ctm;
        let to_clip = style.rendering_mode >= 4;
        font.metrics.for_each_code(bytes, page_index, |decoded| {
            budget.take(Limit::Glyphs, 1, page_index)?;
            let cell = glyph_cell(&decoded, style, page_index)?;
            let transform = ctm.concat(text.matrix);
            let mut bounds = transform_glyph_box(transform, cell.local_box, page_index)?;
            if strokes {
                bounds = inflate_stroked_text_bounds(bounds, &self.graphics, page_index)?;
            }
            let turned = (!strokes && !is_upright(transform)).then(|| {
                let [left, bottom, right, top] = cell.local_box;
                let corners = [(left, bottom), (right, bottom), (right, top), (left, top)];
                Box::new(corners.map(|(x, y)| transform.point(x, y)))
            });
            let placed = to_stream(text.matrix);
            if !placed.is_finite()
                || placed.e.abs() > MAX_COORDINATE
                || placed.f.abs() > MAX_COORDINATE
            {
                return Err(unsupported(
                    page_index,
                    "coordinates exceed supported precision",
                ));
            }
            let advance = cell.plain_milli / 1000.0 * style.size;
            let cell_end = if vertical {
                (0.0, advance)
            } else {
                (advance * style.horizontal_scale, 0.0)
            };
            let shown = &bytes[decoded.start..decoded.end];
            let mut code = [0; 4];
            code[..shown.len()].copy_from_slice(shown);
            let glyph = Glyph {
                run: Rc::clone(&run),
                code,
                code_len: shown.len() as u8,
                pen: (placed.e, placed.f),
                advance,
                start: transform.point(0.0, 0.0),
                end: transform.point(cell_end.0, cell_end.1),
                after: transform.point(cell.step_x, cell.step_y),
                bounds,
                turned,
                visible: visible_letter_bounds(bounds, self.graphics.clip, self.shared.page_bounds),
                own_outline: cell.own_outline,
                piece: 0,
            };
            if to_clip {
                text.clip.push(glyph);
            } else {
                self.items.push(Item::Glyph(glyph));
            }
            text.matrix = text
                .matrix
                .concat(Matrix::translation(cell.step_x, cell.step_y));
            Ok(())
        })
    }
}

/// Adds the text strings in `object`, references in it left alone.
fn collect_texts(object: &Object, texts: &mut Vec<Rc<Vec<u8>>>) {
    match object {
        Object::String(text, _) => texts.push(Rc::new(text.clone())),
        Object::Array(items) => items.iter().for_each(|item| collect_texts(item, texts)),
        Object::Dictionary(dict) => dict
            .iter()
            .for_each(|(_, value)| collect_texts(value, texts)),
        _ => {}
    }
}

pub(crate) fn strokes_text(mode: i64) -> bool {
    matches!(mode, 1 | 2 | 5 | 6)
}

pub(crate) fn fills_text(mode: i64) -> bool {
    matches!(mode, 0 | 2 | 4 | 6)
}

/// The scale of a transformation that is the same in every direction.
fn even_scale(matrix: Matrix) -> Option<f64> {
    let Matrix { a, b, c, d, .. } = matrix;
    let (x, y) = (a.hypot(b), c.hypot(d));
    let largest = x.max(y);
    if largest == 0.0
        || (x - y).abs() > EVEN_SCALE * largest
        || (a * c + b * d).abs() > EVEN_SCALE * largest * largest
    {
        return None;
    }
    // A scale of one but for rounding is one: the numbers stay as they are.
    Some(if (x - 1.0).abs() < 1e-6 { 1.0 } else { x })
}

/// The digits before the decimal point; zero or less below one.
pub(crate) fn digits(value: f64) -> i32 {
    let value = value.abs();
    if value > 0.0 && value.is_finite() {
        // Just below a power of ten counts as that power: 0.9999999 is 1.
        ((value * (1.0 + 1e-6)).log10().floor() as i32 + 1).clamp(-12, 12)
    } else {
        0
    }
}

/// How many decimals more a point needs in content drawn `scale` times as large.
fn more_decimals(scale: f64) -> i32 {
    if scale > 1.0 && scale.is_finite() {
        ((scale * (1.0 - 1e-6)).log10().ceil() as i32).clamp(0, 9)
    } else {
        0
    }
}

pub(crate) fn round(value: f64, decimals: i32) -> f64 {
    let unit = 10f64.powi(decimals.clamp(0, 12));
    let scaled = value * unit;
    // A sum that ends just below or above a half is that half: the order of
    // its parts must not show.
    let rounded = (scaled + scaled.signum() * 1e-6).round() / unit;
    if rounded.is_finite() { rounded } else { value }
}

/// The inverse of `[a, b, c, d]`, unless it is flat.
pub(crate) fn inverse([a, b, c, d]: [f64; 4]) -> Option<[f64; 4]> {
    let determinant = a * d - b * c;
    let size = a.hypot(b).max(c.hypot(d));
    if determinant.is_nan() || determinant.abs() <= 1e-9 * size * size {
        return None;
    }
    let result = [
        d / determinant,
        -b / determinant,
        -c / determinant,
        a / determinant,
    ];
    result
        .iter()
        .all(|value| value.is_finite())
        .then_some(result)
}

pub(crate) fn dictionary_of<'d>(
    document: &'d Document,
    object: &'d Object,
) -> Option<&'d Dictionary> {
    match deref(document, object).ok()? {
        Object::Dictionary(dict) => Some(dict),
        Object::Stream(stream) => Some(&stream.dict),
        _ => None,
    }
}

/// The type of a shading that has no box of its own.
fn shading_type(document: &Document, shading: &Object) -> Option<i64> {
    let dict = dictionary_of(document, shading).filter(|dict| !dict.has(b"BBox"))?;
    let kind = dict.get(b"ShadingType").ok()?;
    deref(document, kind).ok()?.as_i64().ok()
}

/// Whether a shading is a plain change of colour along a line or circle. The
/// other kinds can draw letters.
fn is_gradient(document: &Document, shading: &Object) -> bool {
    matches!(shading_type(document, shading), Some(2 | 3))
}

/// Whether a shading has its colours from a formula, as browsers write gradients
/// that repeat.
fn is_formula(document: &Document, shading: &Object) -> bool {
    shading_type(document, shading) == Some(1)
        && dictionary_of(document, shading)
            .and_then(|dict| dictionary_of(document, dict.get(b"Function").ok()?))
            .and_then(|function| function.get(b"FunctionType").ok()?.as_i64().ok())
            == Some(4)
}

/// Whether a named colour space is that of patterns with their own colours.
fn is_pattern_space(document: &Document, space: &Object) -> bool {
    match deref(document, space) {
        Ok(Object::Name(name)) => name == PATTERN,
        Ok(Object::Array(items)) => {
            matches!(items.as_slice(), [name] if deref(document, name)
                .is_ok_and(|name| name.as_name().ok() == Some(PATTERN)))
        }
        _ => false,
    }
}

fn is_stencil(document: &Document, dict: &Dictionary) -> bool {
    [b"ImageMask".as_slice(), b"IM"].iter().any(|key| {
        dict.get(key)
            .ok()
            .and_then(|value| deref(document, value).ok())
            .and_then(|value| value.as_bool().ok())
            == Some(true)
    })
}

/// The operands of `d` or the two entries of `/D`.
fn dash_pattern(
    document: &Document,
    operands: &[Object],
    page_index: u32,
) -> Result<(Vec<f64>, f64)> {
    let malformed = || unsupported(page_index, "dash pattern is malformed");
    let [dashes, phase] = operands else {
        return Err(malformed());
    };
    let dashes = deref(document, dashes)?
        .as_array()
        .map_err(|_| malformed())?;
    if dashes.len() > 1_000 {
        return Err(malformed());
    }
    let dashes = dashes
        .iter()
        .map(|dash| number(document, dash, page_index, "dash length"))
        .collect::<Result<Vec<_>>>()?;
    Ok((dashes, number(document, phase, page_index, "dash phase")?))
}

fn line_settings(document: &Document, dict: &Dictionary, page_index: u32) -> Result<LineSettings> {
    let mut settings = LineSettings::default();
    let malformed = |key: &[u8]| {
        unsupported(
            page_index,
            format!("ExtGState /{} is invalid", String::from_utf8_lossy(key)),
        )
    };
    for (key, value) in dict.iter() {
        let key = key.as_slice();
        let state = &mut settings.state;
        let number_from = |smallest: f64| match number(document, value, page_index, "ExtGState") {
            Ok(value) if value >= smallest => Ok(value),
            _ => Err(malformed(key)),
        };
        settings.keys |= match key {
            b"LW" => {
                state.line_width = number_from(0.0)?;
                keys::LINE_WIDTH
            }
            b"ML" => {
                state.miter_limit = number_from(1.0)?;
                keys::MITER_LIMIT
            }
            b"FL" => {
                state.flatness = number_from(0.0)?;
                keys::FLATNESS
            }
            b"LC" | b"LJ" => {
                let style = match deref(document, value)?.as_i64() {
                    Ok(style @ 0..=2) => style,
                    _ => return Err(malformed(key)),
                };
                if key == b"LC" {
                    state.line_cap = style;
                    keys::LINE_CAP
                } else {
                    state.line_join = style;
                    keys::LINE_JOIN
                }
            }
            b"D" => {
                let operands = deref(document, value)?
                    .as_array()
                    .map_err(|_| malformed(key))?;
                state.dash = Rc::new(dash_pattern(document, operands, page_index)?);
                keys::DASH
            }
            b"RI" => {
                let intent = deref(document, value)?
                    .as_name()
                    .map_err(|_| malformed(key))?;
                state.intent = Rc::new(intent.to_vec());
                keys::INTENT
            }
            _ => 0,
        };
    }
    Ok(settings)
}

/// How many parts a direct object has, long strings counted by their length.
pub(crate) fn object_size(object: &Object) -> usize {
    1 + match object {
        Object::String(bytes, _) | Object::Name(bytes) => bytes.len() / 32,
        Object::Array(items) => items.iter().map(object_size).sum(),
        Object::Dictionary(dict) => dict.iter().map(|(_, value)| object_size(value)).sum(),
        Object::Stream(stream) => stream.content.len() / 32,
        _ => 0,
    }
}

/// How many parts are copied when a resource dictionary is merged.
fn resources_size(document: &Document, resources: &Dictionary) -> usize {
    resources
        .iter()
        .map(|(_, category)| deref(document, category).map_or(1, object_size))
        .sum()
}

fn own_resources<'d>(document: &'d Document, dict: &'d Dictionary) -> Option<&'d Dictionary> {
    let resources = dict.get(b"Resources").ok()?;
    deref(document, resources).ok()?.as_dict().ok()
}

fn read_font(shared: &mut Shared<'_>, resource: Resource) -> Result<Font> {
    let document = shared.document;
    let size = font_data_bytes(document, resource.object());
    shared.take(
        Limit::FontBytes,
        usize::try_from(size).unwrap_or(usize::MAX),
    )?;
    let metrics = parse_font(document, resource.object(), shared.page_index)?;
    let mut procedures_read = None;
    if metrics.is_type3() {
        let borrowed = borrowed_by_glyphs(shared, resource.object())?;
        // Its names would no longer lead to the same things.
        if borrowed.resources {
            return shared.refuse("a Type 3 font uses the resources of the page");
        }
        procedures_read = Some(borrowed.keys & keys::ALL_PAINT);
    }
    Ok(Font {
        resource,
        metrics,
        procedures_read,
        text: OnceCell::new(),
    })
}

// ---------------------------------------------------------------------------
// What a stream takes from the place it is drawn in
// ---------------------------------------------------------------------------

/// What a form or glyph procedure uses without setting it itself.
#[derive(Debug, Clone, Copy, Default)]
struct Borrowed {
    keys: Keys,
    /// It shows text without choosing the rendering mode.
    shows_in_inherited_mode: bool,
    /// It names a resource that is not in its own `/Resources`.
    resources: bool,
}

impl Borrowed {
    /// Adds what a stream drawn inside this one borrows, where `set` is what
    /// this one has set before.
    fn add(&mut self, inner: Self, set: Keys) {
        self.keys |= inner.keys & !set;
        self.shows_in_inherited_mode |= inner.shows_in_inherited_mode && set & keys::TEXT_MODE == 0;
        self.resources |= inner.resources;
    }
}

fn borrowed_by_form(shared: &mut Shared<'_>, id: ObjectId, stream: &Stream) -> Borrowed {
    if let Some(borrowed) = shared.borrowed.get(&id) {
        return *borrowed;
    }
    let resources = own_resources(shared.document, &stream.dict);
    // Also the answer for a form that draws itself or cannot be decoded.
    let unknown = Borrowed {
        keys: keys::ALL_PAINT,
        shows_in_inherited_mode: true,
        resources: resources.is_none(),
    };
    shared.borrowed.insert(id, unknown);
    if shared.borrowed.len() > 100_000 || shared.form_stack.len() >= MAX_FORM_DEPTH {
        return unknown;
    }
    let Ok(operations) = shared.stream_operations(stream, FORM_CONTENT) else {
        return unknown;
    };
    shared.form_stack.push(id);
    let borrowed = borrowed_by(shared, &operations, resources);
    shared.form_stack.pop();
    shared.borrowed.insert(id, borrowed);
    borrowed
}

fn borrowed_by_glyphs(shared: &mut Shared<'_>, font: &Object) -> Result<Borrowed> {
    let document = shared.document;
    let page_index = shared.page_index;
    let malformed = || unsupported(page_index, "Type3 font is malformed");
    let font = deref(document, font)?.as_dict().map_err(|_| malformed())?;
    let resources = own_resources(document, font);
    let procedures = deref(document, font.get(b"CharProcs").map_err(|_| malformed())?)?
        .as_dict()
        .map_err(|_| malformed())?;
    let mut borrowed = Borrowed::default();
    for (_, procedure) in procedures.iter() {
        let Object::Stream(stream) = deref(document, procedure)? else {
            return Err(malformed());
        };
        let operations = shared.stream_operations(stream, GLYPH_PROCEDURE)?;
        borrowed.add(borrowed_by(shared, &operations, resources), 0);
    }
    Ok(borrowed)
}

fn borrowed_by(
    shared: &mut Shared<'_>,
    operations: &[Operation],
    resources: Option<&Dictionary>,
) -> Borrowed {
    let document = shared.document;
    let mut borrowed = Borrowed::default();
    let mut set: Keys = 0;
    let mut mode = None;
    let mut type3 = false;
    let mut stack = Vec::new();
    for operation in operations {
        let name = operation
            .operands
            .iter()
            .rev()
            .find_map(|operand| operand.as_name().ok());
        // An entry of the stream's own resources; anything else is borrowed.
        let mut own = |category: &[u8]| {
            let entry = name.and_then(|name| {
                let entries = deref(document, resources?.get(category).ok()?).ok()?;
                deref(document, entries.as_dict().ok()?.get(name).ok()?).ok()
            });
            borrowed.resources |= entry.is_none();
            entry
        };
        let mut uses: Keys = 0;
        let mut sets: Keys = 0;
        match operation.operator.as_str() {
            "q" => stack.push((set, mode, type3)),
            "Q" => (set, mode, type3) = stack.pop().unwrap_or((0, None, false)),
            "f" | "F" | "f*" => uses = keys::FILLING,
            "S" | "s" => uses = keys::STROKING,
            "B" | "B*" | "b" | "b*" => uses = keys::FILLING | keys::STROKING,
            "g" | "rg" | "k" => sets = keys::FILL,
            "G" | "RG" | "K" => sets = keys::STROKE,
            "cs" | "CS" => {
                if !matches!(
                    name,
                    Some(b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK" | b"Pattern")
                ) {
                    own(COLOR_SPACE);
                }
                sets = if operation.operator == "cs" {
                    keys::FILL
                } else {
                    keys::STROKE
                };
            }
            "sc" | "scn" | "SC" | "SCN" => {
                if name.is_some() {
                    own(b"Pattern");
                }
                // The numbers belong to the current colour space.
                uses = if operation.operator.starts_with('s') {
                    keys::FILL
                } else {
                    keys::STROKE
                };
                sets = uses;
            }
            "w" => sets = keys::LINE_WIDTH,
            "J" => sets = keys::LINE_CAP,
            "j" => sets = keys::LINE_JOIN,
            "M" => sets = keys::MITER_LIMIT,
            "d" => sets = keys::DASH,
            "ri" => sets = keys::INTENT,
            "i" => sets = keys::FLATNESS,
            "gs" => {
                if let Some(dict) = own(SETTINGS).and_then(|object| object.as_dict().ok())
                    && let Ok(lines) = line_settings(document, dict, 0)
                {
                    sets = lines.keys;
                }
            }
            "sh" => {
                own(SHADING);
                uses = keys::INTENT;
            }
            "BDC" | "DP" if matches!(operation.operands.last(), Some(Object::Name(_))) => {
                own(PROPERTIES);
            }
            "BI" => uses = keys::FILL | keys::INTENT,
            "Do" => {
                if let Some(Object::Stream(stream)) = own(XOBJECT) {
                    let is_form = stream
                        .dict
                        .get(b"Subtype")
                        .is_ok_and(|subtype| subtype.as_name().ok() == Some(b"Form"));
                    let id = name.and_then(|name| {
                        let entries = deref(document, resources?.get(XOBJECT).ok()?).ok()?;
                        entries.as_dict().ok()?.get(name).ok()?.as_reference().ok()
                    });
                    match id {
                        Some(id) if is_form => {
                            let inner = borrowed_by_form(shared, id, stream);
                            borrowed.add(inner, set);
                        }
                        _ if is_stencil(document, &stream.dict) => {
                            uses = keys::FILL | keys::INTENT;
                        }
                        _ => uses = keys::INTENT,
                    }
                }
            }
            "Tf" => {
                type3 = own(FONT)
                    .and_then(|font| font.as_dict().ok()?.get(b"Subtype").ok()?.as_name().ok())
                    == Some(b"Type3");
                sets = keys::TEXT_FONT;
            }
            "Tc" => sets = keys::CHAR_SPACING,
            "Tw" => sets = keys::WORD_SPACING,
            "Tz" => sets = keys::TEXT_SCALE,
            "Ts" => sets = keys::RISE,
            "TL" | "TD" => sets = keys::LEADING,
            "T*" => uses = keys::LEADING,
            "Tr" => {
                mode = operation
                    .operands
                    .first()
                    .and_then(|mode| mode.as_i64().ok());
                sets = keys::TEXT_MODE;
            }
            "Tj" | "TJ" | "'" | "\"" => {
                uses = keys::SHOWING | keys::FILLING;
                match mode {
                    Some(mode) if strokes_text(mode) => uses |= keys::STROKING,
                    Some(_) => {}
                    None => borrowed.shows_in_inherited_mode = true,
                }
                if type3 {
                    uses |= keys::ALL_PAINT;
                }
                if matches!(operation.operator.as_str(), "'" | "\"") {
                    uses |= keys::LEADING;
                }
                if operation.operator == "\"" {
                    uses &= !(keys::WORD_SPACING | keys::CHAR_SPACING);
                    sets = keys::WORD_SPACING | keys::CHAR_SPACING;
                }
            }
            _ => {}
        }
        borrowed.keys |= uses & !set;
        set |= sets;
    }
    borrowed
}
