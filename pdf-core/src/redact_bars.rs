//! The black shapes of a redacted page.
//!
//! Removed text gets one bar for each run on a line. A bar says where the text
//! around it stands and how large the removed text was, and nothing about its
//! letters: it reaches from one kept neighbour to the other, or to the next
//! half font size where none is near.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::Result;
use crate::redact_ir::{Glyph, Point, round};
use crate::redact_pure::{TextLine, unsupported};
use crate::redact_shapes::{Area, area_of, around, grown};
use crate::redact_types::BoxPts;

/// Black shapes are placed on this many decimals of a point.
const DECIMALS: i32 = 2;
/// Directions that differ by this many tenths of a degree are one.
const SAME_DIRECTION: i32 = 3;
/// A neighbour within this many font sizes ends the bar.
pub(crate) const NEAR: f64 = 0.6;
/// Where no neighbour does, bars end on multiples of this many font sizes.
const GRID: f64 = 0.5;
/// How far a requested box may stick out of a bar that stands for it, in font
/// sizes: along the line, below the bar and above it.
const BESIDE: f64 = 0.5;
const BELOW: f64 = 0.4;
const ABOVE: f64 = 0.55;
/// What belongs to a line of text lies this far below the bar at most, and this
/// far above it: a highlight, and something as thin as an underline, which may
/// be that of the line above when it is higher.
const LINE_BELOW: f64 = 0.3;
const LINE_ABOVE: f64 = 0.45;
const THIN_BELOW: f64 = 0.5;
const THIN_ABOVE: f64 = 0.2;
const THIN: f64 = 0.15;
const AS_HIGH_AS_TEXT: f64 = 0.5;
/// The same for the lines of a word that lie further away, where no other text
/// has them.
const FAR_BELOW: f64 = 0.8;
const FAR_ABOVE: f64 = 0.6;
/// What is behind text and higher than its line is at most this many font sizes
/// high.
const HIGHEST: f64 = 4.0;
/// An end that is this far inside the removed text, in font sizes, shows where
/// one of its words or letters ended.
const INSIDE: f64 = 0.1;
/// How far a mark reaches beyond its word at most, in font sizes.
const PADDING: f64 = 0.5;
/// The same for clips, which are often as high as the line.
const CLIP_BELOW: f64 = 0.6;
const CLIP_ABOVE: f64 = 0.85;
/// How far a gap in an underline or overline is from the baseline at most.
const GAP_REACH: f64 = 1.0;
/// Where the dots and other marks for emphasis are, one for each letter: over or
/// under the text, in font sizes from the baseline.
const MARKS_OVER: [f64; 2] = [0.75, 1.75];
const MARKS_UNDER: [f64; 2] = [-0.95, -0.2];
/// The marks of one text can all stand this many font sizes beside the middles of
/// its letters.
pub(crate) const MOVED: f64 = 0.3;
/// Letters of a column of upright letters are as wide as high, or almost, and
/// their middles are this close to one line. One such letter can be left out.
const FULL_WIDTH: [f64; 2] = [0.85, 1.15];
const SAME_COLUMN: f64 = 0.1;
const COLUMN_STEP: f64 = 2.3;
/// The lowest and highest place of its letters, from what counts as the
/// baseline of a column: marks on both sides are then over or under it.
const COLUMN: [f64; 2] = [-0.12, 0.88];
/// An end this close to that of a bar, in points, is not behind it.
const AT_END: f64 = 0.05;
/// Letters this many times as large as the text on them are its background.
pub(crate) const LARGE: f64 = 3.0;
/// Black over more than this share of a letter hides it.
const HIDES: f64 = 0.25;
/// Most black shapes on one page.
const MAX_SHAPES: usize = 10_000;

/// The coordinates along and across a line of text, from the corner of the
/// page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Frame {
    along: Point,
}

/// The directions in which the text of a page runs, in tenths of a degree, and
/// for each the one that stands for it.
#[derive(Default)]
pub(crate) struct Directions(BTreeMap<i32, i32>);

impl Directions {
    /// Letters of one line can be turned a little against each other. The most
    /// common direction stands for those that are close to it.
    pub(crate) fn of(directions: impl Iterator<Item = Point>) -> Self {
        let mut counts: BTreeMap<i32, usize> = BTreeMap::new();
        for direction in directions {
            *counts.entry(tenths(direction)).or_default() += 1;
        }
        let mut common: Vec<(i32, usize)> = counts.iter().map(|(a, b)| (*a, *b)).collect();
        common.sort_by_key(|(turn, count)| (Reverse(*count), turn.abs(), *turn));
        let mut found = BTreeMap::new();
        for (turn, _) in common {
            if found.contains_key(&turn) {
                continue;
            }
            for near in turn - SAME_DIRECTION..=turn + SAME_DIRECTION {
                let near = wrapped(near);
                if counts.contains_key(&near) {
                    found.entry(near).or_insert(turn);
                }
            }
        }
        Self(found)
    }

    /// The frame of the lines in this direction, and its number.
    pub(crate) fn frame(&self, direction: Point) -> (i32, Frame) {
        let turn = tenths(direction);
        let turn = self.0.get(&turn).copied().unwrap_or(turn);
        (turn, Frame::of(turn))
    }
}

fn tenths((x, y): Point) -> i32 {
    wrapped((y.atan2(x).to_degrees() * 10.0).round() as i32)
}

/// The same direction, more than -180 and at most 180 degrees.
fn wrapped(tenths: i32) -> i32 {
    1800 - (1800 - tenths).rem_euclid(3600)
}

impl Frame {
    fn of(tenths: i32) -> Self {
        let along = match tenths {
            0 => (1.0, 0.0),
            900 => (0.0, 1.0),
            1800 => (-1.0, 0.0),
            -900 => (0.0, -1.0),
            _ => {
                let (sin, cos) = (f64::from(tenths) / 10.0).to_radians().sin_cos();
                (cos, sin)
            }
        };
        Self { along }
    }

    pub(crate) fn along(self, (x, y): Point) -> f64 {
        x * self.along.0 + y * self.along.1
    }

    pub(crate) fn across(self, (x, y): Point) -> f64 {
        y * self.along.0 - x * self.along.1
    }

    fn point(self, along: f64, across: f64) -> Point {
        (
            along * self.along.0 - across * self.along.1,
            along * self.along.1 + across * self.along.0,
        )
    }

    /// Whether `line` has its letters on the side where `across` grows.
    pub(crate) fn upright(self, line: &TextLine) -> bool {
        self.across(line.up) >= 0.0
    }
}

/// A removed run of text on one line.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bar {
    frame: Frame,
    from: f64,
    to: f64,
    /// Where the removed text starts and ends, blanks left out.
    ink: Point,
    baseline: f64,
    upright: bool,
    em: f64,
    low: f64,
    high: f64,
    /// It is one for upright letters below each other.
    column: bool,
}

impl Bar {
    /// `from` and `to` are the ends of the removed text, `ink` those without
    /// blanks, and `before` and `after` the ends of the kept text next to it, all
    /// along the line. `line` is that of the largest removed letter.
    pub(crate) fn new(
        frame: Frame,
        line: &TextLine,
        baseline: f64,
        (from, to): (f64, f64),
        ink: (f64, f64),
        before: Option<f64>,
        after: Option<f64>,
    ) -> Self {
        let near = |end: f64, kept: &f64| (kept - end).abs() <= NEAR * line.em;
        let grid = GRID * line.em;
        // The small part keeps an end that is on the grid where it is.
        let down = || (from / grid + 1e-4).floor() * grid;
        let up = || (to / grid - 1e-4).ceil() * grid;
        let mut ends = (
            before.filter(|kept| near(from, kept)).unwrap_or_else(down),
            after.filter(|kept| near(to, kept)).unwrap_or_else(up),
        );
        if ends.0 >= ends.1 {
            // Kept text is printed over the removed text.
            ends = (down(), up());
        }
        Self {
            frame,
            from: ends.0,
            to: ends.1,
            ink,
            baseline,
            upright: frame.upright(line),
            em: line.em,
            low: line.low,
            high: line.high,
            column: false,
        }
    }

    /// Bars for the columns that `bars` of one letter each make up, with the
    /// letters behind them: each upright letter of a vertical line is a line of
    /// its own. They only serve to find the marks beside such a column.
    pub(crate) fn columns(bars: &[Self], runs: &[Vec<usize>]) -> Vec<(Self, Vec<usize>)> {
        let mut single: Vec<(Self, &[usize])> = bars
            .iter()
            .zip(runs)
            .filter(|(bar, _)| {
                let width = (bar.ink.1 - bar.ink.0) / bar.em;
                (FULL_WIDTH[0]..=FULL_WIDTH[1]).contains(&width)
            })
            .map(|(bar, run)| (bar.turned(), run.as_slice()))
            .collect();
        single.sort_by(|(a, _), (b, _)| {
            (a.frame.along.0.total_cmp(&b.frame.along.0))
                .then(a.frame.along.1.total_cmp(&b.frame.along.1))
                .then(a.baseline.total_cmp(&b.baseline))
        });
        let is_same = |a: &Self, b: &Self| {
            a.frame == b.frame && b.baseline - a.baseline <= SAME_COLUMN * a.em.min(b.em)
        };
        let mut found = Vec::new();
        for column in single.chunk_by_mut(|(a, _), (b, _)| is_same(a, b)) {
            column.sort_by(|(a, _), (b, _)| a.from.total_cmp(&b.from));
            let is_next = |a: &Self, b: &Self| b.from - a.from <= COLUMN_STEP * a.em.min(b.em);
            for part in column.chunk_by(|(a, _), (b, _)| is_next(a, b)) {
                let [(first, _), .., (last, _)] = part else {
                    continue;
                };
                let bar = Self {
                    to: last.to,
                    ink: (first.from, last.to),
                    ..*first
                };
                let run = part.iter().flat_map(|(_, run)| run.iter().copied());
                found.push((bar, run.collect()));
            }
        }
        found
    }

    /// The bar for a column that has only this letter.
    fn turned(&self) -> Self {
        let (x, y) = self.frame.along;
        let along = if self.upright { (y, -x) } else { (-y, x) };
        let frame = Frame { along };
        let middle = self.frame.point(
            (self.ink.0 + self.ink.1) / 2.0,
            self.height((self.low + self.high) / 2.0),
        );
        let (place, across) = (frame.along(middle), frame.across(middle));
        let ends = (place - self.em / 2.0, place + self.em / 2.0);
        let below = (COLUMN[0] + COLUMN[1]) / 2.0 * self.em;
        Self {
            frame,
            from: ends.0,
            to: ends.1,
            ink: ends,
            baseline: across - if self.upright { below } else { -below },
            low: COLUMN[0],
            high: COLUMN[1],
            column: true,
            ..*self
        }
    }

    fn height(&self, sizes: f64) -> f64 {
        let step = sizes * self.em;
        self.baseline + if self.upright { step } else { -step }
    }

    fn shape(&self) -> Shape {
        let (low, high) = (self.height(self.low), self.height(self.high));
        Shape::new([
            self.frame.point(self.from, low),
            self.frame.point(self.to, low),
            self.frame.point(self.to, high),
            self.frame.point(self.from, high),
        ])
    }

    /// Whether the bar is one for large letters behind the text, and black in
    /// their place would hide this letter of the text.
    pub(crate) fn hides_text_on(&self, letter: BoxPts, em: f64) -> bool {
        em * LARGE <= self.em && self.shape().share_of(letter) > HIDES
    }

    /// The box around the bar and what may belong to its line.
    pub(crate) fn surroundings(&self) -> Area {
        let [left, bottom, right, top] = self.shape().reach();
        grown([left, right, bottom, top], self.em)
    }

    /// From where to where an upright box reaches along the line, and across it
    /// in font sizes from the baseline.
    fn along_and_across(&self, area: Area) -> (Point, Point) {
        let mut along = (f64::INFINITY, f64::NEG_INFINITY);
        let mut across = along;
        for corner in corners(area) {
            let place = self.frame.along(corner);
            along = (along.0.min(place), along.1.max(place));
            let height = (self.frame.across(corner) - self.baseline) / self.em;
            let height = if self.upright { height } else { -height };
            across = (across.0.min(height), across.1.max(height));
        }
        (along, across)
    }

    /// Where a box that belongs to the line, or to words in it, reaches along it.
    fn along_line(&self, area: Area) -> Option<Point> {
        let (along, (low, high)) = self.along_and_across(area);
        let (below, above) = if high - low < THIN {
            (THIN_BELOW, THIN_ABOVE)
        } else {
            (LINE_BELOW, LINE_ABOVE)
        };
        let near = low >= self.low - below && high <= self.high + above;
        (near || self.is_behind_words(area)).then_some(along)
    }

    /// Whether a box that is higher than the line, or a line further from it,
    /// ends inside the removed text. One around all of it only says how long it
    /// was, like the bar.
    pub(crate) fn is_behind_words(&self, area: Area) -> bool {
        let ((from, to), (low, high)) = self.along_and_across(area);
        let middle = (self.low + self.high) / 2.0;
        let (is_high, is_far) = (
            low <= middle && middle <= high && high - low <= HIGHEST,
            high - low < AS_HIGH_AS_TEXT
                && low >= self.low - FAR_BELOW
                && high <= self.high + FAR_ABOVE
                && from >= self.ink.0 - PADDING * self.em
                && to <= self.ink.1 + PADDING * self.em,
        );
        (is_high || is_far) && (self.is_inside(from) || self.is_inside(to))
    }

    /// Whether that is a line further from the text.
    pub(crate) fn is_far(&self, area: Area) -> bool {
        let (_, (low, high)) = self.along_and_across(area);
        let is_beside = low > self.high || high < self.low;
        is_beside && self.is_behind_words(area)
    }

    /// Where the middle of a small thing is along the line, and how high in font
    /// sizes from the baseline, if a mark on a removed letter would be there.
    pub(crate) fn place_of_mark(&self, area: Area) -> Option<Point> {
        let ((from, to), (low, high)) = self.along_and_across(area);
        let (place, height) = ((from + to) / 2.0, (low + high) / 2.0);
        let is_in = |[low, high]: [f64; 2]| low <= height && height <= high;
        let fits = is_in(MARKS_OVER) || is_in(MARKS_UNDER);
        let margin = MOVED * self.em;
        (fits && self.from - margin < place && place < self.to + margin).then_some((place, height))
    }

    /// Where a letter starts and ends along the line, how high the line it is on
    /// is in font sizes from the baseline, and how high its middle is.
    pub(crate) fn cell_of(&self, glyph: &Glyph) -> (Point, f64, f64) {
        let line = &glyph.run.line;
        let middle = (line.low + line.high) / 2.0 * line.em;
        if self.column {
            let center = (
                (glyph.start.0 + glyph.end.0) / 2.0 + line.up.0 * middle,
                (glyph.start.1 + glyph.end.1) / 2.0 + line.up.1 * middle,
            );
            let place = self.frame.along(center);
            let height = self.height_of(center);
            let half = line.em / 2.0;
            return ((place - half, place + half), height, height);
        }
        let ends = [glyph.start, glyph.end].map(|end| self.frame.along(end));
        let height = self.height_of(glyph.start);
        let ends = (ends[0].min(ends[1]), ends[0].max(ends[1]));
        (ends, height, height + middle / self.em)
    }

    /// The box of a small letter that may be a mark: its place on the line, as
    /// its own box can be as high as the font.
    pub(crate) fn box_of_mark(&self, glyph: &Glyph) -> Area {
        if !self.column {
            return around([glyph.start, glyph.end]);
        }
        let ((from, to), height, _) = self.cell_of(glyph);
        let across = self.height(height);
        around([from, to].map(|along| self.frame.point(along, across)))
    }

    /// How high a point is in font sizes from the baseline.
    fn height_of(&self, point: Point) -> f64 {
        let height = (self.frame.across(point) - self.baseline) / self.em;
        if self.upright { height } else { -height }
    }

    /// Where the bar starts and ends along the line.
    pub(crate) fn ends(&self) -> Point {
        (self.from, self.to)
    }

    /// The middle between the lowest and the highest letters, in font sizes from
    /// the baseline.
    pub(crate) fn middle(&self) -> f64 {
        (self.low + self.high) / 2.0
    }

    pub(crate) fn em(&self) -> f64 {
        self.em
    }

    /// Whether a letter is on another line that is as near to the box `area`:
    /// above its underline or under a line that strikes it out.
    pub(crate) fn has_other_text(&self, area: Area, glyph: &Glyph) -> bool {
        let ((from, to), (low, high)) = self.along_and_across(area);
        let ends = [glyph.start, glyph.end].map(|end| self.frame.along(end));
        let height = self.height_of(glyph.start);
        let size = glyph.run.line.em / self.em;
        let middle = (low + high) / 2.0;
        height.abs() > AS_HIGH_AS_TEXT
            && (height - 0.5 * size..height + 0.75 * size).contains(&middle)
            && ends[0].min(ends[1]) < to
            && from < ends[0].max(ends[1])
    }

    fn is_behind(&self, end: f64) -> bool {
        self.from + AT_END < end && end < self.to - AT_END
    }

    fn is_inside(&self, end: f64) -> bool {
        let depth = INSIDE * self.em;
        self.ink.0 + depth < end && end < self.ink.1 - depth
    }

    /// Whether a thing in the box `area` belongs to the line and starts or ends
    /// behind the bar.
    pub(crate) fn hides_end(&self, area: Area) -> bool {
        self.along_line(area).is_some_and(|(from, to)| {
            self.is_behind(from) || self.is_behind(to) || self.has_all(from, to)
        })
    }

    fn has_all(&self, from: f64, to: f64) -> bool {
        self.from - AT_END <= from && to <= self.to + AT_END
    }

    /// Whether a gap in a line along the text, where a letter crosses it, is
    /// behind the bar.
    pub(crate) fn hides_gap(&self, area: Area) -> bool {
        let ((from, to), (low, high)) = self.along_and_across(area);
        high - low < AS_HIGH_AS_TEXT
            && ((low + high) / 2.0).abs() < GAP_REACH
            && from < self.to - AT_END
            && to > self.from + AT_END
    }

    /// What becomes of a box that belongs to the line when it starts or ends
    /// behind the bar: that part is taken off. A `black` one as high as text goes
    /// on to the end of the bar instead, or there would be a hole beside it.
    pub(crate) fn cut(&self, area: Area, black: bool) -> Option<Area> {
        let Some((from, to)) = self.along_line(area) else {
            return Some(area);
        };
        let (_, (low, high)) = self.along_and_across(area);
        let black = black && high - low >= AS_HIGH_AS_TEXT;
        if self.has_all(from, to) {
            return None;
        }
        let (from, to) = match (self.is_behind(from), self.is_behind(to)) {
            (false, false) => return Some(area),
            (true, false) => (if black { self.from } else { self.to }, to),
            (false, true) => (from, if black { self.to } else { self.from }),
            (true, true) => return None,
        };
        // Not what a high mark reaches beyond its word.
        let least = if self.is_behind_words(area) {
            PADDING * self.em
        } else {
            AT_END
        };
        if to - from <= least {
            return None;
        }
        self.with_along(area, from, to)
    }

    /// The box of a clip around the line, widened to the ends of the bar when
    /// it ends behind it.
    pub(crate) fn widened(&self, area: Area) -> Area {
        let ((from, to), (low, high)) = self.along_and_across(area);
        let near = low >= self.low - CLIP_BELOW && high <= self.high + CLIP_ABOVE;
        if !near && !self.is_behind_words(area) {
            return area;
        }
        let new_from = if self.is_behind(from) {
            self.from
        } else {
            from
        };
        let new_to = if self.is_behind(to) { self.to } else { to };
        if (new_from, new_to) == (from, to) {
            return area;
        }
        self.with_along(area, new_from, new_to).unwrap_or(area)
    }

    /// An upright box from another place along the line to another. `None` for a
    /// line at an angle.
    fn with_along(&self, area: Area, from: f64, to: f64) -> Option<Area> {
        let [left, right, bottom, top] = area;
        match self.frame.along {
            (1.0, 0.0) => Some([from, to, bottom, top]),
            (-1.0, 0.0) => Some([-to, -from, bottom, top]),
            (0.0, 1.0) => Some([left, right, from, to]),
            (0.0, -1.0) => Some([left, right, -to, -from]),
            _ => None,
        }
    }

    /// Whether the bar can stand for a box that was asked for: the box lies
    /// along it and hardly sticks out. An upright box around text at an angle
    /// does with two opposite corners.
    fn stands_for(&self, area: BoxPts) -> bool {
        let is_near = |corner: Point| {
            let along = self.frame.along(corner);
            let across = (self.frame.across(corner) - self.baseline) / self.em;
            let across = if self.upright { across } else { -across };
            along >= self.from - BESIDE * self.em
                && along <= self.to + BESIDE * self.em
                && across >= self.low - BELOW
                && across <= self.high + ABOVE
        };
        let [a, b, c, d] = corners(area_of(area)).map(is_near);
        let (x, y) = self.frame.along;
        let is_turned = x != 0.0 && y != 0.0;
        a && b && c && d || is_turned && (a && c || b && d)
    }
}

fn corners([left, right, bottom, top]: Area) -> [Point; 4] {
    [(left, bottom), (right, bottom), (right, top), (left, top)]
}

/// A black shape: a rectangle, upright or along a line at an angle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Shape {
    corners: [Point; 4],
}

impl Shape {
    fn new(corners: [Point; 4]) -> Self {
        let place = |value: f64| round(value, DECIMALS);
        Self {
            corners: corners.map(|(x, y)| (place(x), place(y))),
        }
    }

    fn of_box(bounds: BoxPts) -> Self {
        Self::new(corners(area_of(bounds)))
    }

    pub(crate) fn corners(&self) -> [Point; 4] {
        self.corners
    }

    /// Left, bottom, right and top.
    fn reach(&self) -> [f64; 4] {
        let [first, rest @ ..] = self.corners;
        rest.iter().fold(
            [first.0, first.1, first.0, first.1],
            |[left, bottom, right, top], (x, y)| {
                [left.min(*x), bottom.min(*y), right.max(*x), top.max(*y)]
            },
        )
    }

    /// The same as [`Self::reach`] if that is the whole shape.
    pub(crate) fn upright(&self) -> Option<[f64; 4]> {
        let [left, bottom, right, top] = self.reach();
        self.corners
            .iter()
            .all(|(x, y)| (*x == left || *x == right) && (*y == bottom || *y == top))
            .then_some([left, bottom, right, top])
    }

    fn has_area(&self) -> bool {
        let [left, bottom, right, top] = self.reach();
        right > left && top > bottom
    }

    /// Whether the shape lies in the upright shape `other`.
    fn is_inside(&self, other: &Self) -> bool {
        other.upright().is_some_and(|[left, bottom, right, top]| {
            let within = self.reach();
            within[0] >= left - 0.01
                && within[1] >= bottom - 0.01
                && within[2] <= right + 0.01
                && within[3] <= top + 0.01
        })
    }

    /// The share of `bounds` that the shape covers.
    fn share_of(&self, bounds: BoxPts) -> f64 {
        let [left, right, bottom, top] =
            [bounds.left, bounds.right, bounds.bottom, bounds.top].map(f64::from);
        let own = self.reach();
        let width = own[2].min(right) - own[0].max(left);
        let height = own[3].min(top) - own[1].max(bottom);
        if width <= 0.0 || height <= 0.0 {
            return 0.0;
        }
        if self.upright().is_some() {
            return width * height / ((right - left) * (top - bottom)).max(f64::MIN_POSITIVE);
        }
        // Along a line at an angle: count the points of a grid that are inside.
        const STEPS: u32 = 8;
        let step = |index: u32| (f64::from(index) + 0.5) / f64::from(STEPS);
        let inside = (0..STEPS * STEPS)
            .filter(|index| {
                self.contains((
                    left + (right - left) * step(index % STEPS),
                    bottom + (top - bottom) * step(index / STEPS),
                ))
            })
            .count();
        inside as f64 / f64::from(STEPS * STEPS)
    }

    fn contains(&self, (x, y): Point) -> bool {
        let side = |index: usize| {
            let (a, b) = (self.corners[index], self.corners[(index + 1) % 4]);
            (b.0 - a.0) * (y - a.1) - (b.1 - a.1) * (x - a.0)
        };
        (0..4).all(|index| side(index) >= 0.0) || (0..4).all(|index| side(index) <= 0.0)
    }
}

/// The black shapes of a page: the boxes that were asked for and the bars. A box
/// is left out when a bar stands for it, whatever else was removed there: two
/// boxes on one line would say where a word ended. One of those that are
/// `needed` is drawn where it reaches beyond the bar. A bar is left out when a
/// box hides it. The place of a removed object outside the box is left as it is:
/// black over it would show how large it was. `objects`: how many were removed.
pub(crate) fn black_shapes(
    requested: &[BoxPts],
    needed: &BTreeSet<usize>,
    objects: usize,
    bars: &[Bar],
    page_index: u32,
) -> Result<Vec<Shape>> {
    if objects.saturating_add(bars.len()) > MAX_SHAPES {
        return Err(unsupported(
            page_index,
            "redaction intersects too many objects for safe rewriting",
        ));
    }
    let drawn: Vec<Shape> = bars.iter().map(Bar::shape).collect();
    let mut shapes: Vec<Shape> = requested
        .iter()
        .enumerate()
        .filter(|(index, area)| {
            if needed.contains(index) {
                let shape = Shape::of_box(**area);
                !drawn.iter().any(|bar| shape.is_inside(bar))
            } else {
                !bars.iter().any(|bar| bar.stands_for(**area))
            }
        })
        .map(|(_, bounds)| Shape::of_box(*bounds))
        .filter(Shape::has_area)
        .collect();
    let boxes = shapes.len();
    for bar in drawn {
        if !shapes[..boxes].iter().any(|shape| bar.is_inside(shape)) {
            shapes.push(bar);
        }
    }
    // From the top of the page to its bottom, whatever the order was in which
    // the removed things were drawn.
    shapes.sort_by(|a, b| {
        let (a, b) = (a.reach(), b.reach());
        b[3].total_cmp(&a[3])
            .then(a[0].total_cmp(&b[0]))
            .then(a[1].total_cmp(&b[1]))
            .then(a[2].total_cmp(&b[2]))
    });
    shapes.dedup();
    Ok(shapes)
}

/// Whether one of the shapes hides a good part of one of `letters`.
pub(crate) fn hides_any(shapes: &[Shape], letters: impl Iterator<Item = BoxPts>) -> bool {
    let rows = Rows::new(shapes.iter().map(|shape| {
        let [_, bottom, _, top] = shape.reach();
        (bottom, top)
    }));
    let mut letters = letters;
    letters.any(|bounds| {
        rows.near(f64::from(bounds.bottom), f64::from(bounds.top))
            .any(|index| shapes[index].share_of(bounds) > HIDES)
    })
}

/// Finds boxes by their height on the page, so that not every letter has to be
/// compared with every box.
pub(crate) struct Rows {
    bottom: f64,
    height: f64,
    rows: Vec<Vec<u32>>,
    /// The first row of each box.
    starts: Vec<usize>,
}

impl Rows {
    const COUNT: usize = 512;

    /// `boxes` are given by bottom and top.
    pub(crate) fn new(boxes: impl Iterator<Item = (f64, f64)> + Clone) -> Self {
        let (bottom, top) = boxes
            .clone()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), (a, b)| {
                (low.min(a), high.max(b))
            });
        let mut found = Self {
            bottom,
            height: ((top - bottom) / Self::COUNT as f64).max(1e-6),
            rows: vec![Vec::new(); Self::COUNT],
            starts: Vec::new(),
        };
        for (index, (low, high)) in (0u32..).zip(boxes) {
            let range = found.range(low, high);
            found.starts.push(range.start);
            for row in range {
                found.rows[row].push(index);
            }
        }
        found
    }

    fn range(&self, low: f64, high: f64) -> std::ops::Range<usize> {
        // Out of range, a number becomes the first or last row.
        let row =
            |value: f64| (((value - self.bottom) / self.height) as usize).min(Self::COUNT - 1);
        // Nothing is near an empty height.
        if low.is_nan()
            || high.is_nan()
            || low > high
            || high < self.bottom
            || low > self.bottom + self.height * Self::COUNT as f64
        {
            return 0..0;
        }
        row(low)..row(high) + 1
    }

    /// The numbers of the boxes that may meet this height, each once.
    pub(crate) fn near(&self, low: f64, high: f64) -> impl Iterator<Item = usize> {
        let range = self.range(low, high);
        let first = range.start;
        range.flat_map(move |row| {
            let boxes = self.rows[row].iter().map(|index| *index as usize);
            // A box of several rows counts in the first of them that is asked for.
            boxes.filter(move |index| row == first || row == self.starts[*index])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_near_a_height_are_named_once() {
        let boxes = [(0.0, 100.0), (40.0, 60.0), (90.0, 100.0), (50.0, 50.0)];
        let rows = Rows::new(boxes.into_iter());
        let near = |low, high| rows.near(low, high).collect::<Vec<_>>();
        assert_eq!(near(0.0, 100.0), [0, 1, 3, 2]);
        assert_eq!(near(45.0, 70.0), [0, 1, 3]);
        assert_eq!(near(70.0, 80.0), [0]);
        assert_eq!(near(101.0, 120.0), [0usize; 0]);
    }
}
