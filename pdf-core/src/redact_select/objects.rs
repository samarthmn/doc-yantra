//! Chooses what becomes of paths, pictures, shadings, forms and clips.
//!
//! - A picture goes when any part of it is in an area, also a hidden one.
//! - A path goes when its outline runs through an area or lies in one. One that
//!   surrounds the area is a background or border and stays, and so do plain
//!   boxes and rules that the area only cuts, when they are black, hide text or
//!   have text on them. A gradient is judged by the box it is clipped to.
//! - A clip that is no plain box and runs through an area takes everything
//!   under it with it, and so does a soft mask that is a picture. A path in a
//!   pattern that shows something once goes like a picture.
//! - Text that something opaque in an area hid goes too: nothing that a reader
//!   could not see before may show up.
//! - A picture that has text on it leaves a grey box, so that the text can
//!   still be read.
//! - Underlines, highlights and clips that end behind the bar of a removed text
//!   would say where a word ended. They are cut back to the end of the bar, and
//!   an old black box is drawn on to it. A gap in an underline behind a bar,
//!   where a letter crossed it, is closed.
//! - What ends in an area would say where, although black hides it. Backgrounds,
//!   black boxes, clips and forms that stay end where the area starts.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use lopdf::{Document, Object, Stream};

use super::pictures::RemovedPicture;
use super::{Fate, FormPlace, INVISIBLE, Survey};
use crate::error::Result;
use crate::page_images::{ImageOpacity, image_opacity};
use crate::page_visibility::mask_samples;
use crate::redact_bars::{Bar, MOVED, Rows};
use crate::redact_ir::{
    ClipPath, Colour, ContentList, Context, FormItem, Glyph, GraphicsScope, ImageItem, ImageSource,
    Item, Look, MarkedScope, PathItem, Point, Resource, SHAPE_DECIMALS, Segment, ShadingItem,
    dictionary_of, round,
};
use crate::redact_pure::{
    ClipRule, Matrix, deref, image_objects, inline_image_stream, number, unsupported,
};
use crate::redact_shapes::{
    Area, Fill, Meeting, area_of, around, box_of, common, common_hull, contours, fills_its_box,
    for_each_point, grown, has_point, holds, inverted, is_black, is_empty, is_light, is_upright,
    meeting, only_contour, outline_meets, plain_box, plain_line, reach, rectangle, rgb,
    runs_clockwise,
};
use crate::redact_types::{BoxPts, RedactionObjectKind};

/// Something this opaque hides what is under it, and something this opaque is a
/// background for the text on it.
pub(super) const HIDING: f64 = 0.7;
const SHADING: f64 = 0.2;
/// Text at least this light needs something behind it.
const LIGHT_TEXT: f64 = 0.6;
/// Things that are repeated this often on a shape show themselves elsewhere too.
const REPEATED: f64 = 4.0;
/// Most of the page that something unreadable may take with it.
const LARGEST_UNREAD: f32 = 0.1;
/// How far lines reach beyond half their width at square ends and corners.
const PEN_CORNER: f64 = 1.5;
/// Lines that reach no further to each side, in points, hide no letters.
pub(super) const THIN_LINE: f64 = 0.5;
/// Of the points a letter is tested at, how many make up most of it.
const POINTS: usize = 9;
const MOST: u32 = 5;
/// This many letters on a shape make it a background.
const BACKGROUND: usize = 3;
/// A clip that fills this share of its box is written as that box, and so is a
/// background that ends in an area and fills this share: one with round corners
/// or ends.
const NEARLY_A_BOX: f64 = 0.95;
const ROUNDED_BOX: f64 = 0.75;
/// A gap in a clip that is no wider or no higher than this, in points, can be
/// one in an underline, where a letter crosses it.
const NARROW_GAP: f64 = 8.0;
/// Marks for emphasis are letters this small beside those of the text, or drawn
/// things this small in font sizes.
const SMALL_LETTER: f64 = 0.65;
const SMALL_MARK: f64 = 0.4;
/// They all are this close to one height, in font sizes, and to the middle of a
/// letter each when all are moved by one step.
const SAME_HEIGHT: f64 = 0.08;
const ON_MIDDLE: f64 = 0.06;
/// Not each of ten has to be: a letter can be made of several.
const OF_TEN: usize = 7;
/// Marks that stand on the letters of two lines are those of the text that stays
/// only when it is nearer by this many font sizes.
const NEARER: f64 = 0.25;
/// Two letters are drawn this much closer together at most, or further apart, in
/// font sizes, than their widths say. A mark can be on the middle of either.
const CLOSER: f64 = 0.25;
const APART: f64 = 0.1;
/// Letters this close to one width and one distance, in font sizes, are on a
/// grid.
const SAME_WIDTH: f64 = 0.02;
/// Edges this close, in points, are one.
const SAME_EDGE: f64 = 0.01;
/// Most steps spent on one page to compare its shapes, areas and letters.
pub(super) const MAX_STEPS: usize = 200_000_000;
/// Most edges of filled shapes that are kept to test letters against.
const MAX_EDGES: usize = 2_000_000;
/// Most mask samples read for one page.
const MAX_MASK_SAMPLES: u64 = 64_000_000;

/// What is left to spend on one page.
pub(super) struct Budget {
    steps: usize,
    edges: usize,
    samples: u64,
}

impl Budget {
    pub(super) fn new() -> Self {
        Self {
            steps: MAX_STEPS,
            edges: MAX_EDGES,
            samples: MAX_MASK_SAMPLES,
        }
    }
}

/// What becomes of an item that is no letter.
#[derive(Debug)]
pub(super) enum Action {
    Stays,
    Goes,
    Becomes(Box<PathItem>),
}

/// The coordinates of a page or form.
#[derive(Clone, Copy)]
struct Grid {
    base: Matrix,
    decimals: i32,
}

/// An item that is no letter, or a form that is read.
pub(super) struct Thing<'a> {
    pub(super) item: &'a Item,
    form: usize,
    grid: Grid,
    /// The box that plain clips leave.
    clip: Option<Area>,
    visible: Option<BoxPts>,
    /// How many letters were drawn before it.
    before: usize,
    /// It is painted over what is there.
    hides: bool,
    pub(super) action: Action,
}

/// Something that may be a mark for emphasis beside a bar.
struct Mark {
    /// The number of a letter, or else of something drawn.
    letter: Option<usize>,
    thing: usize,
    /// Its middle along the line, and how high it is in font sizes.
    along: f64,
    height: f64,
}

/// A letter that may have a mark.
struct Marked {
    /// Where it starts and ends along the line.
    from: f64,
    to: f64,
    /// Its middle, by its width and by where the next letter starts.
    middles: Point,
    /// It always has one: it is no point or the like.
    always: bool,
}

impl Marked {
    fn new((from, to): Point, always: bool) -> Self {
        let middle = (from + to) / 2.0;
        Self {
            from,
            to,
            middles: (middle, middle),
            always,
        }
    }
}

/// Sorts the letters of one line and looks where the next one starts.
fn in_order(letters: &mut [Marked], em: f64) {
    letters.sort_by(|a, b| (a.from + a.to).total_cmp(&(b.from + b.to)));
    for index in 1..letters.len() {
        let next = letters[index].from;
        let letter = &mut letters[index - 1];
        if (-CLOSER * em..=APART * em).contains(&(next - letter.to)) {
            let middle = (letter.from + next) / 2.0;
            let (low, high) = letter.middles;
            letter.middles = (low.min(middle), high.max(middle));
        }
    }
}

/// Whether the letters are equally wide and equally far apart, so that marks on
/// them say no more than how many there are.
fn are_on_grid(letters: &[Marked], em: f64) -> bool {
    let is_same = |a: f64, b: f64| (a - b).abs() <= SAME_WIDTH * em;
    let step = |pair: &[Marked]| pair[1].from - pair[0].from;
    let mut steps = letters.windows(2).map(step);
    let first = steps.next().unwrap_or_default();
    steps.all(|step| is_same(step, first))
        && letters.iter().all(|letter| {
            let width = letters[0].to - letters[0].from;
            is_same(letter.to - letter.from, width)
        })
}

/// How far marks have to be moved to stand on the middles of letters, one on each
/// from the first to the last that has one, and how many letters and marks are
/// without the other. Only those that are between `ends` then count. `None` if
/// they are no such marks. `letters` are in order.
fn stand_on(letters: &[Marked], marks: &[Mark], em: f64, ends: Point) -> Option<(f64, usize)> {
    let mut best: Option<(f64, usize)> = None;
    for mark in marks.iter().take(3) {
        let low = letters.partition_point(|letter| letter.middles.1 < mark.along - MOVED * em);
        let steps = letters[low..]
            .iter()
            .take_while(|letter| letter.middles.0 - mark.along <= MOVED * em)
            .flat_map(|letter| [letter.middles.0, letter.middles.1])
            .map(|middle| middle - mark.along)
            .filter(|step| step.abs() <= MOVED * em);
        for step in steps {
            let places = marks.iter().map(|mark| mark.along + step);
            let places = places.filter(|place| ends.0 < *place && *place < ends.1);
            if let Some(alone) = are_on_middles(letters, places, ON_MIDDLE * em)
                && best.is_none_or(|(_, least)| alone < least)
            {
                best = Some((step, alone));
                if alone == 0 {
                    return best;
                }
            }
        }
    }
    best
}

fn are_on_middles(
    letters: &[Marked],
    places: impl Iterator<Item = f64>,
    reach: f64,
) -> Option<usize> {
    let mut count = 0;
    let mut under = BTreeSet::new();
    for place in places {
        count += 1;
        let near = letters.partition_point(|letter| letter.middles.1 < place - reach);
        let is_near = |letter: &Marked| letter.middles.0 <= place + reach;
        if letters.get(near).is_some_and(is_near) {
            under.insert(near);
        }
    }
    let (first, last) = (under.first()?, under.last()?);
    let should = (*first..=*last).filter(|index| letters[*index].always);
    let (mut all, mut have) = (0, 0);
    for index in should {
        all += 1;
        have += usize::from(under.contains(&index));
    }
    let fits = under.len() > 1 && 10 * under.len() >= OF_TEN * count && 10 * have >= OF_TEN * all;
    fits.then_some(count - under.len() + all - have)
}

/// An object that was removed because of the areas.
pub(crate) struct RemovedObject {
    pub(crate) bounds: BoxPts,
    pub(crate) kind: RedactionObjectKind,
    /// No visible part of it was in an area.
    pub(crate) hidden_part: bool,
}

/// A comment or form field that goes: how it is drawn, `None` for unknown, and
/// where.
#[derive(Debug)]
pub(crate) struct Drawing {
    pub(crate) content: Option<ContentList>,
    pub(crate) bounds: BoxPts,
}

/// What the items of one content list have around them.
#[derive(Clone, Copy)]
pub(super) struct Place {
    form: usize,
    clip: Option<Area>,
    /// A clip or soft mask around them runs through an area.
    cut: bool,
    /// A clip does.
    clip_cut: bool,
    /// They are under a soft mask.
    faint: bool,
    /// They show only in letters that are used as a clip. An area on one of
    /// these letters refuses the page, so nothing of them is in an area.
    in_letters: bool,
    /// Opacity and blend mode where none are set, and those of the whole.
    alpha: f64,
    normal: bool,
    whole_alpha: f64,
    whole_normal: bool,
}

impl Place {
    pub(super) const PAGE: Self = Self {
        form: 0,
        clip: None,
        cut: false,
        clip_cut: false,
        faint: false,
        in_letters: false,
        alpha: 1.0,
        normal: true,
        whole_alpha: 1.0,
        whole_normal: true,
    };
}

/// What clips and settings do to an item.
#[derive(Clone, Default)]
struct Under {
    clip: Option<Area>,
    /// One of the boxes that `clip` is made of meets an area.
    near: bool,
    others: Vec<Rc<Clipped>>,
    cut: bool,
    clip_cut: bool,
    faint: bool,
    in_letters: bool,
    alpha: Option<f64>,
    line_alpha: Option<f64>,
    normal: Option<bool>,
}

/// A clip that is no plain box.
struct Clipped {
    path: Rc<ClipPath>,
    base: Matrix,
    fill: OnceCell<Fill>,
}

#[derive(Clone)]
enum ClipKind {
    /// What it leaves beside the areas, and whether it meets one.
    Box(Area, bool),
    Other(Rc<Clipped>),
    /// Runs through an area.
    Cut(Rc<Clipped>),
}

/// A plain clip that may be changed, or the box of a form.
struct ClipBox {
    /// None for the box of `form`.
    path: Option<Rc<ClipPath>>,
    area: Area,
    grid: Grid,
    form: usize,
}

/// A clip of several pieces, or a thin one.
struct ClipPieces {
    path: Rc<ClipPath>,
    grid: Grid,
    form: usize,
}

/// Clips by address, and what has been found out about them.
#[derive(Default)]
pub(super) struct Clips {
    kinds: BTreeMap<usize, ClipKind>,
    under: BTreeMap<usize, Rc<Under>>,
    boxes: Vec<ClipBox>,
    pieces: Vec<ClipPieces>,
    /// Clips that had gaps and are one box now. They go where another clip
    /// leaves no more than that box.
    closed: BTreeMap<usize, Area>,
    /// Clips behind bars that are one box and hold all that is painted under them.
    idle: BTreeSet<usize>,
    /// Clips that are written differently.
    pub(super) changed: BTreeMap<usize, Rc<ClipPath>>,
    /// The areas at which clips end now, by the address of the clip.
    ends: BTreeMap<usize, BTreeSet<usize>>,
    /// The new boxes of forms, by their place in [`Survey::forms`].
    pub(super) form_boxes: BTreeMap<usize, [f64; 4]>,
}

enum Region<'a> {
    /// All of its bounds.
    Box,
    Path(PathRegion<'a>),
    Picture {
        from_page: Matrix,
        stream: Option<&'a Stream>,
        opacity: OnceCell<ImageOpacity>,
    },
}

struct PathRegion<'a> {
    path: &'a PathItem,
    base: Matrix,
    /// Whether its inside and its line are taken into account.
    inside: bool,
    line: bool,
    fill: OnceCell<Fill>,
    edges: OnceCell<Fill>,
}

impl PathRegion<'_> {
    fn is_worked_out(&self) -> bool {
        (!self.inside || self.fill.get().is_some()) && (!self.line || self.edges.get().is_some())
    }

    fn fill(&self) -> &Fill {
        self.fill.get_or_init(|| {
            let rule = if self.path.operator.ends_with('*') {
                ClipRule::EvenOdd
            } else {
                ClipRule::NonZero
            };
            Fill::of(&self.path.shape, self.base, rule)
        })
    }

    fn edges(&self) -> &Fill {
        self.edges
            .get_or_init(|| Fill::line_of(&self.path.shape, self.base))
    }

    fn holds(&self, point: Point) -> bool {
        (self.inside && self.fill().holds(point))
            || (self.line && self.edges().is_near(point, pen_of(self.path, self.base)))
    }
}

impl Clipped {
    fn fill(&self) -> &Fill {
        self.fill
            .get_or_init(|| Fill::of(&self.path.shape, self.base, self.path.rule))
    }
}

/// Something painted over an area, to test letters against.
struct Cover<'a> {
    region: Region<'a>,
    bounds: Area,
    others: Vec<Rc<Clipped>>,
    /// How many letters were drawn before it.
    before: usize,
    /// The number of its thing; none for a comment.
    thing: Option<usize>,
    hides: bool,
    /// Nobody knows what it draws.
    unknown: bool,
    /// The layers it is in; they may be off.
    layers: Vec<Resource>,
    /// It hides at least one letter.
    hid: bool,
    /// Letters that stay and lie mostly, or at all, on it.
    carries: usize,
    touches: usize,
    /// One of them has nothing else between it and this, and cannot be read
    /// without it as far as is known.
    is_seen: bool,
    /// Letters drawn before it that stay and show through, and whether one lies
    /// mostly under it.
    shows: bool,
    lies_over: bool,
    /// Nobody knows how much of what is under it can be seen.
    faint: bool,
}

/// A choice that waits until it is known which letters stay.
#[derive(Clone, Copy, PartialEq)]
enum Waiting {
    Box,
    Shape,
    Picture,
}

#[derive(Default)]
pub(super) struct Covers<'a> {
    found: Vec<Cover<'a>>,
    waiting: Vec<(usize, Waiting)>,
}

enum Verdict {
    Stays,
    Goes,
    /// Only a part of it stays; the box is around what goes.
    Rest(Vec<Segment>, Area),
    Waits(Waiting),
}

/// The points at which a letter is tested, in the part of the line in which
/// every letter has ink.
fn points_of(glyph: &Glyph) -> [Point; POINTS] {
    let [low, high] = glyph.run.line.band();
    let mut points = [(0.0, 0.0); POINTS];
    for (index, point) in points.iter_mut().enumerate() {
        let along = [1.0 / 6.0, 0.5, 5.0 / 6.0][index % 3];
        let up = [0.0, 0.5, 1.0][index / 3];
        let place = |start: f64, end: f64, rise: f64, low: f64, high: f64| {
            start + (end - start) * along + rise + low + (high - low) * up
        };
        *point = (
            place(glyph.start.0, glyph.end.0, glyph.run.rise.0, low.0, high.0),
            place(glyph.start.1, glyph.end.1, glyph.run.rise.1, low.1, high.1),
        );
    }
    points
}

fn address<T>(rc: &Rc<T>) -> usize {
    Rc::as_ptr(rc) as *const u8 as usize
}

/// How many values a colour space has, if they mean the same as those of the
/// device.
fn device_like(document: &Document, space: &Resource) -> Option<usize> {
    let items = deref(document, space.object()).ok()?.as_array().ok()?;
    match deref(document, items.first()?).ok()?.as_name().ok()? {
        b"CalGray" => Some(1),
        b"CalRGB" => Some(3),
        b"ICCBased" => {
            let profile = dictionary_of(document, items.get(1)?)?;
            let count = deref(document, profile.get(b"N").ok()?).ok()?;
            usize::try_from(count.as_i64().ok()?).ok()
        }
        _ => None,
    }
}

fn colour_rgb(document: &Document, colour: &Colour) -> Option<[f64; 3]> {
    rgb(colour, || match colour {
        Colour::Space { space, .. } => device_like(document, space),
        Colour::Device { .. } | Colour::Pattern(_) => None,
    })
}

/// Whether things under this colour may show through it.
fn is_faint(colour: &Colour) -> bool {
    matches!(colour, Colour::Pattern(Some(pattern)) if pattern.look != Look::Gradient)
}

/// Whether a path has a pattern that shows something only here.
fn shows_a_picture(path: &PathItem) -> bool {
    let bounds = area_of(path.bounds);
    let state = &path.context.state;
    let used = [
        path.fills().then_some(&state.fill),
        path.strokes().then_some(&state.stroke),
    ];
    used.into_iter().flatten().any(|colour| match &**colour {
        Colour::Pattern(Some(pattern)) => match pattern.look {
            Look::Gradient | Look::Faint => false,
            Look::Tiles(x, y) => {
                let count = (bounds[1] - bounds[0]) / x * ((bounds[3] - bounds[2]) / y);
                count < REPEATED
            }
            Look::Picture => true,
        },
        _ => false,
    })
}

impl<'a> Survey<'a> {
    pub(super) fn spend(&mut self, steps: usize) -> Result<()> {
        match self.budget.steps.checked_sub(steps) {
            Some(left) => self.budget.steps = left,
            None => return Err(self.too_much()),
        }
        Ok(())
    }

    fn too_much(&self) -> crate::error::PdfCoreError {
        unsupported(
            self.page_index,
            "too much is drawn over each other to redact the page",
        )
    }

    // -- Clips --------------------------------------------------------------

    fn clip_kind(&mut self, clip: &Rc<ClipPath>, grid: Grid, form: usize) -> Result<ClipKind> {
        if let Some(kind) = self.clips.kinds.get(&address(clip)) {
            return Ok(kind.clone());
        }
        self.spend(clip.shape.len())?;
        let clipped = || {
            Rc::new(Clipped {
                path: Rc::clone(clip),
                base: grid.base,
                fill: OnceCell::new(),
            })
        };
        let only = only_contour(&clip.shape);
        let plain = only.and_then(|contour| plain_box(contour, grid.base));
        let met = plain.is_none() && self.outline_meets_area(&clip.shape, grid.base, 0.0)?;
        let nearly = only
            .filter(|_| met)
            .and_then(|contour| fills_its_box(contour, grid.base, NEARLY_A_BOX));
        let kind = if let Some(area) = plain.or(nearly) {
            let near = self.areas.meet(box_of(area));
            let mut used = BTreeSet::new();
            let seen = self.seen_beside_using(area, &mut used)?;
            if !used.is_empty() {
                self.clips.ends.insert(address(clip), used);
            }
            let mut kept = seen.is_some();
            if let Some(seen) = seen {
                if nearly.is_some() || seen != area {
                    kept = self.change_clip(clip, seen, grid);
                    self.write_form(form);
                }
                let path = Rc::clone(clip);
                if is_narrow(seen) {
                    self.clips.pieces.push(ClipPieces { path, grid, form });
                } else {
                    self.clips.boxes.push(ClipBox {
                        path: Some(path),
                        area: seen,
                        grid,
                        form,
                    });
                }
            }
            match seen {
                Some(area) if kept => ClipKind::Box(area, near),
                _ => ClipKind::Cut(clipped()),
            }
        } else if !met || self.cut_clip_of_boxes(clip, grid, form)? {
            if only.is_none() && is_upright(grid.base) {
                let path = Rc::clone(clip);
                self.clips.pieces.push(ClipPieces { path, grid, form });
            }
            ClipKind::Other(clipped())
        } else {
            ClipKind::Cut(clipped())
        };
        self.clips.kinds.insert(address(clip), kind.clone());
        Ok(kind)
    }

    /// Has a clip written as this box on the page. Says whether that can be.
    fn change_clip(&mut self, clip: &Rc<ClipPath>, area: Area, grid: Grid) -> bool {
        let segment = rectangle(area, grid.base, grid.decimals);
        if let Some(segment) = segment {
            self.change_clip_to(clip, vec![segment]);
        }
        segment.is_some()
    }

    fn change_clip_to(&mut self, clip: &Rc<ClipPath>, shape: Vec<Segment>) {
        let rule = clip.rule;
        let path = Rc::new(ClipPath { shape, rule });
        self.clips.changed.insert(address(clip), path);
    }

    /// Takes back the ends of a clip that is made of plain boxes, and closes the
    /// small gaps in it that are in an area. False if it is no such clip, or if
    /// one of its boxes may be a part of a letter in an area.
    fn cut_clip_of_boxes(&mut self, clip: &Rc<ClipPath>, grid: Grid, form: usize) -> Result<bool> {
        let mut kept: Vec<Segment> = Vec::new();
        let mut left = Vec::new();
        let mut used = BTreeSet::new();
        let joined = joined_strips(&clip.shape, grid, |gap| {
            Ok(self.meeting(gap, false)? != Meeting::Clear)
        })?;
        let shape = joined.as_ref().unwrap_or(&clip.shape);
        let whole = largest(contours(shape).map(|piece| reach(piece, grid.base)));
        let whole = whole.unwrap_or_default();
        for contour in contours(shape) {
            let Some(area) = plain_box(contour, grid.base) else {
                return Ok(false);
            };
            match self.meeting(area, false)? {
                Meeting::Clear => {}
                // Cut in two it would still say where it was.
                _ if is_gap(area, whole) && is_narrow(area) => continue,
                Meeting::Letter => return Ok(false),
                Meeting::Through | Meeting::Corner => {}
            }
            let seen = self.seen_beside_using(area, &mut used)?;
            left.extend(seen);
            if seen == Some(area) {
                kept.extend(contour);
            } else if let Some(seen) = seen {
                let Some(segment) = box_like(contour, seen, grid) else {
                    return Ok(false);
                };
                kept.push(segment);
            }
        }
        if kept.is_empty() {
            return Ok(false);
        }
        if left == [whole] {
            self.clips.closed.insert(address(clip), whole);
        }
        if kept != clip.shape {
            self.change_clip_to(clip, kept);
            self.write_form(form);
            self.clips.ends.insert(address(clip), used);
        }
        Ok(true)
    }

    /// What of a box can be seen beside the areas, which have to be black then.
    fn seen_beside(&mut self, area: Area) -> Result<Option<Area>> {
        let mut used = BTreeSet::new();
        let seen = self.seen_beside_using(area, &mut used)?;
        self.needed.append(&mut used);
        Ok(seen)
    }

    fn seen_beside_using(
        &mut self,
        area: Area,
        used: &mut BTreeSet<usize>,
    ) -> Result<Option<Area>> {
        let mut steps = 1;
        let seen = self.areas.seen_beside(area, used, &mut steps);
        self.spend(steps)?;
        Ok(seen)
    }

    /// Notes that the areas at which a clip ends have to be black if something
    /// stays under it.
    pub(super) fn need_ends_of_clips(&mut self) {
        if self.clips.ends.is_empty() {
            return;
        }
        let letters = self.letters.iter();
        let letters = letters.filter(|letter| letter.fate == Fate::Stays);
        let things = self.things.iter();
        let things = things.filter(|thing| !matches!(thing.action, Action::Goes));
        let contexts = letters
            .map(|letter| &letter.glyph.run.context)
            .chain(things.map(|thing| thing.item.context()));
        let mut last = None;
        for context in contexts {
            if last.replace(address(&context.scopes)) == Some(address(&context.scopes)) {
                continue;
            }
            for scope in context.scopes.iter() {
                if let GraphicsScope::Clip(clip) = scope
                    && let Some(areas) = self.clips.ends.remove(&address(clip))
                {
                    self.needed.extend(areas);
                }
            }
        }
    }

    fn outline_meets_area(&mut self, shape: &[Segment], base: Matrix, pen: f64) -> Result<bool> {
        let areas = self.areas;
        let mut steps = 0usize;
        let left = self.budget.steps;
        let met = outline_meets(shape, base, pen, |edge| {
            // Past the limit the answer no longer matters.
            steps < left && {
                let bounds = (f64::from(edge.bottom), f64::from(edge.top));
                areas.near(bounds.0, bounds.1).any(|area| {
                    steps += 1;
                    area.intersects(edge.left, edge.right, edge.bottom, edge.top)
                })
            }
        });
        self.spend(steps)?;
        Ok(met)
    }

    fn under(&mut self, context: &Context, grid: Grid, form: usize) -> Result<Rc<Under>> {
        let key = address(&context.scopes);
        if let Some(under) = self.clips.under.get(&key) {
            return Ok(Rc::clone(under));
        }
        let mut under = Under::default();
        let mut mask = None;
        self.spend(context.scopes.len())?;
        for scope in context.scopes.iter() {
            match scope {
                GraphicsScope::Clip(clip) => match self.clip_kind(clip, grid, form)? {
                    ClipKind::Box(area, near) => {
                        under.near |= near;
                        under.clip = Some(under.clip.map_or(area, |clip| common(clip, area)));
                    }
                    ClipKind::Other(clip) => under.others.push(clip),
                    ClipKind::Cut(clip) => {
                        under.others.push(clip);
                        under.cut = true;
                        under.clip_cut = true;
                    }
                },
                GraphicsScope::Settings(settings) => {
                    if settings.choose_mask() {
                        mask = settings.mask.as_ref();
                    }
                    let Some(dict) = dictionary_of(self.document, settings.resource.object())
                    else {
                        continue;
                    };
                    let opacity = |key: &[u8]| {
                        let alpha = dict.get(key).ok()?;
                        number(self.document, alpha, self.page_index, "opacity").ok()
                    };
                    under.alpha = opacity(b"ca").or(under.alpha);
                    under.line_alpha = opacity(b"CA").or(under.line_alpha);
                    if let Ok(mode) = dict.get(b"BM") {
                        under.normal = Some(is_normal(self.document, mode));
                    }
                }
                GraphicsScope::TextClip(_) => under.in_letters = true,
            }
        }
        if let Some(mask) = mask {
            under.faint = true;
            let is_met = !mask.plain && self.areas.meet(mask.bounds);
            if is_met {
                self.spend(mask.letters.len())?;
            }
            if is_met && mask.letters.iter().any(|letter| self.areas.meet(*letter)) {
                return Err(unsupported(
                    self.page_index,
                    "text in a redaction area is drawn as a mask, so no part of it can be removed",
                ));
            }
            under.cut |= is_met;
        }
        let under = Rc::new(under);
        self.clips.under.insert(key, Rc::clone(&under));
        Ok(under)
    }

    // -- Choosing -----------------------------------------------------------

    /// Goes through `content` and chooses the objects in the areas.
    pub(super) fn add(&mut self, content: &'a ContentList, place: Place) -> Result<()> {
        let grid = Grid {
            base: content.base,
            decimals: SHAPE_DECIMALS + content.more_decimals(),
        };
        let mut last_run: Option<(usize, bool)> = None;
        for item in &content.items {
            let context = match item {
                Item::Glyph(glyph) => {
                    // The letters of one string share their clips.
                    let key = address(&glyph.run);
                    let cut = match last_run {
                        Some((run, cut)) if run == key => cut,
                        _ => self.under(&glyph.run.context, grid, place.form)?.cut,
                    };
                    last_run = Some((key, cut));
                    self.add_letter(glyph, place.form, false, cut || place.cut);
                    continue;
                }
                Item::TextClip(context, letters) => {
                    let cut = self.under(context, grid, place.form)?.cut || place.cut;
                    for glyph in letters.iter() {
                        self.add_letter(glyph, place.form, true, cut);
                    }
                    continue;
                }
                Item::Form(form) => &form.context,
                Item::Path(path) => &path.context,
                Item::Image(image) => &image.context,
                Item::Shading(shading) => &shading.context,
            };
            let under = self.under(context, grid, place.form)?;
            let clip = match (place.clip, under.clip) {
                (Some(a), Some(b)) => Some(common(a, b)),
                (a, b) => a.or(b),
            };
            let visible = match item {
                Item::Path(path) => path.visible,
                Item::Image(image) => image.visible,
                Item::Shading(shading) => shading.visible,
                Item::Form(form) => form.visible,
                Item::Glyph(_) | Item::TextClip(..) => None,
            };
            // The bounds of clips are a little wide; two may still leave nothing.
            let visible = visible.filter(|_| !clip.is_some_and(is_empty));
            let index = self.things.len();
            self.things.push(Thing {
                item,
                form: place.form,
                grid,
                clip,
                visible,
                before: self.letters.len(),
                hides: false,
                action: Action::Stays,
            });
            let place = Place {
                clip,
                cut: place.cut || under.cut,
                clip_cut: place.clip_cut || under.clip_cut,
                faint: place.faint || under.faint,
                in_letters: place.in_letters || under.in_letters,
                ..place
            };
            match item {
                Item::Path(path) => self.add_path(index, path, place, &under)?,
                Item::Image(image) => self.add_image(index, image, place, &under)?,
                Item::Shading(shading) => self.add_shading(index, shading, place, &under)?,
                Item::Form(form) => self.add_form(index, form, place, &under)?,
                Item::Glyph(_) | Item::TextClip(..) => {}
            }
        }
        Ok(())
    }

    fn meets(&self, bounds: Option<BoxPts>) -> bool {
        bounds.is_some_and(|bounds| self.areas.meet(bounds))
    }

    /// Notes that a thing goes because of the areas.
    fn remove(&mut self, index: usize, bounds: BoxPts, kind: RedactionObjectKind) -> Result<()> {
        let thing = &mut self.things[index];
        thing.action = Action::Goes;
        let (item, form, visible) = (thing.item, thing.form, thing.visible);
        self.removed.push(RemovedObject {
            bounds,
            kind,
            hidden_part: !self.meets(visible),
        });
        self.touch(form, item.context());
        match item {
            Item::Image(image) => {
                if let Some(id) = image.id() {
                    let objects = image_objects(self.document, id, self.page_index)?;
                    self.removed_ids.extend(&objects);
                    let place = self.things[index].grid.base.concat(image.matrix);
                    let near = (image.bounds.bottom, image.bounds.top);
                    let near = (f64::from(near.0), f64::from(near.1));
                    let areas: Vec<BoxPts> = self.areas.near(near.0, near.1).copied().collect();
                    self.spend(areas.len())?;
                    self.removed_pictures.push(RemovedPicture::new(
                        (id, objects),
                        self.page_index,
                        place,
                        areas.into_iter(),
                    ));
                }
            }
            Item::Shading(shading) => self.removed_ids.extend(shading.resource.id()),
            Item::Form(form) => {
                self.removed_ids.insert(form.id);
            }
            _ => {}
        }
        Ok(())
    }

    /// Drops something that is not reported on its own, such as one in an area
    /// that nobody could see.
    fn drop_unseen(&mut self, index: usize) {
        let thing = &mut self.things[index];
        thing.action = Action::Goes;
        let (form, context) = (thing.form, thing.item.context());
        self.touch(form, context);
    }

    /// Whether what is painted with `colour`, `None` for a picture, hides what
    /// is under it.
    fn hides(&self, place: Place, under: &Under, colour: Option<&Colour>) -> bool {
        self.hides_with(under.alpha, place, under, colour)
    }

    fn hides_with(
        &self,
        alpha: Option<f64>,
        place: Place,
        under: &Under,
        colour: Option<&Colour>,
    ) -> bool {
        let is_faint =
            place.faint || under.faint || matches!(colour, Some(colour) if is_faint(colour));
        if place.in_letters || is_faint || alpha.unwrap_or(place.alpha) * place.whole_alpha < HIDING
        {
            return false;
        }
        let normal = under.normal.unwrap_or(place.normal) && place.whole_normal;
        normal || !colour.is_some_and(|colour| is_light(colour_rgb(self.document, colour)))
    }

    /// Where a path hides what is under it, if anywhere.
    fn path_region(
        &self,
        path: &'a PathItem,
        base: Matrix,
        place: Place,
        under: &Under,
    ) -> Option<PathRegion<'a>> {
        let state = &path.context.state;
        let inside = path.fills() && self.hides(place, under, Some(&state.fill));
        // A thinner line hides no letter.
        let line = pen_of(path, base) > THIN_LINE
            && self.hides_with(under.line_alpha, place, under, Some(&state.stroke));
        (inside || line).then(|| PathRegion {
            path,
            base,
            inside,
            line,
            fill: OnceCell::new(),
            edges: OnceCell::new(),
        })
    }

    fn cover(&mut self, thing: Option<usize>, region: Region<'a>, under: &Under, bounds: Area) {
        self.covers.found.push(Cover {
            region,
            bounds,
            others: under.others.clone(),
            before: self.letters.len(),
            thing,
            hides: true,
            unknown: false,
            layers: thing.map_or(Vec::new(), |thing| {
                layers_of(self.things[thing].item.context())
                    .cloned()
                    .collect()
            }),
            hid: false,
            carries: 0,
            touches: 0,
            is_seen: false,
            shows: false,
            lies_over: false,
            faint: false,
        });
    }

    /// Adds a thing that goes and that things under it may have shown through.
    fn cover_faintly(&mut self, thing: usize, under: &Under, bounds: Area) {
        self.cover(Some(thing), Region::Box, under, bounds);
        if let Some(cover) = self.covers.found.last_mut() {
            cover.hides = false;
            cover.faint = true;
        }
    }

    fn last_is_unknown(&mut self) {
        if let Some(cover) = self.covers.found.last_mut() {
            cover.unknown = true;
        }
    }

    fn wait(&mut self, waiting: Waiting) {
        self.covers
            .waiting
            .push((self.covers.found.len() - 1, waiting));
    }

    fn add_path(
        &mut self,
        index: usize,
        path: &'a PathItem,
        place: Place,
        under: &Under,
    ) -> Result<()> {
        if self.things[index].visible.is_none() {
            if place.cut || self.areas.meet(path.bounds) {
                self.drop_unseen(index);
            }
            return Ok(());
        }
        let grid = self.things[index].grid;
        let region = self.path_region(path, grid.base, place, under);
        let hides = region.is_some();
        self.things[index].hides = hides;
        let is_picture = !place.cut && shows_a_picture(path) && self.areas.meet(path.bounds);
        let verdict = if place.cut || is_picture {
            Verdict::Goes
        } else {
            self.judge_path(path, grid.base, place.clip)?
        };
        let waiting = match &verdict {
            Verdict::Waits(waiting) => Some(*waiting),
            _ => None,
        };
        if self.meets(path.visible) {
            self.note_replaced(&path.context);
            let region = region.or_else(|| {
                // Text may be printed on it all the same.
                waiting.is_some().then(|| PathRegion {
                    path,
                    base: grid.base,
                    inside: true,
                    line: false,
                    fill: OnceCell::new(),
                    edges: OnceCell::new(),
                })
            });
            if let (Some(visible), Some(region)) = (path.visible, region) {
                self.cover(
                    Some(index),
                    Region::Path(region),
                    under,
                    clipped(area_of(visible), place.clip),
                );
                if let Some(cover) = self.covers.found.last_mut() {
                    cover.hides = hides;
                    cover.faint = place.faint || is_faint(&path.context.state.fill);
                }
                if hides && self.is_black_box(path, grid.base) {
                    self.pictures.push(visible);
                }
            } else if let (Some(visible), Verdict::Goes) = (path.visible, &verdict)
                && (place.faint || is_faint(&path.context.state.fill))
            {
                let bounds = clipped(area_of(visible), place.clip);
                self.cover_faintly(index, under, bounds);
                if !place.clip_cut && path.fills() {
                    self.wait(Waiting::Picture);
                }
            }
        }
        let bounds = path.visible.unwrap_or(path.bounds);
        match verdict {
            Verdict::Stays => {}
            Verdict::Goes => self.remove(index, bounds, RedactionObjectKind::VectorPath)?,
            Verdict::Rest(shape, gone) => {
                self.remove(index, box_of(gone), RedactionObjectKind::VectorPath)?;
                self.things[index].action = Action::Becomes(Box::new(PathItem {
                    shape,
                    context: path.context.clone(),
                    ..*path
                }));
            }
            Verdict::Waits(waiting) if self.meets(path.visible) => self.wait(waiting),
            Verdict::Waits(_) => self.remove(index, bounds, RedactionObjectKind::VectorPath)?,
        }
        Ok(())
    }

    fn judge_path(&mut self, path: &PathItem, base: Matrix, clip: Option<Area>) -> Result<Verdict> {
        if !self.areas.meet(path.bounds) {
            return Ok(Verdict::Stays);
        }
        self.spend(path.shape.len())?;
        let pen = pen_of(path, base);
        if let Some(clip) = clip {
            let whole = grown(reach(&path.shape, base), pen);
            let seen = common(clip, whole);
            if !holds(clip, whole)
                && !is_empty(seen)
                && self.meeting(seen, false)? == Meeting::Letter
            {
                return Ok(Verdict::Goes);
            }
        }
        let Some(boxes) = plain_parts(path, base, pen) else {
            if !self.outline_meets_area(&path.shape, base, pen * PEN_CORNER)? {
                return Ok(Verdict::Stays);
            }
            return Ok(if path.fills() && only_contour(&path.shape).is_some() {
                Verdict::Waits(Waiting::Shape)
            } else {
                Verdict::Goes
            });
        };
        let line = !path.fills();
        let black = is_black(colour_rgb(self.document, &path.context.state.fill));
        let mut goes = vec![false; boxes.len()];
        for (goes, area) in goes.iter_mut().zip(&boxes) {
            *goes = match self.meeting(*area, line)? {
                Meeting::Clear | Meeting::Through => false,
                Meeting::Letter => true,
                Meeting::Corner if line => true,
                Meeting::Corner if black => false,
                Meeting::Corner if boxes.len() == 1 => {
                    return Ok(Verdict::Waits(Waiting::Box));
                }
                Meeting::Corner => true,
            };
        }
        self.without(path, &boxes, &goes)
    }

    /// Whether a path is one black box, such as one that was put over text.
    fn is_black_box(&self, path: &PathItem, base: Matrix) -> bool {
        is_black(colour_rgb(self.document, &path.context.state.fill))
            && only_contour(&path.shape).is_some_and(|contour| plain_box(contour, base).is_some())
    }

    fn meeting(&mut self, place: Area, line: bool) -> Result<Meeting> {
        let areas = self.areas;
        self.spend(1 + areas.near(place[2], place[3]).count())?;
        Ok(meeting(place, line, |low, high| areas.near(low, high)))
    }

    /// The path without some of its boxes. One that overlaps another may be a
    /// hole in it: then all go.
    fn without(&mut self, path: &PathItem, boxes: &[Area], goes: &[bool]) -> Result<Verdict> {
        let count = goes.iter().filter(|goes| **goes).count();
        if count == 0 {
            return Ok(Verdict::Stays);
        }
        self.spend(count.saturating_mul(boxes.len()))?;
        let overlap = boxes
            .iter()
            .zip(goes)
            .enumerate()
            .any(|(index, (a, goes))| {
                *goes
                    && boxes
                        .iter()
                        .enumerate()
                        .any(|(other, b)| other != index && !is_empty(common(*a, *b)))
            });
        if overlap || count == boxes.len() {
            return Ok(Verdict::Goes);
        }
        let gone = boxes.iter().zip(goes).filter(|(_, goes)| **goes);
        let gone = around(gone.flat_map(|(area, _)| [(area[0], area[2]), (area[1], area[3])]));
        let rest = contours(&path.shape)
            .zip(goes)
            .filter(|(_, goes)| !**goes)
            .flat_map(|(contour, _)| contour)
            .copied()
            .collect();
        Ok(Verdict::Rest(rest, gone))
    }

    fn add_image(
        &mut self,
        index: usize,
        image: &'a ImageItem,
        place: Place,
        under: &Under,
    ) -> Result<()> {
        // Its hidden parts are in the file too.
        if !place.cut && !self.areas.meet(image.bounds) {
            return Ok(());
        }
        let base = self.things[index].grid.base;
        let kind = match image.source {
            ImageSource::XObject(_) => RedactionObjectKind::ImageXObject,
            ImageSource::Inline(..) => RedactionObjectKind::InlineImage,
        };
        let visible = self.things[index].visible;
        self.remove(index, visible.unwrap_or(image.bounds), kind)?;
        self.pictures.extend(visible);
        let Some(visible) = visible else {
            return Ok(());
        };
        let colour = image.stencil.then_some(&*image.context.state.fill);
        if self.hides(place, under, colour) {
            let region = self.picture_region(image, base);
            self.cover(
                Some(index),
                region,
                under,
                clipped(area_of(visible), place.clip),
            );
            if !place.cut {
                self.wait(Waiting::Picture);
            }
        } else if place.faint {
            let bounds = clipped(area_of(visible), place.clip);
            self.cover_faintly(index, under, bounds);
            if !place.clip_cut {
                self.wait(Waiting::Picture);
            }
        }
        Ok(())
    }

    /// Where a picture paints.
    fn picture_region(&self, image: &'a ImageItem, base: Matrix) -> Region<'a> {
        let stream = match &image.source {
            ImageSource::XObject(resource) => resource
                .id()
                .and_then(|id| self.document.get_object(id).ok()?.as_stream().ok()),
            ImageSource::Inline(operation, _) => {
                inline_image_stream(operation, self.page_index).ok()
            }
        };
        let place = base.concat(image.matrix);
        let has_mask = image.stencil
            || stream.is_none_or(|stream| {
                [b"SMask".as_slice(), b"Mask", b"SMaskInData"]
                    .iter()
                    .any(|key| stream.dict.has(key))
            });
        if !has_mask && is_upright(place) {
            return Region::Box;
        }
        match inverted(place) {
            Some(from_page) => Region::Picture {
                from_page,
                stream,
                opacity: OnceCell::new(),
            },
            None => Region::Box,
        }
    }

    fn add_shading(
        &mut self,
        index: usize,
        shading: &'a ShadingItem,
        place: Place,
        under: &Under,
    ) -> Result<()> {
        let kind = RedactionObjectKind::Shading;
        let Some(visible) = self.things[index].visible else {
            if place.cut || under.near {
                self.drop_unseen(index);
            }
            return Ok(());
        };
        if !place.cut && !self.areas.meet(visible) {
            return Ok(());
        }
        self.note_replaced(&shading.context);
        let gradient = shading.is_gradient;
        let found = match place.clip {
            _ if place.cut => Meeting::Letter,
            _ if place.in_letters => Meeting::Clear,
            _ if !gradient => Meeting::Letter,
            // It goes on beyond the page.
            None => Meeting::Clear,
            Some(clip) => self.meeting(clip, false)?,
        };
        if self.hides(place, under, None) {
            let bounds = clipped(area_of(visible), place.clip);
            self.cover(Some(index), Region::Box, under, bounds);
            match found {
                Meeting::Clear | Meeting::Through => return Ok(()),
                Meeting::Corner => {
                    self.wait(Waiting::Box);
                    return Ok(());
                }
                Meeting::Letter if !place.cut => self.wait(Waiting::Picture),
                Meeting::Letter => {}
            }
        } else if matches!(found, Meeting::Clear | Meeting::Through) {
            return Ok(());
        } else if place.faint {
            let bounds = clipped(area_of(visible), place.clip);
            self.cover_faintly(index, under, bounds);
            if !place.clip_cut {
                self.wait(Waiting::Picture);
            }
        }
        self.remove(index, visible, kind)
    }

    fn add_form(
        &mut self,
        index: usize,
        form: &'a FormItem,
        place: Place,
        under: &Under,
    ) -> Result<()> {
        let is_large =
            |visible: BoxPts, page: BoxPts| visible.area() > LARGEST_UNREAD * page.area();
        let page = self.forms[0].content.page;
        if place.cut && !place.clip_cut && form.visible.is_some_and(|box_| is_large(box_, page)) {
            return Err(unsupported(
                self.page_index,
                "a soft mask over much of the page reaches a redaction area",
            ));
        }
        if let Ok(content) = &form.content {
            self.forms.push(FormPlace {
                parent: place.form,
                item: Some(form),
                thing: index,
                content,
                touched: false,
                written: form.needs_rewrite || self.things[index].visible.is_none(),
            });
            let mut inner = Place {
                form: self.forms.len() - 1,
                alpha: under.alpha.unwrap_or(place.alpha),
                normal: under.normal.unwrap_or(place.normal),
                ..place
            };
            if self.is_group(form) {
                inner.whole_alpha *= inner.alpha;
                inner.whole_normal &= inner.normal;
                (inner.alpha, inner.normal) = (1.0, true);
            }
            if is_upright(content.base) {
                // The bounds are wider than the box by a point.
                let own = grown(area_of(form.bounds), -1.0);
                let grid = Grid {
                    base: content.base,
                    decimals: SHAPE_DECIMALS + content.more_decimals(),
                };
                let seen = self.seen_beside(own)?;
                if let Some(seen) = seen {
                    if seen != own {
                        self.change_form_box(inner.form, seen, grid);
                        self.write_form(inner.form);
                    }
                    self.clips.boxes.push(ClipBox {
                        path: None,
                        area: seen,
                        grid,
                        form: inner.form,
                    });
                }
                let own = seen.unwrap_or(own);
                inner.cut |= seen.is_none();
                inner.clip = Some(place.clip.map_or(own, |clip| common(clip, own)));
            }
            return self.add(content, inner);
        }
        // What cannot be read may reach anywhere in its box.
        if !place.cut && !self.areas.meet(form.bounds) {
            return Ok(());
        }
        if let Some(visible) = form.visible {
            // All that it shows would go, and nobody could say what that was.
            if let (Err(reason), true) = (&form.content, is_large(visible, page)) {
                return Err(unsupported(
                    self.page_index,
                    format!("a form over much of the page cannot be read: {reason}"),
                ));
            }
            self.cover(Some(index), Region::Box, under, area_of(visible));
            self.last_is_unknown();
            if !place.clip_cut {
                self.wait(Waiting::Picture);
            }
        }
        let bounds = form.visible.unwrap_or(form.bounds);
        self.remove(index, bounds, RedactionObjectKind::FormXObject)
    }

    fn change_form_box(&mut self, form: usize, area: Area, grid: Grid) {
        if let Some(Segment::Rect((x, y), width, height)) =
            rectangle(area, grid.base, grid.decimals)
        {
            let place = |value: f64| round(value, grid.decimals);
            let bbox = [x, y, place(x + width), place(y + height)];
            self.clips.form_boxes.insert(form, bbox);
        }
    }

    fn is_group(&self, form: &FormItem) -> bool {
        self.document
            .get_object(form.id)
            .and_then(Object::as_stream)
            .is_ok_and(|stream| stream.dict.has(b"Group"))
    }

    // -- Comments -----------------------------------------------------------

    /// Adds what a removed comment hid.
    pub(super) fn add_drawing(&mut self, drawing: &'a Drawing) -> Result<()> {
        match &drawing.content {
            Some(content) => self.cover_drawing(content, Place::PAGE),
            None => {
                let bounds = area_of(drawing.bounds);
                self.cover(None, Region::Box, &Under::default(), bounds);
                self.last_is_unknown();
                Ok(())
            }
        }
    }

    fn cover_drawing(&mut self, content: &'a ContentList, place: Place) -> Result<()> {
        let grid = Grid {
            base: content.base,
            decimals: SHAPE_DECIMALS,
        };
        for item in &content.items {
            let (visible, region) = match item {
                Item::Glyph(_) | Item::TextClip(..) => continue,
                // Judged below, where its settings are known.
                Item::Path(path) => (path.visible, Region::Box),
                Item::Shading(shading) => (shading.visible, Region::Box),
                Item::Form(form) => (form.visible, Region::Box),
                Item::Image(image) => (image.visible, self.picture_region(image, content.base)),
            };
            let Some(visible) = visible else {
                continue;
            };
            let context = item.context();
            let under = self.under(context, grid, 0)?;
            if let Item::Form(form) = item
                && let Ok(inner) = &form.content
            {
                let mut place = Place {
                    alpha: under.alpha.unwrap_or(place.alpha),
                    normal: under.normal.unwrap_or(place.normal),
                    ..place
                };
                if self.is_group(form) {
                    place.whole_alpha *= place.alpha;
                    place.whole_normal &= place.normal;
                    (place.alpha, place.normal) = (1.0, true);
                }
                self.cover_drawing(inner, place)?;
                continue;
            }
            let is_unclear = under.faint
                || matches!(item, Item::Path(path) if is_faint(&path.context.state.fill));
            if is_unclear {
                let bounds = clipped(area_of(visible), under.clip);
                self.cover(None, Region::Box, &under, bounds);
                self.last_is_unknown();
                continue;
            }
            let region = match item {
                Item::Path(path) => self
                    .path_region(path, content.base, place, &under)
                    .map(Region::Path),
                Item::Image(image) => {
                    let colour = image.stencil.then_some(&*image.context.state.fill);
                    self.hides(place, &under, colour).then_some(region)
                }
                _ => self.hides(place, &under, None).then_some(region),
            };
            if let Some(region) = region {
                let bounds = clipped(area_of(visible), under.clip);
                self.cover(None, region, &under, bounds);
                if matches!(item, Item::Form(_)) {
                    self.last_is_unknown();
                }
            }
        }
        Ok(())
    }

    // -- Letters on and under things ----------------------------------------

    /// Which of `points` are on the cover, one bit each. `least`: how opaque a
    /// picture has to be there.
    fn points_on(&mut self, index: usize, points: &[Point; POINTS], least: f64) -> Result<u32> {
        let cover = &self.covers.found[index];
        // What takes long to work out is worked out once.
        let mut edges = 0;
        let mut samples = 0;
        let mut length = 0;
        if let Region::Path(region) = &cover.region {
            let most = Fill::most_edges(&region.path.shape);
            if region.is_worked_out() {
                length += 2 * most;
            } else {
                edges += 2 * most;
            }
        }
        if let Region::Picture {
            stream, opacity, ..
        } = &cover.region
            && opacity.get().is_none()
        {
            samples = stream.map_or(0, |stream| mask_samples(self.document, stream).max(1));
        }
        for clip in &cover.others {
            match clip.fill.get() {
                Some(fill) => length += fill.len(),
                None => edges += Fill::most_edges(&clip.path.shape),
            }
        }
        let Some(edges_left) = self.budget.edges.checked_sub(edges) else {
            return Err(self.too_much());
        };
        self.budget.edges = edges_left;
        let samples_left = self.budget.samples;
        self.budget.samples = samples_left.saturating_sub(samples);
        self.spend((edges + length).saturating_mul(POINTS) + POINTS)?;

        let cover = &self.covers.found[index];
        // All of it now: a test that ends early must not leave some for later.
        if let Region::Path(region) = &cover.region {
            let _ = (
                region.inside.then(|| region.fill()),
                region.line.then(|| region.edges()),
            );
        }
        for clip in &cover.others {
            clip.fill();
        }
        let mut found = 0;
        for (bit, point) in points.iter().enumerate() {
            let on = has_point(cover.bounds, *point)
                && cover.others.iter().all(|clip| clip.fill().holds(*point))
                && match &cover.region {
                    Region::Box => true,
                    Region::Path(region) => region.holds(*point),
                    Region::Picture {
                        from_page,
                        stream,
                        opacity,
                    } => {
                        let opacity = opacity.get_or_init(|| match stream {
                            Some(stream) => image_opacity(self.document, stream, samples_left),
                            None => ImageOpacity::Unknown,
                        });
                        picture_paints(opacity, from_page.point(point.0, point.1), least)
                    }
                };
            found |= u32::from(on) << bit;
        }
        Ok(found)
    }

    fn cover_rows(&self) -> Rows {
        Rows::new(
            self.covers
                .found
                .iter()
                .map(|cover| (cover.bounds[2], cover.bounds[3])),
        )
    }

    /// Calls `see` with every seen letter in the bounds of a cover, and which of
    /// its points the cover paints on.
    fn for_letters_on_covers(
        &mut self,
        least: f64,
        mut see: impl FnMut(&mut Self, usize, &[(usize, u32)]) -> Result<()>,
    ) -> Result<()> {
        if self.covers.found.is_empty() {
            return Ok(());
        }
        let rows = self.cover_rows();
        let mut near = Vec::new();
        let mut found = Vec::new();
        for index in 0..self.letters.len() {
            if self.letters[index].is_unseen() {
                continue;
            }
            let points = points_of(self.letters[index].glyph);
            let reach = around(points);
            near.clear();
            near.extend(rows.near(reach[2], reach[3]));
            near.sort_unstable();
            near.dedup();
            self.spend(near.len())?;
            found.clear();
            for cover in &near {
                let bounds = self.covers.found[*cover].bounds;
                if points.iter().any(|point| has_point(bounds, *point)) {
                    found.push((*cover, self.points_on(*cover, &points, least)?));
                }
            }
            if !found.is_empty() {
                see(self, index, &found)?;
            }
        }
        Ok(())
    }

    /// Marks the letters that something in an area hid.
    pub(super) fn choose_covered(&mut self) -> Result<()> {
        self.for_letters_on_covers(HIDING, |survey, index, found| {
            let mut hidden = 0;
            for (cover, on) in found {
                let cover = &mut survey.covers.found[*cover];
                if !cover.hides || index >= cover.before {
                    continue;
                }
                let letter = &mut survey.letters[index];
                let unknown_mask = matches!(&cover.region, Region::Picture { opacity, .. }
                    if matches!(opacity.get(), Some(ImageOpacity::Unknown)));
                let context = &letter.glyph.run.context;
                let may_be_off = cover
                    .layers
                    .iter()
                    .any(|layer| !layers_of(context).any(|own| own == layer));
                if cover.unknown || unknown_mask || may_be_off {
                    // Nobody knows whether it hid the letter, so black shows
                    // where one is missing.
                    if on.count_ones() >= MOST && letter.base.is_none() {
                        letter.fate = Fate::Area;
                    }
                    continue;
                }
                cover.hid |= on.count_ones() >= MOST;
                hidden |= on;
            }
            let letter = &mut survey.letters[index];
            letter.covered = hidden.count_ones() >= MOST;
            if letter.covered && letter.fate == Fate::Stays && letter.base.is_none() {
                letter.fate = Fate::Covered;
            }
            Ok(())
        })
    }

    /// Makes the choices that depend on which letters stay.
    pub(super) fn choose_backgrounds(&mut self) -> Result<()> {
        let has_faint = self.covers.found.iter().any(|cover| cover.faint);
        if self.covers.waiting.is_empty() && !has_faint {
            return Ok(());
        }
        self.count_letters_on_covers()?;
        for (cover, waiting) in std::mem::take(&mut self.covers.waiting) {
            let found = &self.covers.found[cover];
            let Some(index) = found.thing else {
                continue;
            };
            let bounds = found.bounds;
            let carries = found.carries > 0 || found.touches >= BACKGROUND;
            let hid = found.hides && found.hid;
            let kind = match self.things[index].item {
                Item::Shading(_) => RedactionObjectKind::Shading,
                _ => RedactionObjectKind::VectorPath,
            };
            match waiting {
                Waiting::Box if hid || carries => {}
                Waiting::Shape if self.covers.found[cover].carries >= BACKGROUND => {}
                Waiting::Box | Waiting::Shape => {
                    self.remove(index, box_of(bounds), kind)?;
                }
                Waiting::Picture if carries && found.is_seen && !found.shows => {
                    self.leave_grey(index, bounds)?;
                }
                Waiting::Picture => {}
            }
        }
        // Text that it covered might show up.
        let shows_up = self.covers.found.iter().any(|cover| {
            let stays = cover
                .thing
                .is_none_or(|thing| matches!(self.things[thing].action, Action::Stays));
            cover.faint && cover.lies_over && !stays
        });
        if shows_up {
            return Err(unsupported(
                self.page_index,
                "something that may hide text lies over it in a redaction area",
            ));
        }
        Ok(())
    }

    fn count_letters_on_covers(&mut self) -> Result<()> {
        self.for_letters_on_covers(SHADING, |survey, index, found| {
            let letter = &survey.letters[index];
            if letter.fate != Fate::Stays
                || letter.base.is_some()
                || matches!(letter.glyph.run.context.state.text_mode, INVISIBLE | 7)
                || letter.is_blank(survey.document)
            {
                return Ok(());
            }
            let colour = &letter.glyph.run.context.state.fill;
            let colour = colour_rgb(survey.document, colour);
            let is_light = colour.is_none_or(|[red, green, blue]| {
                0.3 * red + 0.59 * green + 0.11 * blue >= LIGHT_TEXT
            });
            let mut is_hidden = false;
            for (cover, on) in found.iter().rev() {
                let cover = &mut survey.covers.found[*cover];
                let most = on.count_ones() >= MOST;
                if index < cover.before {
                    cover.shows = true;
                    cover.lies_over |= most;
                    continue;
                }
                cover.carries += usize::from(most);
                cover.touches += usize::from(*on != 0);
                let needs_it = !cover.faint || is_light;
                cover.is_seen |= !is_hidden && *on != 0 && needs_it;
                let stays = cover
                    .thing
                    .is_some_and(|thing| !matches!(survey.things[thing].action, Action::Goes));
                is_hidden |= most && stays && cover.hides && !cover.unknown;
            }
            Ok(())
        })
    }

    /// Whether text that stays is printed on everything that waits.
    pub(super) fn backgrounds_have_text(&mut self) -> Result<bool> {
        self.count_letters_on_covers()?;
        Ok(self.covers.waiting.iter().all(|(cover, waiting)| {
            *waiting != Waiting::Shape || self.covers.found[*cover].carries > 0
        }))
    }

    /// Puts a grey box in the place of a removed picture.
    fn leave_grey(&mut self, index: usize, bounds: Area) -> Result<()> {
        if self.meeting(bounds, false)? == Meeting::Letter {
            return Ok(());
        }
        // In a form under a soft mask it would be faint too: it takes the place of
        // the form if nothing else is in there.
        let Some(index) = self.unmasked(index)? else {
            return Ok(());
        };
        let thing = &mut self.things[index];
        let Some(segment) = rectangle(bounds, thing.grid.base, thing.grid.decimals) else {
            return Ok(());
        };
        let mut context = thing.item.context().clone();
        // Not under a soft mask that is a picture.
        Rc::make_mut(&mut context.scopes)
            .retain(|scope| !matches!(scope, GraphicsScope::Settings(set) if set.mask.is_some()));
        Rc::make_mut(&mut context.state).fill = Rc::new(Colour::Device {
            operator: "g",
            values: vec![0.5],
        });
        thing.action = Action::Becomes(Box::new(PathItem {
            context,
            shape: vec![segment],
            operator: "f",
            uneven: None,
            bounds: box_of(bounds),
            visible: thing.visible,
        }));
        Ok(())
    }

    /// The thing itself, or the outermost form with it that a soft mask lies on.
    /// `None` if something else stays in that form.
    fn unmasked(&mut self, index: usize) -> Result<Option<usize>> {
        let has_mask = |scope: &GraphicsScope| matches!(scope, GraphicsScope::Settings(settings) if settings.mask.is_some());
        let mut masked = None;
        let mut form = self.things[index].form;
        while let Some(item) = self.forms[form].item {
            if item.context.scopes.iter().any(has_mask) {
                masked = Some(form);
            }
            form = self.forms[form].parent;
        }
        let Some(masked) = masked else {
            return Ok(Some(index));
        };
        self.spend(self.forms.len() + self.letters.len() + self.things.len())?;
        // Forms come after the ones that they are in.
        let mut is_inside = vec![false; self.forms.len()];
        is_inside[masked] = true;
        for form in masked + 1..self.forms.len() {
            is_inside[form] = is_inside[self.forms[form].parent];
        }
        let has_text = self
            .letters
            .iter()
            .any(|letter| is_inside[letter.form] && letter.fate == Fate::Stays);
        let has_things = self.things.iter().enumerate().any(|(other, thing)| {
            let is_form = matches!(thing.item, Item::Form(form) if form.content.is_ok());
            is_inside[thing.form]
                && other != index
                && !is_form
                && !matches!(thing.action, Action::Goes)
        });
        Ok((!has_text && !has_things).then_some(self.forms[masked].thing))
    }

    /// Drops what nobody can see: things outside their clip or the page, on the
    /// page and in the forms that are written again, and things that lay wholly
    /// under a picture or comment that goes.
    pub(super) fn choose_hidden_things(&mut self) -> Result<()> {
        let covers: Vec<(Area, usize)> = self
            .covers
            .found
            .iter()
            .filter(|cover| cover.hides && !cover.unknown && cover.others.is_empty())
            .filter(|cover| match &cover.region {
                Region::Picture {
                    from_page, opacity, ..
                } => is_upright(*from_page) && matches!(opacity.get(), Some(ImageOpacity::Opaque)),
                Region::Box => true,
                Region::Path(region) => {
                    region.inside
                        && only_contour(&region.path.shape)
                            .is_some_and(|contour| plain_box(contour, region.base).is_some())
                }
            })
            .filter_map(|cover| match cover.thing {
                None => Some((cover.bounds, usize::MAX)),
                Some(thing) => matches!(self.things[thing].action, Action::Goes)
                    .then_some((cover.bounds, thing)),
            })
            .collect();
        self.spend(self.things.len().saturating_mul(covers.len()))?;
        for index in 0..self.things.len() {
            let thing = &self.things[index];
            if !matches!(thing.action, Action::Stays) {
                continue;
            }
            let (form, item) = (thing.form, thing.item);
            let covered = match thing.visible {
                None => {
                    if !self.is_written(form) {
                        continue;
                    }
                    false
                }
                Some(visible) => {
                    let visible = clipped(grown(area_of(visible), -1.0), thing.clip);
                    let covered = covers
                        .iter()
                        .any(|(cover, over)| index < *over && holds(*cover, visible));
                    if !covered {
                        continue;
                    }
                    true
                }
            };
            if matches!(item, Item::Form(form) if form.content.is_ok()) {
                // Its items are chosen one by one.
                continue;
            }
            self.things[index].action = Action::Goes;
            if covered {
                self.touch(form, item.context());
            }
        }
        Ok(())
    }

    // -- Ends in areas ------------------------------------------------------

    /// Has the filled shapes that stay end where an area starts instead of in
    /// it. Says whether one ended there.
    pub(super) fn take_back_ends(&mut self) -> Result<bool> {
        let mut any = false;
        for index in 0..self.things.len() {
            let action = std::mem::replace(&mut self.things[index].action, Action::Goes);
            let path = match (&action, self.things[index].item) {
                (Action::Becomes(path), _) => Some(&**path),
                (Action::Stays, Item::Path(path)) => Some(path),
                _ => None,
            };
            let path = path.filter(|path| path.fills() && self.areas.meet(path.bounds));
            let verdict = match path {
                Some(path) => self.take_back(index, path)?,
                None => Verdict::Stays,
            };
            any |= !matches!(verdict, Verdict::Stays);
            let changed = self.changed_by(index, verdict, path);
            self.things[index].action = changed.unwrap_or(action);
        }
        Ok(any)
    }

    fn take_back(&mut self, index: usize, path: &PathItem) -> Result<Verdict> {
        let grid = self.things[index].grid;
        let pen = pen_of(path, grid.base);
        self.spend(path.shape.len())?;
        if let Some(boxes) = plain_parts(path, grid.base, pen) {
            let mut left = Vec::with_capacity(boxes.len());
            for area in &boxes {
                left.push(self.seen_beside(*area)?);
            }
            return self.with_parts(path, boxes, left, pen, grid);
        }
        // A shape whose corners all lie outside does not end in an area.
        let areas = self.areas;
        let mut hidden = false;
        for_each_point(&path.shape, grid.base, |point| {
            hidden = hidden || areas.hold(point);
        });
        if !hidden {
            return Ok(Verdict::Stays);
        }
        let around = only_contour(&path.shape)
            .and_then(|contour| fills_its_box(contour, grid.base, ROUNDED_BOX));
        let seen = match around {
            Some(area) => self.seen_beside(grown(area, pen))?,
            None => None,
        };
        Ok(match seen.and_then(|seen| box_in(seen, pen, grid)) {
            Some(shape) => Verdict::Rest(shape, area_of(path.bounds)),
            None => {
                let bounds = path.visible.unwrap_or(path.bounds);
                self.removed.push(RemovedObject {
                    bounds,
                    kind: RedactionObjectKind::VectorPath,
                    hidden_part: false,
                });
                Verdict::Goes
            }
        })
    }

    /// The path with what is `left` of its `boxes`.
    fn with_parts(
        &mut self,
        path: &PathItem,
        mut boxes: Vec<Area>,
        left: Vec<Option<Area>>,
        pen: f64,
        grid: Grid,
    ) -> Result<Verdict> {
        let line = !path.fills();
        let mut parts: Vec<Vec<Segment>> = contours(&path.shape).map(<[Segment]>::to_vec).collect();
        let mut goes = vec![false; boxes.len()];
        let mut changed = false;
        for (index, left) in left.into_iter().enumerate() {
            if left == Some(boxes[index]) {
                continue;
            }
            changed = true;
            let cut = left.and_then(|left| {
                let part = if line {
                    line_in(left, boxes[index], path, pen, grid)
                } else {
                    box_in(left, pen, grid)
                };
                Some((left, part?))
            });
            match cut {
                Some((left, cut)) => {
                    parts[index] = cut;
                    boxes[index] = left;
                }
                None => goes[index] = true,
            }
        }
        if !changed {
            return Ok(Verdict::Stays);
        }
        let cut = PathItem {
            shape: parts.concat(),
            context: path.context.clone(),
            ..*path
        };
        Ok(match self.without(&cut, &boxes, &goes)? {
            Verdict::Stays => Verdict::Rest(cut.shape, boxes[0]),
            verdict => verdict,
        })
    }

    /// What a thing becomes by a verdict about `path`, if that changes it.
    fn changed_by(
        &mut self,
        index: usize,
        verdict: Verdict,
        path: Option<&PathItem>,
    ) -> Option<Action> {
        let changed = match (verdict, path) {
            (Verdict::Goes, _) => Action::Goes,
            (Verdict::Rest(shape, _), Some(path)) => {
                let base = self.things[index].grid.base;
                let reach = grown(reach(&shape, base), pen_of(path, base) + 1.0);
                Action::Becomes(Box::new(PathItem {
                    shape,
                    context: path.context.clone(),
                    bounds: box_of(reach),
                    ..*path
                }))
            }
            _ => return None,
        };
        let thing = &self.things[index];
        self.touch(thing.form, thing.item.context());
        Some(changed)
    }

    // -- Marks of letters ---------------------------------------------------

    /// Takes away the marks for emphasis over and under removed text. There is
    /// one for each letter, so they would say how wide each one was. `runs` are
    /// the letters behind each bar. Says whether there were some.
    pub(super) fn choose_marks(&mut self, bars: &[Bar], runs: &[Vec<usize>]) -> Result<bool> {
        if bars.is_empty() {
            return Ok(false);
        }
        let (mut bars, mut runs) = (bars.to_vec(), runs.to_vec());
        for (bar, run) in Bar::columns(&bars, &runs) {
            bars.push(bar);
            runs.push(run);
        }
        let rows = Rows::new(bars.iter().map(|bar| {
            let reach = bar.surroundings();
            (reach[2], reach[3])
        }));
        // Those beside one bar that look alike: a letter by its font and code,
        // something drawn by the number of its lines.
        let mut found: BTreeMap<(usize, usize, &[u8]), Vec<Mark>> = BTreeMap::new();
        for (index, letter) in self.letters.iter().enumerate() {
            let glyph = letter.glyph;
            if letter.fate != Fate::Stays || !letter.was_seen() || letter.base.is_some() {
                continue;
            }
            let area = around([glyph.start, glyph.end]);
            for bar in near_bars(&rows, &bars, grown(area, 1e-3)) {
                let place = bars[bar].box_of_mark(glyph);
                if glyph.run.line.em <= SMALL_LETTER * bars[bar].em()
                    && let Some((along, height)) = bars[bar].place_of_mark(place)
                    && self.is_symbol(index)
                {
                    let look = (bar, address(&glyph.run.font), glyph.code());
                    found.entry(look).or_default().push(Mark {
                        letter: Some(index),
                        thing: 0,
                        along,
                        height,
                    });
                }
            }
        }
        for (index, thing) in self.things.iter().enumerate() {
            let (Action::Stays, Item::Path(path)) = (&thing.action, thing.item) else {
                continue;
            };
            if near_bars(&rows, &bars, area_of(path.bounds)).is_empty() {
                continue;
            }
            // The bounds of a path have a margin.
            let base = thing.grid.base;
            let area = grown(reach(&path.shape, base), pen_of(path, base));
            for bar in near_bars(&rows, &bars, area) {
                let size = (area[1] - area[0]).max(area[3] - area[2]);
                if size <= SMALL_MARK * bars[bar].em()
                    && let Some((along, height)) = bars[bar].place_of_mark(area)
                {
                    let look = (bar, path.shape.len(), [].as_slice());
                    found.entry(look).or_default().push(Mark {
                        letter: None,
                        thing: index,
                        along,
                        height,
                    });
                }
            }
        }
        let mut chosen = Vec::new();
        for ((bar, ..), mut marks) in found {
            marks.sort_by(|a, b| a.height.total_cmp(&b.height));
            for row in marks.chunk_by(|a, b| b.height - a.height <= SAME_HEIGHT) {
                if let Some(step) = self.are_marks_of(&bars[bar], &runs[bar], row)? {
                    let (from, to) = bars[bar].ends();
                    let is_behind = |mark: &&Mark| (from..to).contains(&(mark.along + step));
                    let row = row.iter().filter(is_behind);
                    chosen.extend(row.map(|mark| (mark.letter, mark.thing)));
                }
            }
        }
        for (letter, thing) in &chosen {
            match letter {
                Some(index) => {
                    let letter = &mut self.letters[*index];
                    letter.fate = Fate::Mark;
                    let (form, glyph) = (letter.form, letter.glyph);
                    self.touch(form, &glyph.run.context);
                }
                None => self.drop_unseen(*thing),
            }
        }
        Ok(!chosen.is_empty())
    }

    /// Whether a letter is a dot, circle or the like.
    fn is_symbol(&self, index: usize) -> bool {
        let text = self.letters[index].glyph.text(self.document);
        text.is_none_or(|text| {
            !text
                .chars()
                .any(|letter| letter.is_alphanumeric() || letter.is_whitespace())
        })
    }

    /// Whether these things of one height are marks on the letters `run` behind
    /// a bar: one on each, and neither the points and signs of a line of small
    /// text nor the marks of other text. Says how far they are beside them.
    fn are_marks_of(&mut self, bar: &Bar, run: &[usize], marks: &[Mark]) -> Result<Option<f64>> {
        self.spend(run.len() + self.letters.len())?;
        let em = bar.em();
        let own = run.iter().filter_map(|index| {
            let cell = bar.cell_of(self.letters[*index].glyph).0;
            let is_blank = self.letters[*index].is_blank(self.document);
            (!is_blank).then(|| Marked::new(cell, !self.is_symbol(*index)))
        });
        let mut own: Vec<Marked> = own.collect();
        in_order(&mut own, em);
        let Some((step, own_alone)) = stand_on(&own, marks, em, bar.ends()) else {
            return Ok(None);
        };
        let places = marks.iter().map(|mark| mark.along);
        let from = places.clone().fold(f64::INFINITY, f64::min) - em;
        let to = places.fold(f64::NEG_INFINITY, f64::max) + em;
        let height = marks[0].height;
        let limit = (bar.middle() - height).abs() - NEARER;
        // The letters of the nearest other line, and how near it is.
        let mut other: Vec<Marked> = Vec::new();
        let mut nearest = (f64::INFINITY, 0.0);
        for (index, letter) in self.letters.iter().enumerate() {
            if letter.fate != Fate::Stays || !letter.was_seen() || letter.is_blank(self.document) {
                continue;
            }
            let (cell, line, middle) = bar.cell_of(letter.glyph);
            if !(from..to).contains(&((cell.0 + cell.1) / 2.0)) {
                continue;
            }
            let is_letter = !self.is_symbol(index);
            if letter.glyph.run.line.em <= SMALL_LETTER * em {
                if is_letter && (line - height).abs() <= SAME_HEIGHT {
                    return Ok(None);
                }
                continue;
            }
            let distance = (middle - height).abs();
            if distance > limit || distance > nearest.0 + SAME_HEIGHT {
                continue;
            }
            if distance < nearest.0 - SAME_HEIGHT || (line - nearest.1).abs() > SAME_HEIGHT {
                other.clear();
            }
            nearest = (distance.min(nearest.0), line);
            other.push(Marked::new(cell, is_letter));
        }
        in_order(&mut other, em);
        let everywhere = (f64::NEG_INFINITY, f64::INFINITY);
        // The better fit counts. On a grid the marks may be those of the nearer
        // text: beside the removed text they tell nothing that its bar does not.
        let is_own = stand_on(&other, marks, em, everywhere).is_none_or(|(_, alone)| {
            own_alone < alone || own_alone == alone && !are_on_grid(&own, em)
        });
        Ok(is_own.then_some(step))
    }

    // -- Ends behind bars ---------------------------------------------------

    /// Cuts underlines, highlights and other small things back to where a bar
    /// starts or ends, and widens clips to there.
    pub(super) fn cut_at_bars(&mut self, bars: &[Bar]) -> Result<()> {
        if bars.is_empty() {
            return Ok(());
        }
        let rows = Rows::new(bars.iter().map(|bar| {
            let reach = bar.surroundings();
            (reach[2], reach[3])
        }));
        for index in 0..self.things.len() {
            // Taken out so that it can be looked at while others are.
            let action = std::mem::replace(&mut self.things[index].action, Action::Goes);
            let thing = &self.things[index];
            let path = match (&action, thing.item) {
                (Action::Becomes(path), _) => Some(&**path),
                (Action::Stays, Item::Path(path)) => Some(path),
                _ => None,
            };
            let place = match (path, thing.item) {
                _ if matches!(action, Action::Goes) => None,
                (Some(path), _) => Some(area_of(path.bounds)),
                (None, Item::Image(image)) => Some(grown(area_of(image.bounds), -1.0)),
                (None, Item::Shading(_)) => thing.clip,
                _ => None,
            };
            let mut near = place.map_or(Vec::new(), |place| near_bars(&rows, bars, place));
            if let Some(place) = place {
                self.leave_other_text(bars, &mut near, place)?;
            }
            let verdict = match (path, place) {
                _ if near.is_empty() => Verdict::Stays,
                (Some(path), _) => self.cut_path(index, path, bars, &near)?,
                (None, Some(place)) if near.iter().any(|bar| bars[*bar].hides_end(place)) => {
                    Verdict::Goes
                }
                _ => Verdict::Stays,
            };
            if !matches!(verdict, Verdict::Stays)
                && let Some(place) = place
                && near.iter().any(|bar| bars[*bar].is_behind_words(place))
            {
                self.removed.push(RemovedObject {
                    bounds: box_of(place),
                    kind: kind_of(self.things[index].item),
                    hidden_part: false,
                });
            }
            let changed = self.changed_by(index, verdict, path);
            self.things[index].action = changed.unwrap_or(action);
        }
        self.widen_clips(bars, &rows)?;
        self.close_gaps(bars, &rows)
    }

    fn cut_path(
        &mut self,
        index: usize,
        path: &PathItem,
        bars: &[Bar],
        near: &[usize],
    ) -> Result<Verdict> {
        self.spend(near.len().saturating_mul(1 + path.shape.len()))?;
        let grid = self.things[index].grid;
        let pen = pen_of(path, grid.base);
        let Some(boxes) = plain_parts(path, grid.base, pen) else {
            let place = grown(reach(&path.shape, grid.base), pen);
            let hidden = near.iter().any(|bar| bars[*bar].hides_end(place));
            return Ok(if hidden {
                Verdict::Goes
            } else {
                Verdict::Stays
            });
        };
        let line = !path.fills();
        let black = is_black(colour_rgb(self.document, &path.context.state.fill));
        let mut kept = Vec::with_capacity(boxes.len());
        for area in &boxes {
            let mut left = Some(*area);
            for bar in near {
                left = left.and_then(|area| bars[*bar].cut(area, black && !line));
            }
            // An old black box over text stays as it is.
            if left == Some(*area) || self.hides_a_letter(index, *area)? {
                kept.push(Some(*area));
                continue;
            }
            // The end of a bar can be in an area.
            let left = match left {
                Some(left) => self.seen_beside(left)?,
                None => None,
            };
            kept.push(match left {
                None => None,
                Some(left) => match self.meeting(left, line)? {
                    Meeting::Letter => None,
                    Meeting::Corner if line || !black => None,
                    _ => Some(left),
                },
            });
        }
        self.with_parts(path, boxes, kept, pen, grid)
    }

    /// Leaves out the bars that are near the thing at `place`, but not as near
    /// as other text that it may belong to.
    fn leave_other_text(&mut self, bars: &[Bar], near: &mut Vec<usize>, place: Area) -> Result<()> {
        if !near.iter().any(|bar| bars[*bar].is_far(place)) {
            return Ok(());
        }
        self.spend(self.letters.len().saturating_mul(near.len()))?;
        near.retain(|bar| {
            let bar = &bars[*bar];
            !bar.is_far(place)
                || !self.letters.iter().any(|letter| {
                    letter.fate == Fate::Stays
                        && letter.was_seen()
                        && bar.has_other_text(place, letter.glyph)
                })
        });
        Ok(())
    }

    /// Whether the box `area` of a thing hides a letter that stays.
    fn hides_a_letter(&mut self, index: usize, area: Area) -> Result<bool> {
        let thing = &self.things[index];
        let before = thing.before;
        if !thing.hides {
            return Ok(false);
        }
        self.spend(before)?;
        Ok(self.letters[..before].iter().any(|letter| {
            let on = |point: &&Point| has_point(area, **point);
            letter.fate == Fate::Stays
                && !letter.is_unseen()
                && points_of(letter.glyph).iter().filter(on).count() >= MOST as usize
        }))
    }

    /// The box of a clip, or of a form without `clip`, widened to the ends of the
    /// bars that it ends behind. `None` when it ends behind none.
    fn widened(
        &mut self,
        clip: Option<&Rc<ClipPath>>,
        whole: Area,
        bars: &[Bar],
        rows: &Rows,
    ) -> Result<Option<Area>> {
        let near = near_bars(rows, bars, whole);
        self.spend(near.len())?;
        let mut area = whole;
        for bar in near {
            area = bars[bar].widened(area);
        }
        if area == whole {
            return Ok(None);
        }
        // The end of a bar can be in an area.
        let mut used = BTreeSet::new();
        let seen = self.seen_beside_using(area, &mut used)?;
        match clip {
            Some(clip) => {
                let ends = self.clips.ends.entry(address(clip)).or_default();
                ends.append(&mut used);
            }
            None => self.needed.append(&mut used),
        }
        Ok(seen)
    }

    /// Takes the gaps behind bars out of clips that are a box with small gaps in
    /// it or the strips between such gaps, and widens the boxes of a clip that is
    /// made of several.
    fn close_gaps(&mut self, bars: &[Bar], rows: &Rows) -> Result<()> {
        for clip in std::mem::take(&mut self.clips.pieces) {
            if !self.is_written(clip.form) {
                continue;
            }
            let changed = self.clips.changed.get(&address(&clip.path));
            let path = Rc::clone(changed.unwrap_or(&clip.path));
            let base = clip.grid.base;
            let near = near_bars(rows, bars, reach(&path.shape, base));
            self.spend(path.shape.len().saturating_mul(1 + near.len()))?;
            let joined = if near.is_empty() {
                None
            } else {
                joined_strips(&path.shape, clip.grid, |gap| {
                    Ok(near.iter().any(|bar| bars[*bar].hides_gap(gap)))
                })?
            };
            let pieces: Vec<(&[Segment], Area)> = contours(joined.as_ref().unwrap_or(&path.shape))
                .map(|piece| (piece, reach(piece, base)))
                .collect();
            let whole = largest(pieces.iter().map(|(_, area)| *area)).unwrap_or_default();
            let mut kept: Vec<Vec<Segment>> = Vec::with_capacity(pieces.len());
            // The numbers of the kept pieces with these sides.
            let mut places: HashMap<[u64; 4], Vec<usize>> = HashMap::new();
            for (piece, area) in &pieces {
                if is_gap(*area, whole) {
                    let near = near_bars(rows, bars, *area);
                    self.spend(near.len())?;
                    if !near.iter().any(|bar| bars[*bar].hides_gap(*area)) {
                        kept.push(piece.to_vec());
                    }
                    continue;
                }
                let is_box = plain_box(piece, base).is_some();
                let wide = match is_box {
                    true => self.widened(Some(&clip.path), *area, bars, rows)?,
                    false => None,
                };
                let wide = wide.and_then(|area| box_like(piece, area, clip.grid));
                let piece = wide.map_or_else(|| piece.to_vec(), |wide| vec![wide]);
                // Zero has one spelling after the sum.
                let sides = reach(&piece, base).map(|side| (side + 0.0).to_bits());
                let same = places.entry(sides).or_default();
                let steps = same.len();
                if !same.iter().any(|index| kept[*index] == piece) {
                    same.push(kept.len());
                    kept.push(piece);
                }
                self.spend(steps)?;
            }
            let painted = if !near.is_empty() && (joined.is_some() || kept.len() == 1) {
                self.painted_under(&clip.path)?
            } else {
                None
            };
            if joined.is_some()
                && let Some(mut ends) = painted
            {
                // Strips end where the line does: a gap can be at its end. That
                // end is seen, and no area has to be black for it.
                self.clips.ends.remove(&address(&clip.path));
                let across = if whole[3] - whole[2] <= NARROW_GAP {
                    2
                } else {
                    0
                };
                (ends[across], ends[across + 1]) = (f64::NEG_INFINITY, f64::INFINITY);
                kept.retain_mut(|piece| {
                    let area = common(reach(piece, base), ends);
                    let strip = rectangle(area, base, clip.grid.decimals);
                    *piece = Vec::from_iter(strip);
                    !is_empty(area)
                });
            }
            if let [piece] = kept.as_slice()
                && painted.is_some_and(|all| holds(grown(reach(piece, base), SAME_EDGE), all))
            {
                self.clips.idle.insert(address(&clip.path));
            }
            let shape = kept.concat();
            if shape == path.shape || shape.is_empty() {
                continue;
            }
            if kept.len() == 1 && only_contour(&path.shape).is_none() {
                self.clips.closed.insert(address(&clip.path), whole);
            }
            self.change_clip_to(&clip.path, shape);
        }
        Ok(())
    }

    /// The box around the paths that a clip is for. `None` when there are none, or
    /// other things.
    fn painted_under(&mut self, clip: &Rc<ClipPath>) -> Result<Option<Area>> {
        self.spend(self.things.len() + self.letters.len())?;
        let is_under = |context: &Context| {
            let mut scopes = context.scopes.iter();
            scopes.any(|scope| matches!(scope, GraphicsScope::Clip(own) if Rc::ptr_eq(own, clip)))
        };
        if self
            .letters
            .iter()
            .any(|letter| letter.fate == Fate::Stays && is_under(&letter.glyph.run.context))
        {
            return Ok(None);
        }
        let mut painted = None;
        for thing in &self.things {
            let path = match (&thing.action, thing.item) {
                (Action::Goes, _) => continue,
                (Action::Becomes(path), _) => Some(&**path),
                (_, Item::Path(path)) => Some(path),
                _ => None,
            };
            if !is_under(thing.item.context()) {
                continue;
            }
            let Some(path) = path else {
                return Ok(None);
            };
            let base = thing.grid.base;
            let place = grown(reach(&path.shape, base), pen_of(path, base));
            painted = Some(painted.map_or(place, |all| common_hull(all, place)));
        }
        Ok(painted)
    }

    fn widen_clips(&mut self, bars: &[Bar], rows: &Rows) -> Result<()> {
        for clip in std::mem::take(&mut self.clips.boxes) {
            if !self.is_written(clip.form) {
                continue;
            }
            let Some(area) = self.widened(clip.path.as_ref(), clip.area, bars, rows)? else {
                continue;
            };
            match &clip.path {
                Some(path) => {
                    self.change_clip(path, area, clip.grid);
                }
                None => self.change_form_box(clip.form, area, clip.grid),
            }
        }
        Ok(())
    }
}

/// The upright box `area` on the page, drawn in the same direction as `piece`:
/// a box in another one is a gap in it only when they differ.
fn box_like(piece: &[Segment], area: Area, grid: Grid) -> Option<Segment> {
    let segment = rectangle(area, grid.base, grid.decimals)?;
    if let Segment::Rect((x, y), width, height) = segment
        && runs_clockwise(piece)
    {
        let right = round(x + width, grid.decimals);
        return Some(Segment::Rect((right, y), -width, height));
    }
    Some(segment)
}

/// The boxes of a clip that is a thin strip with gaps in it, in their order and
/// without the gaps that are `hidden`. Where a gap is not as high as the strip,
/// there are boxes above and below it. `None` for any other clip.
fn joined_strips(
    shape: &[Segment],
    grid: Grid,
    mut hidden: impl FnMut(Area) -> Result<bool>,
) -> Result<Option<Vec<Segment>>> {
    let boxes = contours(shape).map(|piece| plain_box(piece, grid.base));
    let Some(mut boxes) = boxes.collect::<Option<Vec<Area>>>() else {
        return Ok(None);
    };
    let whole = reach(shape, grid.base);
    let is_thin = |side: &usize| whole[side + 1] - whole[*side] <= NARROW_GAP;
    let Some(across) = [2, 0].into_iter().find(is_thin) else {
        return Ok(None);
    };
    let along = 2 - across;
    boxes.sort_by(|a, b| {
        let order = a[across].total_cmp(&b[across]);
        order.then(a[along].total_cmp(&b[along]))
    });
    let mut joined: Vec<Area> = Vec::with_capacity(boxes.len());
    for area in boxes {
        if let Some(last) = joined.last_mut() {
            let is_level = (0..2).all(|side| last[across + side] == area[across + side]);
            let side = if is_level { along } else { across };
            if area[side] < last[side + 1] - SAME_EDGE {
                return Ok(None);
            }
            if is_level {
                let mut gap = area;
                (gap[along], gap[along + 1]) = (last[along + 1], area[along]);
                if hidden(gap)? {
                    last[along + 1] = area[along + 1];
                    continue;
                }
            }
        }
        joined.push(area);
    }
    // One box again where no gap is left.
    joined.dedup_by(|next, last| {
        let is_same = last[along] == next[along] && last[along + 1] == next[along + 1];
        let is_on = is_same && next[across] - last[across + 1] < SAME_EDGE;
        if is_on {
            last[across + 1] = next[across + 1];
        }
        is_on
    });
    let strips = joined.into_iter();
    Ok(strips
        .map(|area| rectangle(area, grid.base, grid.decimals))
        .collect())
}

fn largest(areas: impl Iterator<Item = Area>) -> Option<Area> {
    let size = |area: Area| (area[1] - area[0]) * (area[3] - area[2]);
    areas.max_by(|a, b| size(*a).total_cmp(&size(*b)))
}

/// Whether a piece of a clip is a gap in the largest one, `whole`.
fn is_gap(area: Area, whole: Area) -> bool {
    area != whole && holds(whole, area)
}

fn is_narrow(area: Area) -> bool {
    (area[1] - area[0]).min(area[3] - area[2]) <= NARROW_GAP
}

/// The clips of a page after the choice, for [`super::Taker`].
pub(super) struct ChangedClips {
    changed: BTreeMap<usize, Rc<ClipPath>>,
    closed: BTreeMap<usize, Area>,
    idle: BTreeSet<usize>,
    boxes: BTreeMap<usize, Area>,
}

impl Clips {
    pub(super) fn into_changed(self) -> ChangedClips {
        let boxes = self.kinds.iter().filter_map(|(clip, kind)| match kind {
            ClipKind::Box(area, _) => Some((*clip, *area)),
            _ => None,
        });
        ChangedClips {
            boxes: boxes.collect(),
            changed: self.changed,
            closed: self.closed,
            idle: self.idle,
        }
    }
}

impl ChangedClips {
    pub(super) fn is_empty(&self) -> bool {
        self.changed.is_empty()
    }

    /// What a clip became, if that is something else.
    pub(super) fn get(&self, clip: &Rc<ClipPath>) -> Option<&Rc<ClipPath>> {
        self.changed.get(&address(clip))
    }

    /// Whether `clip` leaves all that the other clips in `scopes` do.
    pub(super) fn is_idle(&self, clip: &Rc<ClipPath>, scopes: &[GraphicsScope]) -> bool {
        if self.idle.contains(&address(clip)) {
            return true;
        }
        let Some(area) = self.closed.get(&address(clip)) else {
            return false;
        };
        scopes.iter().any(|scope| {
            matches!(scope, GraphicsScope::Clip(other)
                if self.boxes.get(&address(other))
                    .is_some_and(|other| holds(grown(*area, SAME_EDGE), *other)))
        })
    }
}

fn layers_of(context: &Context) -> impl Iterator<Item = &Resource> {
    context.marked.iter().filter_map(|scope| match scope {
        MarkedScope::Layer(layer) => Some(layer),
        MarkedScope::ActualText(_) => None,
    })
}

fn kind_of(item: &Item) -> RedactionObjectKind {
    match item {
        Item::Glyph(_) | Item::TextClip(..) => RedactionObjectKind::Text,
        Item::Path(_) => RedactionObjectKind::VectorPath,
        Item::Shading(_) => RedactionObjectKind::Shading,
        Item::Form(_) => RedactionObjectKind::FormXObject,
        Item::Image(image) => match image.source {
            ImageSource::XObject(_) => RedactionObjectKind::ImageXObject,
            ImageSource::Inline(..) => RedactionObjectKind::InlineImage,
        },
    }
}

fn clipped(area: Area, clip: Option<Area>) -> Area {
    clip.map_or(area, |clip| common(area, clip))
}

/// Whether a blend mode paints over what is there.
pub(super) fn is_normal(document: &Document, mode: &Object) -> bool {
    let name = match deref(document, mode) {
        Ok(Object::Array(modes)) => modes
            .first()
            .and_then(|mode| deref(document, mode).ok()?.as_name().ok()),
        Ok(mode) => mode.as_name().ok(),
        Err(_) => None,
    };
    name.is_none_or(|name| matches!(name, b"Normal" | b"Compatible"))
}

/// How far a line reaches to each side on the page, zero for a fill.
pub(super) fn pen_of(path: &PathItem, base: Matrix) -> f64 {
    if !path.strokes() {
        return 0.0;
    }
    let scale = |[a, b, c, d]: [f64; 4]| a.hypot(b).max(c.hypot(d));
    let own = path.uneven.map_or(1.0, scale);
    path.context.state.line_width / 2.0 * own * scale([base.a, base.b, base.c, base.d])
}

/// The places of the pieces of a path that is made of plain boxes, or of level
/// and upright lines.
fn plain_parts(path: &PathItem, base: Matrix, pen: f64) -> Option<Vec<Area>> {
    let beyond_ends = path.context.state.line_cap != 0;
    contours(&path.shape)
        .map(|contour| {
            if path.fills() {
                return Some(grown(plain_box(contour, base)?, pen));
            }
            let line = plain_line(contour, base)?;
            let wide = grown(line, pen);
            let level = line[1] - line[0] >= line[3] - line[2];
            Some(match (beyond_ends, level) {
                (true, _) => wide,
                (false, true) => [line[0], line[1], wide[2], wide[3]],
                (false, false) => [wide[0], wide[1], line[2], line[3]],
            })
        })
        .collect()
}

/// A plain box with the place `area`, line around it included, in the
/// coordinates of its content.
fn box_in(area: Area, pen: f64, grid: Grid) -> Option<Vec<Segment>> {
    let inner = grown(area, -pen);
    if is_empty(inner) {
        return None;
    }
    Some(vec![rectangle(inner, grid.base, grid.decimals)?])
}

/// The same for what is left of the plain line of `path` that was at `whole`.
/// `None` for a rest that is shorter than the line is thick.
fn line_in(area: Area, whole: Area, path: &PathItem, pen: f64, grid: Grid) -> Option<Vec<Segment>> {
    let is_level = |[left, right, bottom, top]: Area| right - left >= top - bottom;
    if is_level(area) != is_level(whole) {
        return None;
    }
    let [left, right, bottom, top] = if path.context.state.line_cap == 0 {
        area
    } else {
        grown(area, -pen)
    };
    let (middle, center) = ((bottom + top) / 2.0, (left + right) / 2.0);
    let (ends, length) = if is_level(whole) {
        ([(left, middle), (right, middle)], right - left)
    } else {
        ([(center, bottom), (center, top)], top - bottom)
    };
    if length <= 0.0 {
        return None;
    }
    let back = inverted(grid.base)?;
    let [from, to] = ends.map(|(x, y)| {
        let (x, y) = back.point(x, y);
        (round(x, grid.decimals), round(y, grid.decimals))
    });
    Some(vec![Segment::Move(from), Segment::Line(to)])
}

fn near_bars(rows: &Rows, bars: &[Bar], place: Area) -> Vec<usize> {
    let mut near: Vec<usize> = rows
        .near(place[2], place[3])
        .filter(|index| {
            let reach = bars[*index].surroundings();
            reach[0] < place[1] && place[0] < reach[1]
        })
        .collect();
    near.sort_unstable();
    near.dedup();
    near
}

/// Whether a picture hides what is under this point of its unit square.
fn picture_paints(opacity: &ImageOpacity, (across, up): Point, least: f64) -> bool {
    if !(0.0..=1.0).contains(&across) || !(0.0..=1.0).contains(&up) {
        return false;
    }
    let ImageOpacity::Samples {
        width,
        height,
        alpha,
    } = opacity
    else {
        return true;
    };
    let nearest = |share: f64, count: u32| {
        ((share * f64::from(count)) as usize).min((count as usize).saturating_sub(1))
    };
    let index = nearest(1.0 - up, *height) * *width as usize + nearest(across, *width);
    alpha
        .get(index)
        .is_none_or(|value| f64::from(*value) >= least * 255.0)
}
