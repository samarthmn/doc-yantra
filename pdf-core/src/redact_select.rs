//! Chooses what a redaction removes from a page and takes it out of the list
//! that `redact_ir` reads.
//!
//! Text is removed letter by letter. A letter goes when
//!
//! - its box meets an area, also where a clip or the page edge hides it, or its
//!   middle lies in an area that crosses the middle of its line;
//! - it is a blank between removed letters or at the end of what they leave, or
//!   mostly hidden, right beside a removed letter;
//! - it is a dot or the like over or under a removed letter, for emphasis;
//! - it is invisible and lies on a picture that goes;
//! - something opaque that was painted later in an area hides it; or
//! - nothing of it can be seen at all.
//!
//! A mark without a width of its own, such as an accent, goes and stays with
//! its letter. Lines are put together from places on the page and not from the
//! order of drawing, and run through forms.
//!
//! What becomes of everything else is in `objects`, and of copies of the removed
//! text that nobody sees in `copies`.

mod copies;
mod objects;
mod pictures;

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::rc::Rc;

use lopdf::{Document, ObjectId};

use objects::{Action, Budget, ChangedClips, Clips, Covers, MAX_STEPS, Place, Thing};
pub(crate) use objects::{Drawing, RemovedObject};
pub(crate) use pictures::{RemovedPicture, Search};

use crate::error::Result;
use crate::redact_bars::{Bar, Directions, LARGE, NEAR, Rows};
use crate::redact_copies::{Matcher, RemovedText, check_size};
use crate::redact_ir::{
    ContentList, Context, FormItem, Glyph, GraphicsScope, Item, MarkedScope, Point, TextRun,
};
use crate::redact_pure::unsupported;
use crate::redact_shapes::{Area, area_of, has_point, meets_turned};
use crate::redact_types::BoxPts;

/// Written pages may differ from their source by this much, in points. What is
/// this close to an area counts as in it, so that the check of the written page
/// comes to the same answer.
pub(crate) const PLACE_TOLERANCE: f32 = 0.02;
/// A gap of more than this many font sizes separates two pieces of a line.
const LINE_GAP: f64 = 3.0;
/// How far baselines on one line may be apart, in sizes of the larger and of
/// the smaller letter. A raised letter is near for both; the next line beside a
/// large first letter is not.
const SAME_LINE: f64 = 0.5;
const SAME_LINE_SMALL: f64 = 0.9;
/// Letters whose baselines are this close, in sizes of the smaller one, are in
/// one row, such as a letter and the accent over it.
const SAME_ROW: f64 = 0.35;
/// The area for a phrase starts up to 0.1 font sizes inside it, which can be
/// beyond the middle of a narrow first letter. An area this close to where a
/// letter starts or ends holds its middle.
const NARROW: f64 = 0.11;
/// How far a mark may stand from the cell of its letter, in font sizes: drawn
/// right before or after it, or anywhere else on the page.
const MARK_REACH: f64 = 0.25;
const LONE_MARK_REACH: f64 = 0.05;
/// A mark without an outline is in an area that reaches this far beyond its
/// place, in font sizes. Less can be an area that starts at the next letter.
const MARK_DEPTH: f64 = 0.1;
/// Nothing before this character is a mark that has to stand on a letter.
const FIRST_MODIFIER: char = '\u{2B0}';
/// The invisible text rendering mode.
const INVISIBLE: i64 = 3;

/// Why a letter goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    Stays,
    /// It is in an area.
    Area,
    /// It belongs to a letter that is.
    Beside,
    /// It is a mark for emphasis on one. How many there were is told nowhere.
    Mark,
    /// It is the text of a removed picture.
    Picture,
    /// Something in an area was painted over it.
    Covered,
    /// Nobody can see it.
    Hidden,
}

struct Letter<'a> {
    glyph: &'a Glyph,
    /// The form it is in, by its place in [`Survey::forms`].
    form: usize,
    /// Later content is clipped to it.
    clips: bool,
    /// Something in an area was painted over it.
    covered: bool,
    /// It has no width of its own and may stand on another letter.
    is_mark: bool,
    fate: Fate,
    /// The letter that this mark belongs to.
    base: Option<usize>,
}

/// Whether a glyph is drawn without moving on, like an accent. Letters and
/// digits do not become accents because their font gives them no width.
fn is_mark(glyph: &Glyph, document: &Document) -> bool {
    let (start, end) = (glyph.start, glyph.end);
    (end.0 - start.0).hypot(end.1 - start.1) < 1e-6
        && (glyph.own_outline
            || !glyph.text(document).is_some_and(|text| {
                text.chars()
                    .any(|letter| letter < FIRST_MODIFIER && letter.is_alphanumeric())
            }))
}

impl Letter<'_> {
    fn is_unseen(&self) -> bool {
        self.glyph.visible.is_none()
    }

    /// Whether a reader saw it, as far as is known.
    fn was_seen(&self) -> bool {
        !self.is_unseen() && !self.covered && self.glyph.run.context.state.text_mode != INVISIBLE
    }

    fn is_mostly_hidden(&self) -> bool {
        self.glyph
            .visible
            .is_none_or(|visible| visible.area() < 0.5 * self.glyph.bounds.area())
    }

    fn is_blank(&self, document: &Document) -> bool {
        self.glyph
            .text(document)
            .is_some_and(|text| text.chars().all(char::is_whitespace))
    }
}

/// A form, or the page itself as the first one.
struct FormPlace<'a> {
    parent: usize,
    item: Option<&'a FormItem>,
    /// Its place in [`Survey::things`].
    thing: usize,
    content: &'a ContentList,
    /// Something in it goes because of the areas.
    touched: bool,
    /// It is written again for another reason.
    written: bool,
}

/// What a page draws, in one row.
struct Survey<'a> {
    document: &'a Document,
    page_index: u32,
    areas: &'a Areas,
    letters: Vec<Letter<'a>>,
    directions: Directions,
    forms: Vec<FormPlace<'a>>,
    /// Every item that is no letter, in order.
    things: Vec<Thing<'a>>,
    clips: Clips,
    covers: Covers<'a>,
    budget: Budget,
    removed: Vec<RemovedObject>,
    removed_ids: BTreeSet<ObjectId>,
    removed_pictures: Vec<RemovedPicture>,
    /// The bounds of removed pictures and old black boxes: invisible text on
    /// them goes.
    pictures: Vec<BoxPts>,
    /// Texts that stand for something that goes, by address.
    replaced: BTreeSet<usize>,
    /// The areas that have to be black as they were asked for: something was
    /// removed there that has no bar.
    needed: BTreeSet<usize>,
}

/// The areas to clear, and a quick way to find those near a box.
pub(crate) struct Areas {
    boxes: Vec<BoxPts>,
    rows: Rows,
    /// See [`Self::with_new_fonts`].
    new_fonts: bool,
}

impl Areas {
    /// `margin` widens every area. One below zero makes it smaller, but leaves
    /// at least half of it.
    pub(crate) fn new(boxes: &[BoxPts], margin: f32) -> Self {
        let boxes: Vec<BoxPts> = boxes
            .iter()
            .map(|area| {
                let across = margin.max((area.left - area.right) / 4.0);
                let up = margin.max((area.bottom - area.top) / 4.0);
                BoxPts {
                    left: area.left - across,
                    right: area.right + across,
                    bottom: area.bottom - up,
                    top: area.top + up,
                }
            })
            .collect();
        let rows = Rows::new(
            boxes
                .iter()
                .map(|area| (f64::from(area.bottom), f64::from(area.top))),
        );
        Self {
            boxes,
            rows,
            new_fonts: false,
        }
    }

    /// For a page whose fonts were written again and whose letters are known to
    /// be those that were chosen to stay. Such a font has the height of the
    /// letters it has now. Where a letter has no box of its own, that height
    /// does not say again whether it is in an area.
    pub(crate) fn with_new_fonts(self, new_fonts: bool) -> Self {
        Self { new_fonts, ..self }
    }

    fn near(&self, low: f64, high: f64) -> impl Iterator<Item = &BoxPts> {
        self.rows.near(low, high).map(|index| &self.boxes[index])
    }

    /// Whether a point is in one of them.
    fn hold(&self, (x, y): Point) -> bool {
        self.near(y, y)
            .any(|area| has_point(area_of(*area), (x, y)))
    }

    pub(crate) fn meet(&self, bounds: BoxPts) -> bool {
        self.near(f64::from(bounds.bottom), f64::from(bounds.top))
            .any(|area| area.intersects(bounds.left, bounds.right, bounds.bottom, bounds.top))
    }

    /// What of a box can be seen beside the areas: a side that lies wholly in
    /// areas is moved back to where they end. `None` if nothing is left. Notes
    /// the areas that it was moved to in `used`, and counts its `steps`.
    fn seen_beside(
        &self,
        place: Area,
        used: &mut BTreeSet<usize>,
        steps: &mut usize,
    ) -> Option<Area> {
        let mut left = place;
        let mut moved = true;
        while moved && *steps < MAX_STEPS {
            moved = false;
            for side in 0..4 {
                // The side lies at `at`, and from `low` to `high` across.
                let across = if side < 2 { 2 } else { 0 };
                let (at, low, high) = (left[side], left[across], left[across + 1]);
                let near = self.rows.near(left[2], left[3]);
                let mut over: Vec<(f64, f64, usize)> = near
                    .filter_map(|index| {
                        *steps += 1;
                        let area = area_of(self.boxes[index]);
                        let along = [area[side & 2], area[(side & 2) + 1]];
                        let (from, to) = (area[across], area[across + 1]);
                        (along[0] < at && at < along[1] && from <= high && low <= to)
                            .then_some((from, to, index))
                    })
                    .collect();
                over.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut reached = low;
                for (from, to, _) in &over {
                    if *from <= reached {
                        reached = reached.max(*to);
                    }
                }
                if over.is_empty() || over[0].0 > low || reached < high {
                    continue;
                }
                // To the first end of one of them.
                let ends = over
                    .iter()
                    .map(|(.., index)| area_of(self.boxes[*index])[side ^ 1]);
                left[side] = if side % 2 == 0 {
                    ends.fold(f64::INFINITY, f64::min)
                } else {
                    ends.fold(f64::NEG_INFINITY, f64::max)
                };
                used.extend(over.iter().map(|(.., index)| *index));
                moved = true;
                if left[0] >= left[1] || left[2] >= left[3] {
                    return None;
                }
            }
        }
        Some(left)
    }

    fn meet_glyph(&self, glyph: &Glyph) -> bool {
        self.on_glyph(glyph).next().is_some()
    }

    /// The numbers of the areas that meet the box of a letter.
    fn on_glyph(&self, glyph: &Glyph) -> impl Iterator<Item = usize> {
        let bounds = glyph.bounds;
        self.rows
            .near(f64::from(bounds.bottom), f64::from(bounds.top))
            .filter(move |index| {
                let area = &self.boxes[*index];
                area.intersects(bounds.left, bounds.right, bounds.bottom, bounds.top)
                    && glyph
                        .turned
                        .as_ref()
                        .is_none_or(|corners| meets_turned(area_of(*area), corners))
            })
    }

    fn hit(&self, letter: &Letter<'_>) -> bool {
        let glyph = letter.glyph;
        if letter.base.is_some() {
            return if glyph.own_outline {
                self.meet_glyph(glyph)
            } else {
                self.hold_pen(glyph)
            };
        }
        self.meet_glyph(glyph) && (glyph.own_outline || !self.new_fonts) || self.hold_middle(glyph)
    }

    /// Whether an area holds the place of a mark. Without an outline nothing
    /// else is known of it, and most often its letter ends there and the next
    /// one starts.
    fn hold_pen(&self, glyph: &Glyph) -> bool {
        let line = &glyph.run.line;
        let [low, high] = line.band();
        let place = (
            glyph.start.0 + glyph.run.rise.0 + (low.0 + high.0) / 2.0,
            glyph.start.1 + glyph.run.rise.1 + (low.1 + high.1) / 2.0,
        );
        let depth = MARK_DEPTH * line.em;
        let depth = [(line.along.0 * depth).abs(), (line.along.1 * depth).abs()];
        self.near(place.1, place.1).any(|area| {
            let [left, right, bottom, top] = area_of(*area);
            let shrunk = [
                left + depth[0],
                right - depth[0],
                bottom + depth[1],
                top - depth[1],
            ];
            has_point(shrunk, place)
        })
    }

    /// Whether an area holds the middle of the pen cell and crosses the middle
    /// of the line. Finds letters whose box says little: quotes, commas, blanks
    /// and those of fonts with a wrong height.
    fn hold_middle(&self, glyph: &Glyph) -> bool {
        let line = &glyph.run.line;
        let middle = (
            (glyph.start.0 + glyph.end.0) / 2.0 + glyph.run.rise.0,
            (glyph.start.1 + glyph.end.1) / 2.0 + glyph.run.rise.1,
        );
        let [low, high] = line.band().map(|(x, y)| (middle.0 + x, middle.1 + y));
        let width = (glyph.end.0 - glyph.start.0).hypot(glyph.end.1 - glyph.start.1);
        let margin = (NARROW * line.em - width / 2.0).max(0.0);
        let margin = ((line.along.0 * margin).abs(), (line.along.1 * margin).abs());
        self.near(low.1.min(high.1) - margin.1, low.1.max(high.1) + margin.1)
            .any(|area| {
                segment_meets(
                    low,
                    high,
                    [
                        f64::from(area.left) - margin.0,
                        f64::from(area.right) + margin.0,
                        f64::from(area.bottom) - margin.1,
                        f64::from(area.top) + margin.1,
                    ],
                )
            })
    }
}

/// Whether the line from `a` to `b` meets the box `[left, right, bottom, top]`.
fn segment_meets(a: Point, b: Point, [left, right, bottom, top]: [f64; 4]) -> bool {
    let (mut enters, mut leaves) = (0.0f64, 1.0f64);
    for (from, to, low, high) in [(a.0, b.0, left, right), (a.1, b.1, bottom, top)] {
        let step = to - from;
        if step.abs() < 1e-9 {
            if from <= low || from >= high {
                return false;
            }
            continue;
        }
        let (first, second) = ((low - from) / step, (high - from) / step);
        enters = enters.max(first.min(second));
        leaves = leaves.min(first.max(second));
    }
    enters < leaves
}

impl<'a> Survey<'a> {
    /// Goes through everything a page draws and chooses the objects that go,
    /// as far as that does not depend on the letters.
    fn of(
        document: &'a Document,
        page_index: u32,
        content: &'a ContentList,
        areas: &'a Areas,
    ) -> Result<Self> {
        let mut survey = Self {
            document,
            page_index,
            areas,
            letters: Vec::new(),
            forms: vec![FormPlace {
                parent: 0,
                item: None,
                thing: 0,
                content,
                touched: false,
                written: true,
            }],
            things: Vec::new(),
            clips: Clips::default(),
            covers: Covers::default(),
            budget: Budget::new(),
            removed: Vec::new(),
            removed_ids: BTreeSet::new(),
            removed_pictures: Vec::new(),
            pictures: Vec::new(),
            replaced: BTreeSet::new(),
            directions: Directions::default(),
            needed: BTreeSet::new(),
        };
        survey.add(content, Place::PAGE)?;
        let letters = survey.letters.iter();
        survey.directions = Directions::of(letters.map(|letter| letter.glyph.run.line.along));
        survey.find_drawn_bases();
        Ok(survey)
    }

    /// `cut`: it goes with its clip.
    fn add_letter(&mut self, glyph: &'a Glyph, form: usize, clips: bool, cut: bool) {
        self.letters.push(Letter {
            glyph,
            form,
            clips,
            covered: false,
            is_mark: is_mark(glyph, self.document),
            fate: if cut { Fate::Area } else { Fate::Stays },
            base: None,
        });
    }

    /// Notes that something under `context` in `form` goes.
    fn touch(&mut self, mut form: usize, context: &Context) {
        self.note_replaced(context);
        // The outer forms of one that was touched before were touched too.
        while !self.forms[form].touched {
            self.forms[form].touched = true;
            let Some(item) = self.forms[form].item else {
                break;
            };
            self.note_replaced(&item.context);
            form = self.forms[form].parent;
        }
    }

    /// Has a form written again although nothing in it goes.
    fn write_form(&mut self, mut form: usize) {
        while !self.forms[form].written {
            self.forms[form].written = true;
            form = self.forms[form].parent;
        }
    }

    /// Whether a form is written again. A form in one that stays as it is stays
    /// too.
    fn is_written(&self, mut form: usize) -> bool {
        while form != 0 {
            let place = &self.forms[form];
            if !place.touched && !place.written {
                return false;
            }
            form = place.parent;
        }
        true
    }

    fn note_replaced(&mut self, context: &Context) {
        for scope in context.marked.iter() {
            if let MarkedScope::ActualText(text) = scope {
                self.replaced.insert(Rc::as_ptr(text) as usize);
            }
        }
    }

    // -- Marks --------------------------------------------------------------

    /// Gives each mark the letter before or after it in the order of drawing,
    /// whichever it stands on. The one before wins between two letters.
    fn find_drawn_bases(&mut self) {
        let mut next = vec![None; self.letters.len()];
        let mut found = None;
        for index in (0..self.letters.len()).rev() {
            next[index] = found;
            if !self.letters[index].is_mark {
                found = Some(index);
            }
        }
        let mut previous = None;
        for (index, next) in next.into_iter().enumerate() {
            if self.letters[index].is_mark {
                self.letters[index].base = self.nearest(index, previous, next, MARK_REACH);
            } else {
                previous = Some(index);
            }
        }
    }

    fn nearest(
        &self,
        mark: usize,
        before: Option<usize>,
        after: Option<usize>,
        reach: f64,
    ) -> Option<usize> {
        let distance = |letter: Option<usize>| {
            letter.and_then(|letter| Some((letter, self.distance(mark, letter)?)))
        };
        let nearest = match (distance(before), distance(after)) {
            (Some(before), Some(after)) if after.1 < before.1 - 1e-3 => after,
            (Some(before), _) => before,
            (None, after) => after?,
        };
        (nearest.1 <= reach).then_some(nearest.0)
    }

    /// How far a mark stands from the pen cell of a letter along its line, in
    /// font sizes; `None` when it is on another line.
    fn distance(&self, mark: usize, letter: usize) -> Option<f64> {
        let (mark, letter) = (&self.letters[mark], self.letters[letter].glyph);
        let line = &letter.run.line;
        let (_, frame) = self.directions.frame(line.along);
        let place = if mark.glyph.own_outline {
            let bounds = mark.glyph.bounds;
            (
                f64::from(bounds.left + bounds.right) / 2.0,
                f64::from(bounds.bottom + bounds.top) / 2.0,
            )
        } else {
            mark.glyph.start
        };
        let across = frame.across(mark.glyph.start) - frame.across(letter.start);
        let place = frame.along(place);
        let (start, end) = (frame.along(letter.start), frame.along(letter.end));
        let beside = (start.min(end) - place)
            .max(place - start.max(end))
            .max(0.0);
        (across.abs() <= line.em).then_some(beside / line.em)
    }

    // -- Lines --------------------------------------------------------------

    /// All letters but marks that have one, line by line.
    fn lines(&mut self) -> Result<Lines> {
        let mut spots: Vec<Spot> = Vec::with_capacity(self.letters.len());
        for (index, letter) in self.letters.iter().enumerate() {
            if letter.base.is_some() {
                continue;
            }
            let glyph = letter.glyph;
            let line = &glyph.run.line;
            let (turn, frame) = self.directions.frame(line.along);
            let (start, end) = (frame.along(glyph.start), frame.along(glyph.end));
            spots.push(Spot {
                letter: index,
                turn,
                upright: frame.upright(line),
                from: settled(start.min(end)),
                to: settled(start.max(end)),
                across: settled(frame.across(glyph.start)),
                em: line.em,
            });
        }
        let way = |spot: &Spot| (spot.turn, spot.upright);
        spots.sort_by(|a, b| {
            way(a)
                .cmp(&way(b))
                .then(a.across.total_cmp(&b.across))
                .then(a.letter.cmp(&b.letter))
        });

        let mut pieces = Vec::new();
        let mut start = 0;
        while start < spots.len() {
            // The largest letter so far stands for the line: a raised or
            // lowered one may come first.
            let mut largest = spots[start];
            let mut end = start + 1;
            while let Some(spot) = spots.get(end)
                && way(spot) == way(&largest)
                && shares_line(spot, &largest)
            {
                if spot.em > largest.em {
                    largest = *spot;
                }
                end += 1;
            }
            spots[start..end].sort_by(along);
            for piece in unbroken(&spots, start..end) {
                self.part_rows(&mut spots, piece, &mut pieces)?;
            }
            start = end;
        }
        let mut lines = Lines { spots, pieces };
        self.find_bases_on_lines(&mut lines);
        Ok(lines)
    }

    /// Adds a piece of a line to `pieces`, or several when it holds more than one
    /// line: two rows of letters, one over the other, can both be near to a
    /// larger letter beside them.
    fn part_rows(
        &mut self,
        spots: &mut [Spot],
        piece: Range<usize>,
        pieces: &mut Vec<Range<usize>>,
    ) -> Result<()> {
        let mut sorted = spots[piece.clone()].to_vec();
        sorted.sort_by(|a, b| a.across.total_cmp(&b.across));
        let mut rows: Vec<Vec<Spot>> = Vec::new();
        let mut first = sorted[0];
        for spot in sorted {
            let is_near = spot.across - first.across <= SAME_ROW * spot.em.min(first.em);
            match rows.last_mut() {
                Some(row) if is_near => row.push(spot),
                _ => {
                    rows.push(vec![spot]);
                    first = spot;
                }
            }
        }
        if rows.len() == 1 {
            pieces.push(piece);
            return Ok(());
        }
        // The longest row first: what is raised or lowered finds its line.
        rows.sort_by_key(|row| Reverse(row.len()));
        let mut lines: Vec<Row> = Vec::new();
        for spots in rows {
            let mut row = Row::new(spots, self);
            let fits = lines
                .iter()
                .filter(|line| shares_line(&row.largest, &line.largest) && !row.is_over(line));
            let distance = |line: &Row| (line.largest.across - row.largest.across).abs();
            let nearest = fits.min_by(|a, b| distance(a).total_cmp(&distance(b)));
            let nearest = nearest.map(|line| line.number);
            let steps = lines.iter().map(|line| line.cells.len()).sum::<usize>();
            self.spend(steps + lines.len() * row.cells.len())?;
            match nearest {
                Some(line) => lines[line].join(row),
                None => {
                    row.number = lines.len();
                    lines.push(row);
                }
            }
        }
        let mut start = piece.start;
        for mut line in lines {
            let end = start + line.spots.len();
            line.spots.sort_by(along);
            spots[start..end].copy_from_slice(&line.spots);
            pieces.extend(unbroken(spots, start..end));
            start = end;
        }
        Ok(())
    }

    /// Gives the marks that were drawn apart from their letter the one they
    /// stand on, and takes them off the lines.
    fn find_bases_on_lines(&mut self, lines: &mut Lines) {
        for piece in &lines.pieces {
            let spots = &lines.spots[piece.clone()];
            let mut before = None;
            for (index, spot) in spots.iter().enumerate() {
                if !self.letters[spot.letter].is_mark {
                    before = Some(spot.letter);
                    continue;
                }
                let after = spots[index + 1..]
                    .iter()
                    .take(8)
                    .find(|spot| !self.letters[spot.letter].is_mark)
                    .map(|spot| spot.letter);
                self.letters[spot.letter].base =
                    self.nearest(spot.letter, before, after, LONE_MARK_REACH);
            }
        }
        let mut kept = Vec::with_capacity(lines.spots.len());
        for piece in &mut lines.pieces {
            let start = kept.len();
            let spots = &lines.spots[piece.clone()];
            kept.extend(
                spots
                    .iter()
                    .filter(|spot| self.letters[spot.letter].base.is_none()),
            );
            *piece = start..kept.len();
        }
        lines.spots = kept;
    }

    // -- Choosing letters ---------------------------------------------------

    /// Marks the letters in the areas. A letter and its marks go together.
    fn choose_in_areas(&mut self) {
        for index in 0..self.letters.len() {
            if self.areas.hit(&self.letters[index]) {
                let index = self.letters[index].base.unwrap_or(index);
                self.letters[index].fate = Fate::Area;
            }
        }
    }

    /// Marks the invisible text on the pictures that go and on black boxes.
    fn choose_on_pictures(&mut self) {
        if self.pictures.is_empty() {
            return;
        }
        let pictures = Areas::new(&self.pictures, 0.0);
        for letter in &mut self.letters {
            if letter.fate != Fate::Stays
                || letter.base.is_some()
                || letter.glyph.run.context.state.text_mode != INVISIBLE
            {
                continue;
            }
            let bounds = letter.glyph.bounds;
            let x = (bounds.left + bounds.right) / 2.0;
            let y = (bounds.bottom + bounds.top) / 2.0;
            if pictures
                .near(f64::from(y), f64::from(y))
                .any(|area| area.left < x && x < area.right && area.bottom < y && y < area.top)
            {
                letter.fate = Fate::Picture;
            }
        }
    }

    /// Marks what would say where removed text started or ended: mostly hidden
    /// letters beside it, and blanks that lead to no other text.
    fn choose_beside(&mut self, document: &Document, lines: &Lines) {
        for piece in &lines.pieces {
            let spots = &lines.spots[piece.clone()];
            self.spread(document, spots.iter());
            self.spread(document, spots.iter().rev());
        }
    }

    fn spread<'s>(&mut self, document: &Document, spots: impl Iterator<Item = &'s Spot>) {
        // The blanks since the last removed letter, if there is one.
        let mut blanks: Option<Vec<usize>> = None;
        let mut last: Option<Spot> = None;
        for spot in spots {
            let letter = &self.letters[spot.letter];
            if letter.fate != Fate::Stays || (blanks.is_some() && letter.is_mostly_hidden()) {
                if letter.fate == Fate::Stays {
                    self.letters[spot.letter].fate = Fate::Beside;
                }
                self.drop_all(blanks.replace(Vec::new()));
            } else if let Some(waiting) = &mut blanks {
                if letter.is_blank(document) {
                    waiting.push(spot.letter);
                } else {
                    let gap =
                        last.map_or(0.0, |last| (spot.from - last.to).max(last.from - spot.to));
                    let waiting = blanks.take();
                    if gap > NEAR * spot.em {
                        self.drop_all(waiting);
                    }
                }
            }
            last = Some(*spot);
        }
        self.drop_all(blanks);
    }

    fn drop_all(&mut self, letters: Option<Vec<usize>>) {
        for letter in letters.into_iter().flatten() {
            self.letters[letter].fate = Fate::Beside;
        }
    }

    /// Passes the choice on to the marks, and notes which forms change.
    fn settle(&mut self) {
        for index in 0..self.letters.len() {
            let letter = &self.letters[index];
            let fate = self.letters[letter.base.unwrap_or(index)].fate;
            self.letters[index].fate = fate;
            if fate != Fate::Stays {
                let glyph = self.letters[index].glyph;
                self.touch(self.letters[index].form, &glyph.run.context);
            }
        }
    }

    /// Marks the letters that nobody can see, on the page and in the forms that
    /// are written again. A form that stays keeps its content.
    fn choose_hidden(&mut self) {
        let written: Vec<bool> = (0..self.forms.len())
            .map(|form| self.is_written(form))
            .collect();
        for index in 0..self.letters.len() {
            let letter = &self.letters[index];
            if letter.fate == Fate::Stays && letter.is_unseen() && written[letter.form] {
                self.letters[index].fate = Fate::Hidden;
                self.note_replaced(&self.letters[index].glyph.run.context);
            }
        }
    }

    // -- What to say and draw -----------------------------------------------

    /// The seen letters that go and follow each other but are not on one line,
    /// as in text on a curve. A bar for each would show how wide it was.
    fn scattered(&self, lines: &Lines) -> BTreeSet<usize> {
        let mut line_of = vec![0; self.letters.len()];
        for (number, piece) in lines.pieces.iter().enumerate() {
            for spot in &lines.spots[piece.clone()] {
                line_of[spot.letter] = number;
            }
        }
        let mut found = BTreeSet::new();
        let mut last: Option<usize> = None;
        for (index, letter) in self.letters.iter().enumerate() {
            if letter.base.is_some() {
                continue;
            }
            if !matches!(letter.fate, Fate::Area | Fate::Beside) || !letter.was_seen() {
                last = None;
                continue;
            }
            if let Some(last) = last.replace(index)
                && line_of[last] != line_of[index]
            {
                let (a, b) = (self.letters[last].glyph, letter.glyph);
                let way = |from: Point, to: Point| (to.0 - from.0).hypot(to.1 - from.1);
                let near = NEAR * a.run.line.em.max(b.run.line.em);
                if way(a.end, b.start).min(way(b.end, a.start)) <= near {
                    found.extend([last, index]);
                }
            }
        }
        found
    }

    /// Notes that black has to show the places of these letters although no bar
    /// does.
    fn need_areas(&mut self, letters: &[usize]) {
        for letter in letters {
            let areas = self.areas.on_glyph(self.letters[*letter].glyph);
            self.needed.extend(areas);
        }
    }

    /// Leaves out the bars for large letters behind the text, such as those of
    /// a mark across the page, where they would hide text that stays.
    fn drop_large_bars(&mut self, bars: &mut Vec<(Bar, Vec<usize>)>) -> Result<()> {
        let rows = Rows::new(bars.iter().map(|(bar, _)| {
            let reach = bar.surroundings();
            (reach[2], reach[3])
        }));
        let mut hiding = vec![false; bars.len()];
        for index in 0..self.letters.len() {
            let letter = &self.letters[index];
            if letter.fate != Fate::Stays || !letter.was_seen() {
                continue;
            }
            let (Some(visible), em) = (letter.glyph.visible, letter.glyph.run.line.em) else {
                continue;
            };
            let near = rows.near(f64::from(visible.bottom), f64::from(visible.top));
            let mut steps = 1;
            for bar in near {
                steps += 1;
                hiding[bar] = hiding[bar] || bars[bar].0.hides_text_on(visible, em);
            }
            self.spend(steps)?;
        }
        let mut hiding = hiding.into_iter();
        bars.retain(|(_, letters)| {
            let hides = hiding.next() == Some(true);
            if hides {
                self.need_areas(letters);
            }
            !hides
        });
        Ok(())
    }

    /// One bar for each removed run with its letters, and the number of the piece
    /// of text that every kept letter is in.
    fn bars(&mut self, document: &Document, lines: &Lines) -> Result<(Runs, Vec<u32>)> {
        let scattered = self.scattered(lines);
        let mut bars = Vec::new();
        let mut pieces = vec![0u32; self.letters.len()];
        let mut number = 0;
        let letters = |run: &[&Spot]| run.iter().map(|spot| spot.letter).collect::<Vec<_>>();
        for piece in &lines.pieces {
            let mut before: Option<&Spot> = None;
            let mut run: Vec<&Spot> = Vec::new();
            let mut parted = false;
            for spot in &lines.spots[piece.clone()] {
                let letter = &self.letters[spot.letter];
                match letter.fate {
                    Fate::Stays => {
                        if parted {
                            number += 1;
                            parted = false;
                        }
                        bars.push((self.bar(document, &run, before, Some(spot)), letters(&run)));
                        run.clear();
                        before = Some(spot);
                        pieces[spot.letter] = number;
                    }
                    Fate::Area | Fate::Beside if letter.was_seen() => {
                        run.push(spot);
                        parted = true;
                    }
                    _ => parted = true,
                }
            }
            bars.push((self.bar(document, &run, before, None), letters(&run)));
            number += 1;
        }
        for (index, letter) in self.letters.iter().enumerate() {
            if let Some(base) = letter.base {
                pieces[index] = pieces[base];
            }
        }
        let mut drawn = Vec::new();
        for (bar, letters) in bars {
            let Some(bar) = bar else {
                continue;
            };
            if letters.iter().any(|letter| scattered.contains(letter)) {
                self.need_areas(&letters);
            } else {
                drawn.push((bar, letters));
            }
        }
        self.drop_large_bars(&mut drawn)?;
        Ok((drawn.into_iter().unzip(), pieces))
    }

    fn bar(
        &self,
        document: &Document,
        run: &[&Spot],
        before: Option<&Spot>,
        after: Option<&Spot>,
    ) -> Option<Bar> {
        let has_ink = |spot: &&&Spot| !self.letters[spot.letter].is_blank(document);
        let first = run.iter().position(|spot| has_ink(&spot))?;
        let last = run.iter().rposition(|spot| has_ink(&spot))?;
        let reach = |spots: &[&Spot]| {
            spots
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(from, to), spot| {
                    (from.min(spot.from), to.max(spot.to))
                })
        };
        let largest = run[first..=last]
            .iter()
            .reduce(|largest, spot| if spot.em > largest.em { spot } else { largest })?;
        let line = &self.letters[largest.letter].glyph.run.line;
        let (_, frame) = self.directions.frame(line.along);
        // Blanks count only where they lead to kept text.
        let (from, to) = reach(run);
        let ink = reach(&run[first..=last]);
        let near = |kept: f64, end: f64| (kept - end).abs() <= NEAR * line.em;
        let before = before.map(|spot| spot.to).filter(|kept| near(*kept, from));
        let after = after.map(|spot| spot.from).filter(|kept| near(*kept, to));
        Some(Bar::new(
            frame,
            line,
            largest.across,
            (before.map_or(ink.0, |_| from), after.map_or(ink.1, |_| to)),
            ink,
            before,
            after,
        ))
    }

    /// The text of the letters that are meant on these pieces of lines, one entry
    /// for each unbroken run. A gap as wide as a word space becomes a space.
    fn text_of(
        &self,
        spots: &[Spot],
        pieces: &[Range<usize>],
        is_meant: impl Fn(&Letter<'_>) -> bool,
    ) -> Result<Vec<String>> {
        let document = self.document;
        let mut marks: Vec<(usize, usize)> = self
            .letters
            .iter()
            .enumerate()
            .filter(|(_, letter)| letter.base.is_some() && is_meant(letter))
            .filter_map(|(index, letter)| Some((letter.base?, index)))
            .collect();
        marks.sort_unstable();
        let mut texts = Vec::new();
        let mut size = 0usize;
        for piece in pieces {
            let mut run = String::new();
            let mut reached: Option<f64> = None;
            for spot in &spots[piece.clone()] {
                let letter = &self.letters[spot.letter];
                let text = is_meant(letter)
                    .then(|| letter.glyph.text(document))
                    .flatten();
                let gap = reached.map_or(0.0, |reached| (spot.from - reached) / spot.em);
                if text.is_none() || gap > 1.0 {
                    finish_text(&mut run, &mut texts);
                }
                let Some(text) = text else {
                    reached = None;
                    continue;
                };
                if gap > 0.15
                    && !run.is_empty()
                    && !run.ends_with(char::is_whitespace)
                    && !text.starts_with(char::is_whitespace)
                {
                    run.push(' ');
                }
                size += text.len();
                check_size(size)?;
                run.push_str(text);
                let first = marks.partition_point(|(base, _)| *base < spot.letter);
                for (_, mark) in marks[first..]
                    .iter()
                    .take_while(|(base, _)| *base == spot.letter)
                {
                    let mark = self.letters[*mark].glyph.text(document).unwrap_or("");
                    size += mark.len();
                    check_size(size)?;
                    run.push_str(mark);
                }
                let (_, frame) = self.directions.frame(letter.glyph.run.line.along);
                reached = Some(spot.to.max(frame.along(letter.glyph.after)));
            }
            finish_text(&mut run, &mut texts);
        }
        Ok(texts)
    }
}

fn finish_text(run: &mut String, texts: &mut Vec<String>) {
    let text = run.trim();
    if !text.is_empty() {
        texts.push(text.to_string());
    }
    run.clear();
}

/// The order of letters along their line.
fn along(a: &Spot, b: &Spot) -> Ordering {
    a.from.total_cmp(&b.from).then(a.letter.cmp(&b.letter))
}

/// The parts of a sorted line that have no wide gap in them.
fn unbroken(spots: &[Spot], line: Range<usize>) -> Vec<Range<usize>> {
    let mut pieces = Vec::new();
    let mut start = line.start;
    let mut reached = spots[start].to;
    for index in line.start + 1..line.end {
        let (last, spot) = (&spots[index - 1], &spots[index]);
        if spot.from - reached > LINE_GAP * last.em.max(spot.em) {
            pieces.push(start..index);
            start = index;
            reached = spot.to;
        }
        reached = reached.max(spot.to);
    }
    pieces.push(start..line.end);
    pieces
}

/// Letters at about the same height, or a line made of such rows.
struct Row {
    number: usize,
    spots: Vec<Spot>,
    largest: Spot,
    /// Where it has letters other than blanks, in order.
    cells: Vec<(f64, f64)>,
    cover: Cover,
}

/// The parts of a line that cells cover together, in order, each with the length
/// of those before it.
struct Cover(Vec<(f64, f64, f64)>);

impl Cover {
    /// `cells` are in the order of their starts.
    fn new(cells: &[(f64, f64)]) -> Self {
        let mut parts: Vec<(f64, f64, f64)> = Vec::new();
        for (from, to) in cells {
            match parts.last_mut() {
                Some(last) if *from <= last.1 => last.1 = last.1.max(*to),
                last => {
                    let before = last.map_or(0.0, |last| last.2 + last.1 - last.0);
                    parts.push((*from, *to, before));
                }
            }
        }
        Self(parts)
    }

    /// How much is covered before `place`.
    fn before(&self, place: f64) -> f64 {
        let next = self.0.partition_point(|part| part.0 < place);
        next.checked_sub(1).map_or(0.0, |last| {
            let (from, to, before) = self.0[last];
            before + place.min(to) - from
        })
    }
}

impl Row {
    fn new(spots: Vec<Spot>, survey: &Survey<'_>) -> Self {
        let has_ink = |spot: &&Spot| !survey.letters[spot.letter].is_blank(survey.document);
        let mut cells: Vec<(f64, f64)> = spots
            .iter()
            .filter(has_ink)
            .map(|spot| (spot.from, spot.to))
            .collect();
        cells.sort_by(|a, b| a.0.total_cmp(&b.0));
        let largest =
            spots[1..].iter().fold(
                spots[0],
                |largest, spot| {
                    if spot.em > largest.em { *spot } else { largest }
                },
            );
        Self {
            number: 0,
            spots,
            largest,
            cover: Cover::new(&cells),
            cells,
        }
    }

    fn join(&mut self, row: Self) {
        self.spots.extend(row.spots);
        self.cells.extend(row.cells);
        self.cells.sort_by(|a, b| a.0.total_cmp(&b.0));
        self.cover = Cover::new(&self.cells);
        if row.largest.em > self.largest.em {
            self.largest = row.largest;
        }
    }

    /// Whether a letter of one stands mostly over or under letters of the other.
    fn is_over(&self, other: &Self) -> bool {
        let covers = |cover: &Cover, cells: &[(f64, f64)]| {
            cells.iter().any(|(from, to)| {
                // Half of it is not most of it, however the lengths add up.
                cover.before(*to) - cover.before(*from) > 0.5 * (to - from) + 1e-6
            })
        };
        covers(&self.cover, &other.cells) || covers(&other.cover, &self.cells)
    }
}

/// Whether two letters next to each other from line to line are on the same one.
/// Letters much larger than others are behind the text and not in it.
fn shares_line(spot: &Spot, other: &Spot) -> bool {
    let (small, large) = (spot.em.min(other.em), spot.em.max(other.em));
    let most = (SAME_LINE * large).min(SAME_LINE_SMALL * small);
    large < LARGE * small && (spot.across - other.across).abs() <= most
}

/// Without the noise of adding up widths in another order.
fn settled(value: f64) -> f64 {
    let settled = (value * 1e4).round() / 1e4;
    if settled.is_finite() { settled } else { value }
}

/// The place of a letter on its line.
#[derive(Debug, Clone, Copy)]
struct Spot {
    letter: usize,
    /// The direction of the line, and which side of it is up.
    turn: i32,
    upright: bool,
    /// Where the pen cell starts and ends along the line.
    from: f64,
    to: f64,
    across: f64,
    em: f64,
}

struct Lines {
    spots: Vec<Spot>,
    /// Unbroken pieces of lines, as ranges of `spots`.
    pieces: Vec<Range<usize>>,
}

/// Bars, and the letters behind each of them.
type Runs = (Vec<Bar>, Vec<Vec<usize>>);

/// What was removed from a page.
pub(crate) struct Removal {
    pub(crate) objects: Vec<RemovedObject>,
    /// The boxes of the letters that were removed because of the areas and that
    /// a reader saw, blanks left out.
    pub(crate) letters: Vec<BoxPts>,
    pub(crate) bars: Vec<Bar>,
    /// The areas that have to be black whatever the bars cover.
    pub(crate) needed: BTreeSet<usize>,
    /// Text that no reader could see was removed too.
    pub(crate) hidden_text: bool,
    /// So were marks for emphasis beside the text.
    pub(crate) marks: bool,
    pub(crate) text: RemovedText,
    /// Objects of the source that must no longer be in the file.
    pub(crate) ids: BTreeSet<ObjectId>,
    /// The pictures among them.
    pub(crate) pictures: Vec<RemovedPicture>,
    /// The boxes of the letters that stay and that a reader sees.
    pub(crate) kept: Vec<BoxPts>,
}

/// Takes out of `content` what the areas remove. `drawings` are the comments on
/// the page that go.
pub(crate) fn remove_areas(
    document: &Document,
    page_index: u32,
    content: &mut ContentList,
    drawings: &[Drawing],
    areas: &Areas,
) -> Result<Removal> {
    let (removal, mut taker) = choose(document, page_index, content, drawings, areas)?;
    taker.take_from(content);
    Ok(removal)
}

fn choose(
    document: &Document,
    page_index: u32,
    content: &ContentList,
    drawings: &[Drawing],
    areas: &Areas,
) -> Result<(Removal, Taker)> {
    let mut survey = Survey::of(document, page_index, content, areas)?;
    for drawing in drawings {
        survey.add_drawing(drawing)?;
    }
    let lines = survey.lines()?;
    survey.choose_in_areas();
    survey.choose_covered()?;
    survey.choose_on_pictures();
    survey.choose_beside(document, &lines);
    survey.settle();
    survey.choose_backgrounds()?;
    survey.take_back_ends()?;
    let shown = survey.text_of(&lines.spots, &lines.pieces, |letter| {
        matches!(letter.fate, Fate::Area | Fate::Beside)
    })?;
    if let Some(matcher) = Matcher::exact(&shown)? {
        survey.choose_copies(&matcher, &lines)?;
    }
    survey.choose_hidden();
    survey.choose_hidden_things()?;
    if survey
        .letters
        .iter()
        .any(|letter| letter.clips && letter.fate != Fate::Stays)
    {
        return Err(unsupported(
            page_index,
            "intersecting text uses a clipping rendering mode; removal could alter unrelated page content",
        ));
    }

    let ((bars, runs), pieces) = survey.bars(document, &lines)?;
    let marks = survey.choose_marks(&bars, &runs)?;
    survey.cut_at_bars(&bars)?;
    survey.need_ends_of_clips();
    let hidden = survey.text_of(&lines.spots, &lines.pieces, |letter| {
        matches!(letter.fate, Fate::Covered | Fate::Picture)
    })?;
    let unreadable = survey.letters.iter().any(|letter| {
        !matches!(letter.fate, Fate::Stays | Fate::Hidden) && letter.glyph.text(document).is_none()
    });
    let text = RemovedText::new(shown, hidden, unreadable);
    let mut ids = std::mem::take(&mut survey.removed_ids);
    ids.extend(
        survey
            .forms
            .iter()
            .filter(|form| form.touched)
            .filter_map(|form| Some(form.item?.id)),
    );
    let ink = |keep: &dyn Fn(&Letter<'_>) -> bool| {
        survey
            .letters
            .iter()
            .filter(|letter| keep(letter) && !letter.is_blank(document))
            .filter_map(|letter| letter.glyph.visible)
            .collect::<Vec<_>>()
    };
    let letters = ink(&|letter| matches!(letter.fate, Fate::Area | Fate::Beside));
    let kept = ink(&|letter| letter.fate == Fate::Stays && letter.base.is_none());
    let mut pictures = std::mem::take(&mut survey.removed_pictures);
    let parts = pictures.iter().map(RemovedPicture::parts).sum::<usize>();
    let seen = ink(&|letter| matches!(letter.fate, Fate::Area | Fate::Beside) && letter.was_seen());
    survey.spend(parts.saturating_mul(seen.len()))?;
    for picture in &mut pictures {
        picture.compare(&seen);
    }
    let removal = Removal {
        pictures,
        letters,
        kept,
        bars,
        needed: std::mem::take(&mut survey.needed),
        hidden_text: survey.letters.iter().any(|letter| {
            let unseen = letter.is_unseen() || letter.covered || letter.fate == Fate::Picture;
            let unseen = unseen || letter.fate == Fate::Hidden;
            letter.fate != Fate::Stays && unseen && !letter.is_blank(document)
        }),
        marks,
        text,
        ids,
        objects: std::mem::take(&mut survey.removed),
    };
    let taker = Taker {
        letters: survey
            .letters
            .iter()
            .zip(pieces)
            .map(|(letter, piece)| (letter.fate == Fate::Stays).then_some(piece))
            .collect::<Vec<_>>()
            .into_iter(),
        forms: (1..survey.forms.len())
            .map(|form| {
                let bbox = survey.clips.form_boxes.get(&form).copied();
                (survey.is_written(form), bbox)
            })
            .collect::<Vec<_>>()
            .into_iter(),
        things: survey
            .things
            .into_iter()
            .map(|thing| thing.action)
            .collect::<Vec<_>>()
            .into_iter(),
        replaced: survey.replaced,
        clips: survey.clips.into_changed(),
        scopes: BTreeMap::new(),
        run: None,
    };
    Ok((removal, taker))
}

/// Whether a written page still repeats removed text where no reader sees it.
pub(crate) fn has_copies(
    document: &Document,
    page_index: u32,
    content: &ContentList,
    removed: &Matcher,
) -> Result<bool> {
    let nowhere = Areas::new(&[], 0.0);
    let mut survey = Survey::of(document, page_index, content, &nowhere)?;
    let lines = survey.lines()?;
    survey.choose_copies(removed, &lines)
}

/// Whether anything of a written page still is in one of the areas.
pub(crate) fn is_clear(
    document: &Document,
    page_index: u32,
    content: &ContentList,
    areas: &Areas,
) -> Result<bool> {
    let mut survey = Survey::of(document, page_index, content, areas)?;
    Ok(survey.removed.is_empty()
        && survey.clips.changed.is_empty()
        && survey.clips.form_boxes.is_empty()
        && !survey.letters.iter().any(|letter| match letter.fate {
            Fate::Stays => areas.hit(letter),
            Fate::Hidden => letter.glyph.own_outline || !areas.new_fonts,
            _ => true,
        })
        && survey.backgrounds_have_text()?
        && !survey.take_back_ends()?)
}

/// Takes the chosen items out, in the order in which the survey met them.
struct Taker {
    /// The piece of text of a letter that stays.
    letters: std::vec::IntoIter<Option<u32>>,
    things: std::vec::IntoIter<Action>,
    /// Whether each form is written again, and its new box.
    forms: std::vec::IntoIter<(bool, Option<[f64; 4]>)>,
    replaced: BTreeSet<usize>,
    /// Clips that change, by address, and the scopes that were changed so far,
    /// kept with what they were.
    clips: ChangedClips,
    scopes: BTreeMap<usize, (Scopes, Scopes)>,
    /// The last run that was changed, and what it became.
    run: Option<(Rc<TextRun>, Rc<TextRun>)>,
}

type Scopes = Rc<Vec<GraphicsScope>>;

impl Taker {
    fn take_from(&mut self, content: &mut ContentList) {
        content.items.retain_mut(|item| {
            if let Item::Glyph(glyph) = item {
                let piece = self.letters.next().flatten();
                if let Some(piece) = piece {
                    glyph.piece = piece;
                    self.clean_run(glyph);
                }
                return piece.is_some();
            }
            if let Item::TextClip(context, letters) = item {
                // None of these go.
                for _ in letters.iter() {
                    self.letters.next();
                }
                self.clean(context);
                return true;
            }
            let action = self.things.next();
            if let Item::Form(form) = item
                && let Ok(inner) = &mut form.content
            {
                (form.rewrite, form.new_bbox) = self.forms.next().unwrap_or((false, None));
                self.take_from(inner);
            }
            if let Some(Action::Becomes(path)) = action {
                *item = Item::Path(*path);
            } else if !matches!(action, Some(Action::Stays)) {
                return false;
            }
            match item {
                Item::Glyph(_) | Item::TextClip(..) => {}
                Item::Path(path) => self.clean(&mut path.context),
                Item::Image(image) => self.clean(&mut image.context),
                Item::Shading(shading) => self.clean(&mut shading.context),
                Item::Form(form) => self.clean(&mut form.context),
            }
            true
        });
    }

    /// Whether `scope` is a text that stands for something that went.
    fn is_replaced(&self, scope: &MarkedScope) -> bool {
        matches!(scope, MarkedScope::ActualText(text)
            if self.replaced.contains(&(Rc::as_ptr(text) as usize)))
    }

    fn clean(&mut self, context: &mut Context) {
        if context.marked.iter().any(|scope| self.is_replaced(scope)) {
            Rc::make_mut(&mut context.marked).retain(|scope| !self.is_replaced(scope));
        }
        if let Some(scopes) = self.changed_scopes(&context.scopes) {
            context.scopes = scopes;
        }
    }

    fn changed_scopes(&mut self, scopes: &Scopes) -> Option<Scopes> {
        if self.clips.is_empty() {
            return None;
        }
        let changed = |scope: &GraphicsScope| match scope {
            GraphicsScope::Clip(clip) => self.clips.get(clip),
            _ => None,
        };
        if !scopes.iter().any(|scope| changed(scope).is_some()) {
            return None;
        }
        let key = Rc::as_ptr(scopes) as usize;
        let (_, new) = self.scopes.entry(key).or_insert_with(|| {
            let mut new: Vec<GraphicsScope> = Vec::with_capacity(scopes.len());
            for scope in scopes.iter() {
                if matches!(scope, GraphicsScope::Clip(clip) if self.clips.is_idle(clip, scopes)) {
                    continue;
                }
                let scope = changed(scope).map_or_else(
                    || scope.clone(),
                    |clip| GraphicsScope::Clip(Rc::clone(clip)),
                );
                // Two clips that became alike clip no more than one.
                if !new.contains(&scope) {
                    new.push(scope);
                }
            }
            (Rc::clone(scopes), Rc::new(new))
        });
        Some(Rc::clone(new))
    }

    fn clean_run(&mut self, glyph: &mut Glyph) {
        let context = &glyph.run.context;
        if !context.marked.iter().any(|scope| self.is_replaced(scope))
            && self.changed_scopes(&context.scopes).is_none()
        {
            return;
        }
        let cleaned = match &self.run {
            Some((source, cleaned)) if Rc::ptr_eq(source, &glyph.run) => Rc::clone(cleaned),
            _ => {
                let mut run = TextRun::clone(&glyph.run);
                self.clean(&mut run.context);
                let run = Rc::new(run);
                self.run = Some((Rc::clone(&glyph.run), Rc::clone(&run)));
                run
            }
        };
        glyph.run = cleaned;
    }
}
