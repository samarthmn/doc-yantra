//! What a reader sees: how much of a letter or picture lies inside every clip
//! and under nothing painted later.
//!
//! Everything a page paints is kept as a [`Paint`]: its real outline, the
//! clipping it was painted under and how much light it lets through. A letter
//! is judged by the strip above its baseline in which every letter has ink, or
//! by the middle of its own outline's box when the font gives one
//! ([`InkPlace`]). The outlines that cross that area are swept together: it is
//! cut into horizontal bands at every height where an edge starts, ends or
//! crosses another edge, so that within a band no two edges change order. Each
//! piece between two edges is then wholly inside or outside every outline, and
//! the visible pieces are added up.
//!
//! Two areas are added up for each letter: what a reader sees *for certain*,
//! and what a reader *may* see when everything the engine does not know turns
//! out in the letter's favour. An unknown therefore only matters when it
//! changes the answer.

use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use lopdf::{Document, ObjectId, Stream};

use crate::error::{PdfCoreError, Result};
use crate::page_images::{ImageOpacity, image_opacity};
use crate::page_text::{GlyphVisibility, ImageData, ImageVisibility};
use crate::redact_pure::{self as rp, ClipRule, Matrix};
use crate::redact_types::BoxPts;

pub(crate) type Point = (f64, f64);
type Segment = (Point, Point);
/// `[left, right, bottom, top]` in user space.
pub(crate) type Area = [f64; 4];
/// Red, green and blue from 0 to 1; `None` when the colour is not known.
pub(crate) type Colour = Option<[f64; 3]>;

/// A letter with a known outline shows when at least this share of the middle of
/// that outline's box can be seen.
const SHOWING_OUTLINE: f64 = 0.1;
/// Any other letter shows when at least this share of the strip can be seen in
/// which every letter has ink.
const SHOWING_STRIP: f64 = 0.2;
/// How far above that strip a capital still has ink, in heights of the strip,
/// also in fonts with low capitals.
const HIGHER_INK: f64 = 0.5;
/// A reader may still tell a letter by its upper part when at least this share
/// of the part above the strip can be seen.
const SHOWING_HIGHER: f64 = 0.25;
/// Where a line that is cut off at the bottom still shows the tops of its small
/// letters, in heights of the strip.
const SMALL_TOPS: (f64, f64) = (1.0, 1.125);
/// Such a line is read when at least this share of those tops can be seen.
const SHOWING_TOPS: f64 = 0.5;
/// The part of a cut-off line that tells whether letters of a low script such as
/// Arabic still show, in heights of the strip. Many of them end not far above it.
const LOW_LETTERS: (f64, f64) = (0.0, 0.6875);
/// They are read when at least this share of that part can be seen: when the line
/// is cut no higher than about 0.25 font sizes above the baseline.
const SHOWING_LOW_LETTERS: f64 = 0.09;
/// The lowest part of a line, and the part above its small letters. When more of
/// the first is cut away, the line is cut off at the bottom.
const LINE_FOOT: (f64, f64) = (-0.25, 0.25);
const LINE_HEAD: (f64, f64) = (1.125, 2.5);
/// The share of the line's foot, next to that of its head, that may be missing.
const FOOT_CUT: f64 = 0.1;
/// Layers that together pass at most this much light hide what is under them.
const HIDING_LIGHT: f64 = 0.1;
/// Layers that together pass more light than this let it show. Between the
/// two it cannot be told.
const SHOWING_LIGHT: f64 = 0.3;
/// Opacity times the largest channel difference, up to which a letter has the
/// colour of what is behind it.
const SAME_COLOUR: f64 = 0.03;
/// PDF numbers are read in single precision: limits are met this closely.
const ROUNDING: f64 = 1e-6;
/// A hidden strip of a picture up to this wide, in points, is let pass.
const PICTURE_STRIP: f64 = 1.02;
/// Height of the bands a picture is searched in for hidden parts.
const PICTURE_BAND: f64 = 0.25;
/// Largest side of the parts of a picture under which the average of a mask is
/// taken, so that a fine pattern that hides nearly everything is found.
const PATTERN_CELL: f64 = 0.5;
/// Largest side of the parts a picture is judged in.
const PICTURE_TILE: f64 = 24.0;

/// Most vertices, or points after flattening, one path keeps as its exact
/// outline. The shape of a longer path is not known.
pub(crate) const MAX_PATH_POINTS: usize = 16_384;
/// Curves are flattened into straight segments that stay within this many
/// points of the curve.
const FLATTEN_TOLERANCE: f64 = 0.01;
/// Deepest halving of one curve while flattening it.
const MAX_FLATTEN_DEPTH: u32 = 16;
/// Pieces narrower than this, in points, are ignored.
const SLIVER: f64 = 1e-7;
/// Edges that share one bounding box, so that far ones are skipped together.
const CHUNK_EDGES: usize = 32;
/// Corners of the polygon that stands for a round cap or join.
const ROUND_CORNERS: usize = 16;
/// Cells across and down the page in which paints are looked up.
const GRID: usize = 32;
/// A paint over more cells than this is kept in one list for the whole page.
const MAX_CELLS_PER_PAINT: usize = 16;
/// Rows and columns a letter is cut into under a picture whose mask varies.
const MASK_CELLS: f64 = 16.0;
/// Mask samples are kept apart by this share of a sample, so that rounding does
/// not take in the one next to an edge.
const SAMPLE_EDGE: f64 = 1e-6;
/// A mask counts as upright when its rows and columns drift by less than this
/// many samples across the area looked at.
const SAMPLE_DRIFT: f64 = 0.01;
/// Most colours that may be behind a letter, one or the other depending on
/// layers whose state cannot be told. With more it cannot be told either.
const MAX_COLOURS_BEHIND: usize = 16;
/// Most mask samples one page decodes.
const MAX_MASK_SAMPLES_PER_PAGE: u64 = 64_000_000;
/// Most steps (edges, crossings, pieces) spent on the letters of one page.
/// Past it the page is too complex.
const MAX_LETTER_WORK: u64 = 200_000_000;
/// The same for the pictures of one page. Past it they are unclear.
const MAX_PICTURE_WORK: u64 = 200_000_000;
/// Steps that count for each group around a paint: putting groups together
/// takes longer than one paint alone.
const GROUP_WORK: usize = 8;

// ---------------------------------------------------------------------------
// Areas
// ---------------------------------------------------------------------------

pub(crate) fn area_of(bounds: BoxPts) -> Area {
    [
        f64::from(bounds.left),
        f64::from(bounds.right),
        f64::from(bounds.bottom),
        f64::from(bounds.top),
    ]
}

/// The common part of two areas, or `None` when they only touch or miss.
pub(crate) fn common(a: Area, b: Area) -> Option<Area> {
    let area = [
        a[0].max(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].min(b[3]),
    ];
    (area[0] < area[1] && area[2] < area[3]).then_some(area)
}

fn holds(outer: Area, inner: Area) -> bool {
    outer[0] <= inner[0] && outer[1] >= inner[1] && outer[2] <= inner[2] && outer[3] >= inner[3]
}

fn size(area: Area) -> f64 {
    (area[1] - area[0]) * (area[3] - area[2])
}

/// The bounds of some points; empty (left past right) without any.
fn bounds_of(points: impl IntoIterator<Item = Point>) -> Area {
    let mut bounds = [
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    for (x, y) in points {
        bounds[0] = bounds[0].min(x);
        bounds[1] = bounds[1].max(x);
        bounds[2] = bounds[2].min(y);
        bounds[3] = bounds[3].max(y);
    }
    bounds
}

fn grown(area: Area, x: f64, y: f64) -> Area {
    [area[0] - x, area[1] + x, area[2] - y, area[3] + y]
}

/// The four corners of the unit square under `matrix`, in order around it.
fn unit_corners(matrix: Matrix) -> [Point; 4] {
    [
        matrix.point(0.0, 0.0),
        matrix.point(1.0, 0.0),
        matrix.point(1.0, 1.0),
        matrix.point(0.0, 1.0),
    ]
}

fn inverted(matrix: Matrix) -> Option<Matrix> {
    let determinant = matrix.a * matrix.d - matrix.b * matrix.c;
    let inverse = Matrix {
        a: matrix.d / determinant,
        b: -matrix.b / determinant,
        c: -matrix.c / determinant,
        d: matrix.a / determinant,
        e: (matrix.c * matrix.f - matrix.d * matrix.e) / determinant,
        f: (matrix.b * matrix.e - matrix.a * matrix.f) / determinant,
    };
    inverse.is_finite().then_some(inverse)
}

/// Whether something painted with this opacity is too faint to see.
pub(crate) fn is_faint(alpha: f64) -> bool {
    alpha <= SAME_COLOUR + ROUNDING
}

/// Counts the steps spent on one page and stops past the limit.
struct Work {
    left: u64,
    page_index: u32,
}

impl Work {
    fn spend(&mut self, amount: usize) -> Result<()> {
        match self.left.checked_sub(amount as u64) {
            Some(left) => {
                self.left = left;
                Ok(())
            }
            None => {
                self.left = 0;
                Err(PdfCoreError::ResourceLimit(format!(
                    "page {}: too much is drawn over each other to tell what shows",
                    self.page_index
                )))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Paths as they are built
// ---------------------------------------------------------------------------

/// One step of a path outline, in user space.
#[derive(Debug, Clone, Copy)]
enum Vertex {
    Point(Point),
    /// A cubic Bézier curve from the previous vertex: two control points and
    /// the end point.
    Curve(Point, Point, Point),
}

impl Vertex {
    fn end(self) -> Point {
        match self {
            Self::Point(point) | Self::Curve(_, _, point) => point,
        }
    }
}

#[derive(Debug, Default)]
struct Subpath {
    vertices: Vec<Vertex>,
    /// Closed with `h`, by its painting operator, or drawn with `re`.
    closed: bool,
}

/// The outline of the path being built, in user space. Curves are kept as
/// their control points and flattened only when the path clips or paints.
#[derive(Debug, Default)]
pub(crate) struct PathOutline {
    subpaths: Vec<Subpath>,
    points: usize,
    /// The path has curves.
    curved: bool,
    /// The path has too many points or a non-finite one: only its bounds are
    /// known.
    inexact: bool,
}

/// A flattened subpath.
#[derive(Debug)]
struct Line {
    points: Vec<Point>,
    closed: bool,
}

/// Distance from `p` to the segment from `a` to `b`.
fn distance_to_segment(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared > 0.0 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length_squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p.0 - (a.0 + t * dx)).hypot(p.1 - (a.1 + t * dy))
}

fn midpoint(a: Point, b: Point) -> Point {
    (0.5 * (a.0 + b.0), 0.5 * (a.1 + b.1))
}

/// Appends a cubic Bézier curve from `p0`, flattened, to `out`, without its
/// start point. Each piece is halved until both control points lie within
/// [`FLATTEN_TOLERANCE`] of its chord; a curve stays inside the hull of its
/// control points, so every segment is that close to the curve. `false` when
/// `out` would pass `limit` points or a piece will not flatten.
fn flatten_curve(
    p0: Point,
    p1: Point,
    p2: Point,
    p3: Point,
    out: &mut Vec<Point>,
    limit: usize,
) -> bool {
    let mut pieces = vec![(p0, p1, p2, p3, 0u32)];
    while let Some((p0, p1, p2, p3, depth)) = pieces.pop() {
        let flatness = distance_to_segment(p1, p0, p3).max(distance_to_segment(p2, p0, p3));
        if flatness <= FLATTEN_TOLERANCE {
            if out.len() >= limit {
                return false;
            }
            out.push(p3);
            continue;
        }
        if depth >= MAX_FLATTEN_DEPTH {
            return false;
        }
        let p01 = midpoint(p0, p1);
        let p12 = midpoint(p1, p2);
        let p23 = midpoint(p2, p3);
        let p012 = midpoint(p01, p12);
        let p123 = midpoint(p12, p23);
        let middle = midpoint(p012, p123);
        // Last in, first out: the first half is flattened first.
        pieces.push((middle, p123, p23, p3, depth + 1));
        pieces.push((p0, p01, p012, middle, depth + 1));
    }
    true
}

/// Two user-space coordinates that are equal up to floating-point error.
fn same_coordinate(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * (1.0 + a.abs().max(b.abs()))
}

fn same_point(a: Point, b: Point) -> bool {
    same_coordinate(a.0, b.0) && same_coordinate(a.1, b.1)
}

impl PathOutline {
    fn push(&mut self, vertex: Vertex, new_subpath: bool) {
        if self.inexact {
            return;
        }
        self.points += 1;
        let finite = match vertex {
            Vertex::Point(p) => p.0.is_finite() && p.1.is_finite(),
            Vertex::Curve(a, b, c) => [a.0, a.1, b.0, b.1, c.0, c.1]
                .iter()
                .all(|value| value.is_finite()),
        };
        if self.points > MAX_PATH_POINTS || !finite {
            self.make_inexact();
            return;
        }
        match self.subpaths.last_mut() {
            Some(subpath) if !new_subpath => subpath.vertices.push(vertex),
            _ => self.subpaths.push(Subpath {
                vertices: vec![vertex],
                closed: false,
            }),
        }
    }

    pub(crate) fn make_inexact(&mut self) {
        self.inexact = true;
        self.subpaths = Vec::new();
    }

    /// Whether the whole outline is known.
    pub(crate) fn is_exact(&self) -> bool {
        !self.inexact
    }

    pub(crate) fn move_to(&mut self, point: Point) {
        self.push(Vertex::Point(point), true);
    }

    /// Closes the last subpath.
    pub(crate) fn close(&mut self) {
        if let Some(subpath) = self.subpaths.last_mut() {
            subpath.closed = true;
        }
    }

    /// After a close the next segment starts a new subpath at the closed
    /// subpath's first point.
    fn reopen(&mut self) {
        let start = self
            .subpaths
            .last()
            .filter(|subpath| subpath.closed)
            .and_then(|subpath| subpath.vertices.first())
            .map(|vertex| vertex.end());
        if let Some(start) = start {
            self.push(Vertex::Point(start), true);
        }
    }

    pub(crate) fn line_to(&mut self, point: Point) {
        self.reopen();
        self.push(Vertex::Point(point), false);
    }

    /// A cubic Bézier curve from the current point, in user space (an affine
    /// map keeps a Bézier curve's shape, so the transformed control points
    /// describe it). `None` for the first control point means the current
    /// point (`v`).
    pub(crate) fn curve_to(&mut self, first: Option<Point>, second: Point, end: Point) {
        self.reopen();
        if self.inexact {
            return;
        }
        let Some(start) = self
            .subpaths
            .last()
            .and_then(|subpath| subpath.vertices.last())
            .map(|vertex| vertex.end())
        else {
            self.make_inexact();
            return;
        };
        self.curved = true;
        self.push(Vertex::Curve(first.unwrap_or(start), second, end), false);
    }

    pub(crate) fn rect(&mut self, corners: [Point; 4]) {
        self.push(Vertex::Point(corners[0]), true);
        for corner in &corners[1..] {
            self.push(Vertex::Point(*corner), false);
        }
        self.close();
    }

    /// The path as straight lines, curves flattened, or `None` when it would
    /// pass `limit` points or a curve will not flatten.
    fn flattened(&self, limit: usize) -> Option<Vec<Line>> {
        if self.inexact {
            return None;
        }
        let mut total = 0usize;
        let mut lines = Vec::with_capacity(self.subpaths.len());
        for subpath in &self.subpaths {
            let limit = limit.saturating_sub(total);
            let mut points: Vec<Point> = Vec::with_capacity(subpath.vertices.len());
            for vertex in &subpath.vertices {
                match *vertex {
                    Vertex::Point(point) => {
                        if points.len() >= limit {
                            return None;
                        }
                        points.push(point);
                    }
                    Vertex::Curve(first, second, end) => {
                        let start = *points.last()?;
                        if !flatten_curve(start, first, second, end, &mut points, limit) {
                            return None;
                        }
                    }
                }
            }
            total += points.len();
            lines.push(Line {
                points,
                closed: subpath.closed,
            });
        }
        Some(lines)
    }

    /// The area the path fills under `rule`, or `None` when its outline
    /// cannot be kept within `limit` points.
    pub(crate) fn filled(&self, rule: ClipRule, limit: usize) -> Option<Outline> {
        let lines = self.flattened(limit)?;
        Some(Outline::new(
            rule,
            lines.into_iter().map(|line| line.points).collect(),
        ))
    }

    /// The area a line along the path paints, or `None` when it cannot be
    /// kept within `limit` points.
    pub(crate) fn stroked(&self, pen: Pen, limit: usize) -> Option<Stroke> {
        Some(Stroke::new(pen, self.flattened(limit)?))
    }

    /// The exact box of a path that is one closed, axis-aligned rectangle in
    /// user space, whether drawn with `re` or as four lines. Subpaths with
    /// fewer than three distinct points enclose nothing and are ignored; any
    /// other second subpath, a curve or a non-rectangular corner gives `None`.
    pub(crate) fn rectangle(&self) -> Option<BoxPts> {
        if self.inexact || self.curved {
            return None;
        }
        let mut found = None;
        for subpath in &self.subpaths {
            let mut corners: Vec<Point> = Vec::with_capacity(4);
            for vertex in &subpath.vertices {
                let point = vertex.end();
                if corners.last().is_none_or(|last| !same_point(*last, point)) {
                    corners.push(point);
                }
            }
            if corners.len() > 1 && same_point(corners[0], corners[corners.len() - 1]) {
                corners.pop();
            }
            if corners.len() < 3 {
                continue;
            }
            if found.is_some() || corners.len() != 4 {
                return None;
            }
            let [p0, p1, p2, p3] = [corners[0], corners[1], corners[2], corners[3]];
            let horizontal_first = same_coordinate(p0.1, p1.1)
                && same_coordinate(p1.0, p2.0)
                && same_coordinate(p2.1, p3.1)
                && same_coordinate(p3.0, p0.0);
            let vertical_first = same_coordinate(p0.0, p1.0)
                && same_coordinate(p1.1, p2.1)
                && same_coordinate(p2.0, p3.0)
                && same_coordinate(p3.1, p0.1);
            if !horizontal_first && !vertical_first {
                return None;
            }
            let [left, right, bottom, top] = bounds_of(corners.iter().copied());
            let bounds = BoxPts {
                left: left as f32,
                right: right as f32,
                bottom: bottom as f32,
                top: top as f32,
            };
            found = Some(bounds.is_finite_and_nonempty().then_some(bounds)?);
        }
        found
    }
}

// ---------------------------------------------------------------------------
// Outlines
// ---------------------------------------------------------------------------

/// Neighbouring edges of one line and their bounds.
#[derive(Debug)]
struct Chunk {
    line: usize,
    edges: Range<usize>,
    bounds: Area,
}

/// Groups the edges of a line of `points` points. Edge `i` runs from point
/// `i` to the next one, the last edge of a closed line back to the first.
fn chunks_of(line: usize, points: &[Point], edges: usize, out: &mut Vec<Chunk>) {
    let mut start = 0;
    while start < edges {
        let end = (start + CHUNK_EDGES).min(edges);
        out.push(Chunk {
            line,
            edges: start..end,
            bounds: bounds_of((start..=end).map(|index| points[index % points.len()])),
        });
        start = end;
    }
}

/// The area a path fills, kept exactly in user space: straight lines, and
/// curves flattened to within [`FLATTEN_TOLERANCE`].
#[derive(Debug)]
pub(crate) struct Outline {
    rule: ClipRule,
    /// Each line is implicitly closed.
    lines: Vec<Vec<Point>>,
    chunks: Vec<Chunk>,
    bounds: Area,
}

impl Outline {
    pub(crate) fn new(rule: ClipRule, lines: Vec<Vec<Point>>) -> Self {
        let mut chunks = Vec::new();
        for (index, points) in lines.iter().enumerate() {
            if points.len() > 1 {
                chunks_of(index, points, points.len(), &mut chunks);
            }
        }
        Self {
            rule,
            bounds: bounds_of(lines.iter().flatten().copied()),
            lines,
            chunks,
        }
    }

    /// A picture's edges: the unit square under `matrix`.
    pub(crate) fn unit_square(matrix: Matrix) -> Self {
        Self::new(ClipRule::NonZero, vec![unit_corners(matrix).to_vec()])
    }

    pub(crate) fn points(&self) -> usize {
        self.lines.iter().map(Vec::len).sum()
    }

    pub(crate) fn bounds(&self) -> Area {
        self.bounds
    }

    fn part(&self, area: Area, work: &mut Work) -> Result<Part> {
        if common(self.bounds, area).is_none() {
            return Ok(Part::Nothing);
        }
        work.spend(self.chunks.len())?;
        let mut edges = Vec::new();
        for chunk in &self.chunks {
            // Edges right of the area, above or below it do not say what is
            // inside, counting from the left.
            if chunk.bounds[2] >= area[3]
                || chunk.bounds[3] <= area[2]
                || chunk.bounds[0] >= area[1]
            {
                continue;
            }
            let points = &self.lines[chunk.line];
            work.spend(chunk.edges.len())?;
            edges.extend(
                chunk
                    .edges
                    .clone()
                    .map(|index| (points[index], points[(index + 1) % points.len()])),
            );
        }
        Ok(part_of(self.rule, edges, area))
    }
}

/// How the ends or corners of a line are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cap {
    Butt,
    Round,
    Square,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Join {
    Miter,
    Round,
    Bevel,
}

/// What a line is drawn with. Its width is that of the space it was set in,
/// so the pen is an ellipse on the page when that space is not scaled evenly.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pen {
    to_page: Matrix,
    from_page: Matrix,
    half_width: f64,
    miter_limit: f64,
    cap: Cap,
    join: Join,
}

impl Pen {
    /// `None` when such a line paints no area: no width, or a matrix that
    /// flattens everything.
    pub(crate) fn new(
        ctm: Matrix,
        width: f64,
        miter_limit: f64,
        cap: Cap,
        join: Join,
    ) -> Option<Self> {
        let to_page = Matrix {
            e: 0.0,
            f: 0.0,
            ..ctm
        };
        let from_page = inverted(to_page)?;
        (width > 0.0 && width.is_finite()).then_some(Self {
            to_page,
            from_page,
            half_width: width / 2.0,
            miter_limit,
            cap,
            join,
        })
    }

    /// How far from the middle of `line` its corners and ends paint, in half
    /// widths.
    fn longest_corner(&self, line: &Line) -> f64 {
        let mut longest: f64 = match self.cap {
            Cap::Square => std::f64::consts::SQRT_2,
            _ => 1.03,
        };
        if self.join != Join::Miter {
            return longest;
        }
        let points = &line.points;
        let count = points.len();
        let corners = if line.closed {
            count
        } else {
            count.saturating_sub(2)
        };
        for index in 0..corners {
            let (a, b) = (points[index], points[(index + 1) % count]);
            let c = points[(index + 2) % count];
            if let (Some(d), Some(e)) = (self.direction(a, b), self.direction(b, c)) {
                let miter = (2.0 / (1.0 + d.0 * e.0 + d.1 * e.1)).sqrt();
                if miter <= self.miter_limit {
                    longest = longest.max(miter);
                }
            }
        }
        longest
    }

    /// `factor` half widths, across and up the page.
    fn reach(&self, factor: f64) -> (f64, f64) {
        (
            factor * self.half_width * self.to_page.a.hypot(self.to_page.c),
            factor * self.half_width * self.to_page.b.hypot(self.to_page.d),
        )
    }

    /// The direction from `a` to `b` in the pen's own space, one unit long.
    fn direction(&self, a: Point, b: Point) -> Option<Point> {
        let (x, y) = self.from_page.point(b.0 - a.0, b.1 - a.1);
        let length = x.hypot(y);
        (length > 0.0 && length.is_finite()).then(|| (x / length, y / length))
    }

    /// `(x, y)`, in half widths of the pen's own space, moved to `at`.
    fn around(&self, at: Point, x: f64, y: f64) -> Point {
        let offset = self.to_page.point(x * self.half_width, y * self.half_width);
        (at.0 + offset.0, at.1 + offset.1)
    }

    fn dot(&self, at: Point) -> Vec<Point> {
        (0..ROUND_CORNERS)
            .map(|corner| {
                let angle = std::f64::consts::TAU * corner as f64 / ROUND_CORNERS as f64;
                self.around(at, angle.cos(), angle.sin())
            })
            .collect()
    }

    /// The straight part of a line from `a` to `b`.
    fn bar(&self, a: Point, b: Point, d: Point) -> Vec<Point> {
        vec![
            self.around(a, -d.1, d.0),
            self.around(b, -d.1, d.0),
            self.around(b, d.1, -d.0),
            self.around(a, d.1, -d.0),
        ]
    }

    /// The cap at `end` of a line that arrives there in direction `d`.
    fn end(&self, end: Point, d: Point) -> Option<Vec<Point>> {
        match self.cap {
            Cap::Butt => None,
            Cap::Round => Some(self.dot(end)),
            Cap::Square => Some(vec![
                self.around(end, -d.1, d.0),
                self.around(end, d.0 - d.1, d.1 + d.0),
                self.around(end, d.0 + d.1, d.1 - d.0),
                self.around(end, d.1, -d.0),
            ]),
        }
    }

    /// What fills the outer side of the corner at `at`, between a line that
    /// arrives in direction `d` and one that leaves in direction `e`.
    fn corner(&self, at: Point, d: Point, e: Point) -> Option<Vec<Point>> {
        let cosine = d.0 * e.0 + d.1 * e.1;
        let turn = d.0 * e.1 - d.1 * e.0;
        if self.join == Join::Round && cosine < 0.9 {
            return Some(self.dot(at));
        }
        if turn == 0.0 {
            return None;
        }
        // The outer side is on the right of a left turn.
        let side = if turn > 0.0 { -1.0 } else { 1.0 };
        let n1 = (-d.1 * side, d.0 * side);
        let n2 = (-e.1 * side, e.0 * side);
        let mut polygon = vec![at, self.around(at, n1.0, n1.1)];
        let miter = (2.0 / (1.0 + cosine)).sqrt();
        // A slight turn, as in a flattened curve, is filled to a point
        // whatever the join: the difference is next to nothing.
        if (self.join == Join::Miter && miter <= self.miter_limit) || cosine >= 0.9 {
            polygon.push(self.around(
                at,
                (n1.0 + n2.0) / (1.0 + cosine),
                (n1.1 + n2.1) / (1.0 + cosine),
            ));
        }
        polygon.push(self.around(at, n2.0, n2.1));
        Some(polygon)
    }
}

/// The area a line paints. Only its middle is kept; its outline is worked out
/// where it is needed.
#[derive(Debug)]
pub(crate) struct Stroke {
    pen: Pen,
    lines: Vec<Line>,
    chunks: Vec<Chunk>,
    bounds: Area,
    /// How far it paints from its middle, across and up the page.
    reach: (f64, f64),
}

impl Stroke {
    fn new(pen: Pen, mut lines: Vec<Line>) -> Self {
        let mut chunks = Vec::new();
        let mut longest_corner = 1.0f64;
        for (index, line) in lines.iter_mut().enumerate() {
            // Points that repeat have no direction. A line that is only one
            // point still paints its caps.
            let points_drawn = line.points.len();
            line.points.dedup();
            if line.closed && line.points.len() > 1 && line.points.first() == line.points.last() {
                line.points.pop();
            }
            longest_corner = longest_corner.max(pen.longest_corner(line));
            let points = &line.points;
            match points.len() {
                0 => {}
                1 => {
                    if points_drawn > 1 || line.closed {
                        chunks_of(index, points, 1, &mut chunks);
                    }
                }
                count => {
                    let edges = if line.closed { count } else { count - 1 };
                    chunks_of(index, points, edges, &mut chunks);
                }
            }
        }
        let reach = pen.reach(longest_corner);
        for chunk in &mut chunks {
            chunk.bounds = grown(chunk.bounds, reach.0, reach.1);
        }
        let bounds = chunks.iter().fold(bounds_of([]), |all, chunk| {
            [
                all[0].min(chunk.bounds[0]),
                all[1].max(chunk.bounds[1]),
                all[2].min(chunk.bounds[2]),
                all[3].max(chunk.bounds[3]),
            ]
        });
        Self {
            pen,
            lines,
            chunks,
            bounds,
            reach,
        }
    }

    pub(crate) fn points(&self) -> usize {
        self.lines.iter().map(|line| line.points.len()).sum()
    }

    pub(crate) fn bounds(&self) -> Area {
        self.bounds
    }

    fn part(&self, area: Area, work: &mut Work) -> Result<Part> {
        if common(self.bounds, area).is_none() {
            return Ok(Part::Nothing);
        }
        work.spend(self.chunks.len())?;
        let near = grown(area, self.reach.0, self.reach.1);
        let mut edges = Vec::new();
        let mut add = |polygon: Option<Vec<Point>>, work: &mut Work| -> Result<()> {
            let Some(mut polygon) = polygon else {
                return Ok(());
            };
            work.spend(polygon.len())?;
            // All polygons turn the same way, so that together they make one
            // area under the nonzero rule.
            let turning: f64 = (0..polygon.len())
                .map(|index| {
                    let (a, b) = (polygon[index], polygon[(index + 1) % polygon.len()]);
                    a.0 * b.1 - a.1 * b.0
                })
                .sum();
            if turning < 0.0 {
                polygon.reverse();
            }
            edges.extend(
                (0..polygon.len())
                    .map(|index| (polygon[index], polygon[(index + 1) % polygon.len()])),
            );
            Ok(())
        };
        for chunk in &self.chunks {
            if common(chunk.bounds, area).is_none() {
                continue;
            }
            let line = &self.lines[chunk.line];
            let points = &line.points;
            let count = points.len();
            work.spend(chunk.edges.len())?;
            if count == 1 {
                let cap = match self.pen.cap {
                    Cap::Butt => None,
                    Cap::Round => Some(self.pen.dot(points[0])),
                    Cap::Square => Some(
                        [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
                            .iter()
                            .map(|(x, y)| self.pen.around(points[0], *x, *y))
                            .collect(),
                    ),
                };
                add(cap, work)?;
                continue;
            }
            for index in chunk.edges.clone() {
                let (a, b) = (points[index], points[(index + 1) % count]);
                let reached = bounds_of([a, b]);
                if reached[0] >= near[1]
                    || reached[1] <= near[0]
                    || reached[2] >= near[3]
                    || reached[3] <= near[2]
                {
                    continue;
                }
                let Some(d) = self.pen.direction(a, b) else {
                    continue;
                };
                add(Some(self.pen.bar(a, b, d)), work)?;
                let last = !line.closed && index + 2 == count;
                if last {
                    add(self.pen.end(b, d), work)?;
                } else if let Some(e) = self.pen.direction(b, points[(index + 2) % count]) {
                    add(self.pen.corner(b, d, e), work)?;
                }
                if !line.closed && index == 0 {
                    add(self.pen.end(a, (-d.0, -d.1)), work)?;
                }
            }
        }
        Ok(part_of(ClipRule::NonZero, edges, area))
    }
}

/// The part of the segment from `a` to `b` inside the closed area, as the
/// segment's parameters `(start, end)`, or `None` when it misses the area.
fn clip_segment((a, b): Segment, area: Area) -> Option<(f64, f64)> {
    let [left, right, bottom, top] = area;
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut start, mut end) = (0.0f64, 1.0f64);
    for (p, q) in [
        (-dx, a.0 - left),
        (dx, right - a.0),
        (-dy, a.1 - bottom),
        (dy, top - a.1),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let ratio = q / p;
            if p < 0.0 {
                if ratio > end {
                    return None;
                }
                start = start.max(ratio);
            } else {
                if ratio < start {
                    return None;
                }
                end = end.min(ratio);
            }
        }
    }
    Some((start, end))
}

/// The height at which two segments cross, if they do.
fn crossing_height(first: Segment, second: Segment) -> Option<f64> {
    let (p, r) = (first.0, (first.1.0 - first.0.0, first.1.1 - first.0.1));
    let (q, s) = (second.0, (second.1.0 - second.0.0, second.1.1 - second.0.1));
    let denominator = r.0 * s.1 - r.1 * s.0;
    if denominator == 0.0 || !denominator.is_finite() {
        return None;
    }
    let t = ((q.0 - p.0) * s.1 - (q.1 - p.1) * s.0) / denominator;
    let u = ((q.0 - p.0) * r.1 - (q.1 - p.1) * r.0) / denominator;
    let on_segment = -1e-9..=1.0 + 1e-9;
    (on_segment.contains(&t) && on_segment.contains(&u)).then_some(p.1 + t * r.1)
}

/// Where a segment that is not horizontal is at height `y`.
fn x_at((a, b): Segment, y: f64) -> f64 {
    a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1)
}

// ---------------------------------------------------------------------------
// The sweep
// ---------------------------------------------------------------------------

/// How an outline lies in an area.
enum Part {
    /// It misses the area.
    Nothing,
    /// It holds all of the area.
    Everything,
    /// Its edges run through the area.
    Some(PathPart),
}

/// The edges of an outline that matter in one area, counting from the left.
struct PathPart {
    rule: ClipRule,
    /// The edges that meet the area.
    edges: Vec<Segment>,
    /// How far the outline winds, and how many edges there are, left of the
    /// area at its bottom.
    start: (i64, i64),
    /// How that changes going up: height, winding, edges.
    steps: Vec<(f64, i64, i64)>,
}

fn inside(rule: ClipRule, (winding, edges): (i64, i64)) -> bool {
    match rule {
        ClipRule::NonZero => winding != 0,
        ClipRule::EvenOdd => edges % 2 != 0,
    }
}

/// How the closed lines made of `edges` lie in `area`. Edges right of the
/// area may be missing.
fn part_of(rule: ClipRule, edges: Vec<Segment>, area: Area) -> Part {
    let [left, right, bottom, top] = area;
    let mut meeting = Vec::new();
    let mut start = (0i64, 0i64);
    let mut steps: Vec<(f64, i64, i64)> = Vec::new();
    for edge in edges {
        let (a, b) = edge;
        let direction = if a.1 < b.1 {
            1
        } else if a.1 > b.1 {
            -1
        } else {
            continue;
        };
        let (low, high) = (a.1.min(b.1), a.1.max(b.1));
        if high <= bottom || low >= top || a.0.min(b.0) >= right {
            continue;
        }
        if clip_segment(edge, area).is_some() {
            meeting.push(edge);
            continue;
        }
        // It passes the area on one side only.
        if x_at(edge, 0.5 * (low.max(bottom) + high.min(top))) > left {
            continue;
        }
        if low <= bottom {
            start.0 += direction;
            start.1 += 1;
        } else {
            steps.push((low, direction, 1));
        }
        if high < top {
            steps.push((high, -direction, -1));
        }
    }
    // Where one edge ends another starts: most steps cancel out.
    steps.sort_by(|first, second| first.0.total_cmp(&second.0));
    let mut merged: Vec<(f64, i64, i64)> = Vec::with_capacity(steps.len());
    for step in steps {
        match merged.last_mut() {
            Some(last) if last.0 == step.0 => {
                last.1 += step.1;
                last.2 += step.2;
            }
            _ => merged.push(step),
        }
    }
    merged.retain(|(_, winding, edges)| match rule {
        ClipRule::NonZero => *winding != 0,
        ClipRule::EvenOdd => edges % 2 != 0,
    });
    if meeting.is_empty() && merged.is_empty() {
        return if inside(rule, start) {
            Part::Everything
        } else {
            Part::Nothing
        };
    }
    Part::Some(PathPart {
        rule,
        edges: meeting,
        start,
        steps: merged,
    })
}

/// How an axis-aligned box lies in `area`.
fn box_part(bounds: Area, area: Area) -> Part {
    if holds(bounds, area) {
        return Part::Everything;
    }
    if common(bounds, area).is_none() {
        return Part::Nothing;
    }
    let [left, right, bottom, top] = bounds;
    part_of(
        ClipRule::NonZero,
        vec![
            ((left, top), (left, bottom)),
            ((right, bottom), (right, top)),
        ],
        area,
    )
}

/// One piece of a band, between two neighbouring edges.
struct Piece {
    /// Its left and right end at the bottom and at the top of the band.
    left: (f64, f64),
    right: (f64, f64),
    /// The box around it.
    area: Area,
    /// Its exact size.
    size: f64,
}

/// One edge in one band: where it is at the band's bottom, middle and top,
/// and whose edge it is. `None` marks a cut that changes nothing.
struct Crossing {
    bottom: f64,
    middle: f64,
    top: f64,
    path: Option<(usize, i64)>,
}

/// What [`sweep`] reports, from bottom to top and left to right.
enum Swept<'a> {
    /// A piece, and which of the outlines it is inside.
    Piece(&'a Piece, &'a [bool]),
    /// The band with this bottom and top is done.
    BandEnd(f64, f64),
}

/// Cuts `area` into pieces that are wholly inside or outside each of `paths`
/// and hands them to `visit` until it answers `false`. `cell` also cuts the
/// pieces to that width and height; 0 leaves them as they are. They are cut at
/// the heights in `levels` too.
fn sweep(
    area: Area,
    paths: &[PathPart],
    cell: (f64, f64),
    levels: &[f64],
    work: &mut Work,
    mut visit: impl FnMut(Swept, &mut Work) -> Result<bool>,
) -> Result<()> {
    let [left, right, bottom, top] = area;
    let edges: Vec<(usize, Segment)> = paths
        .iter()
        .enumerate()
        .flat_map(|(index, path)| path.edges.iter().map(move |edge| (index, *edge)))
        .collect();
    work.spend(edges.len().saturating_mul(edges.len()) / 2 + 1)?;
    let mut heights = vec![bottom, top];
    for path in paths {
        heights.extend(path.steps.iter().map(|step| step.0));
    }
    for (index, (_, edge)) in edges.iter().enumerate() {
        let (a, b) = *edge;
        heights.extend([a.1, b.1]);
        if let Some((start, end)) = clip_segment(*edge, area) {
            heights.push(a.1 + start * (b.1 - a.1));
            heights.push(a.1 + end * (b.1 - a.1));
        }
        for (_, other) in &edges[index + 1..] {
            if let Some(height) = crossing_height(*edge, *other) {
                work.spend(16)?;
                heights.push(height);
            }
        }
    }
    let cells = |from: f64, to: f64, step: f64| {
        if step > 0.0 {
            ((to - from) / step).ceil().max(1.0) as usize
        } else {
            1
        }
    };
    let cuts = |from: f64, to: f64, count: usize| {
        (1..count).map(move |index| from + (to - from) * index as f64 / count as f64)
    };
    let (columns, rows) = (cells(left, right, cell.0), cells(bottom, top, cell.1));
    // Paid for before the list of them is made.
    work.spend(rows.saturating_add(levels.len()))?;
    heights.extend(cuts(bottom, top, rows));
    heights.extend(levels);
    heights.retain(|height| *height >= bottom && *height <= top);
    heights.sort_by(f64::total_cmp);
    heights.dedup();
    work.spend(heights.len().saturating_mul(edges.len() + paths.len() + 1))?;
    // What lies left of the area, brought up to date band by band.
    let mut beside: Vec<(i64, i64)> = paths.iter().map(|path| path.start).collect();
    let mut next_step = vec![0usize; paths.len()];
    let mut counts = beside.clone();
    let mut state = vec![false; paths.len()];
    let mut crossings: Vec<Crossing> = Vec::new();
    for band in heights.windows(2) {
        let (low, high) = (band[0], band[1]);
        if high - low <= SLIVER {
            continue;
        }
        let y = 0.5 * (low + high);
        for (index, path) in paths.iter().enumerate() {
            while let Some(step) = path.steps.get(next_step[index]).filter(|step| step.0 <= y) {
                beside[index].0 += step.1;
                beside[index].1 += step.2;
                next_step[index] += 1;
            }
        }
        counts.copy_from_slice(&beside);
        crossings.clear();
        for (index, edge) in &edges {
            let (a, b) = *edge;
            let direction = if a.1 <= y && b.1 > y {
                1
            } else if b.1 <= y && a.1 > y {
                -1
            } else {
                continue;
            };
            let x = x_at(*edge, y);
            if x <= left {
                counts[*index].0 += direction;
                counts[*index].1 += 1;
            } else if x < right {
                crossings.push(Crossing {
                    bottom: x_at(*edge, low).clamp(left, right),
                    middle: x,
                    top: x_at(*edge, high).clamp(left, right),
                    path: Some((*index, direction)),
                });
            }
        }
        work.spend(columns)?;
        crossings.extend(cuts(left, right, columns).map(|x| Crossing {
            bottom: x,
            middle: x,
            top: x,
            path: None,
        }));
        crossings.sort_by(|first, second| first.middle.total_cmp(&second.middle));
        crossings.push(Crossing {
            bottom: right,
            middle: right,
            top: right,
            path: None,
        });
        for (index, path) in paths.iter().enumerate() {
            state[index] = inside(path.rule, counts[index]);
        }
        let mut from = (left, left, left);
        for crossing in &crossings {
            if crossing.middle - from.1 > SLIVER {
                let piece = Piece {
                    left: (from.0, from.2),
                    right: (crossing.bottom, crossing.top),
                    area: [
                        from.0.min(from.2),
                        crossing.bottom.max(crossing.top),
                        low,
                        high,
                    ],
                    size: (crossing.middle - from.1) * (high - low),
                };
                if !visit(Swept::Piece(&piece, &state), work)? {
                    return Ok(());
                }
            }
            if let Some((index, direction)) = crossing.path {
                counts[index].0 += direction;
                counts[index].1 += 1;
                state[index] = inside(paths[index].rule, counts[index]);
            }
            from = (crossing.bottom, crossing.middle, crossing.top);
        }
        if !visit(Swept::BandEnd(low, high), work)? {
            return Ok(());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Clipping
// ---------------------------------------------------------------------------

/// The intersection of the axis-aligned rectangles among the clipping paths in
/// force.
#[derive(Debug, Clone, Copy)]
enum ClipRect {
    Unbounded,
    Rect(BoxPts),
    /// The rectangles do not overlap: nothing paints.
    Empty,
}

/// A clipping shape other than one axis-aligned rectangle.
#[derive(Debug)]
pub(crate) enum ClipShape {
    Path(Outline),
    /// A shape that cannot be kept, inside these bounds: a path with more
    /// than [`MAX_PATH_POINTS`] points, or past the page's limit.
    Unknown(Area),
    /// Letters used as a clip (rendering modes 4 to 7), whose outlines are
    /// not read: their bounds and which of the page's letters they are.
    Letters(Area, Range<usize>),
}

/// One link of the clipping shapes in force, newest first. Linked so that
/// `q` copies the state without copying the shapes.
#[derive(Debug)]
pub(crate) struct ClipNode {
    shape: ClipShape,
    parent: Option<Arc<ClipNode>>,
}

impl Drop for ClipNode {
    // Unlinks a long chain without recursing once per link.
    fn drop(&mut self) {
        let mut next = self.parent.take();
        while let Some(node) = next {
            match Arc::try_unwrap(node) {
                Ok(mut node) => next = node.parent.take(),
                Err(_) => break,
            }
        }
    }
}

/// All clipping in force at one time.
#[derive(Debug, Clone)]
pub(crate) struct Clip {
    rect: ClipRect,
    chain: Option<Arc<ClipNode>>,
    /// Letters are among the shapes.
    letters: bool,
    /// How many shapes are in the chain.
    depth: usize,
}

impl Default for Clip {
    fn default() -> Self {
        Self {
            rect: ClipRect::Unbounded,
            chain: None,
            letters: false,
            depth: 0,
        }
    }
}

impl Clip {
    /// Clips to an axis-aligned rectangle known exactly.
    pub(crate) fn rect(&mut self, rect: BoxPts) {
        self.rect = match self.rect {
            ClipRect::Empty => ClipRect::Empty,
            ClipRect::Unbounded => ClipRect::Rect(rect),
            ClipRect::Rect(active) => match rp::intersect_box(active, rect) {
                Some(bounds) => ClipRect::Rect(bounds),
                None => ClipRect::Empty,
            },
        };
    }

    /// Clips to a shape that is not one axis-aligned rectangle.
    pub(crate) fn push(&mut self, shape: ClipShape) {
        self.letters |= matches!(shape, ClipShape::Letters(..));
        self.depth += 1;
        let parent = self.chain.take();
        self.chain = Some(Arc::new(ClipNode { shape, parent }));
    }

    /// The part of an area inside the clipping rectangles.
    pub(crate) fn cut(&self, area: Area) -> Option<Area> {
        match self.rect {
            ClipRect::Unbounded => common(area, area),
            ClipRect::Rect(rect) => common(area, area_of(rect)),
            ClipRect::Empty => None,
        }
    }

    fn nodes(&self) -> impl Iterator<Item = &ClipNode> {
        std::iter::successors(self.chain.as_deref(), |node| node.parent.as_deref())
    }

    /// The steps it takes to find [`Self::letters`].
    pub(crate) fn letters_cost(&self) -> usize {
        if self.letters { self.depth } else { 0 }
    }

    /// The letters used as a clip, one range for each clip made of them.
    pub(crate) fn letters(&self) -> Vec<Range<usize>> {
        if !self.letters {
            return Vec::new();
        }
        self.nodes()
            .filter_map(|node| match &node.shape {
                ClipShape::Letters(_, letters) => Some(letters.clone()),
                _ => None,
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Paints
// ---------------------------------------------------------------------------

/// The blend modes that matter for what shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Blend {
    Normal,
    /// Multiply or Darken: dark letters stay dark under a light colour.
    Multiply,
    Other,
}

/// A transparency group: what is painted in it is put on the page together.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Group {
    /// The group it is painted in; 0 is the page itself.
    pub(crate) parent: usize,
    pub(crate) alpha: f64,
    pub(crate) blend: Blend,
    /// Painted through a soft mask.
    pub(crate) masked: bool,
    /// Blend modes inside do not see what is under the group.
    pub(crate) isolated: bool,
}

impl Group {
    pub(crate) const PAGE: Self = Self {
        parent: 0,
        alpha: 1.0,
        blend: Blend::Normal,
        masked: false,
        isolated: false,
    };
}

/// The outline of something painted.
#[derive(Debug)]
pub(crate) enum Shape {
    /// All of [`Paint::bounds`].
    Bounds,
    Fill(Box<Outline>),
    Line(Box<Stroke>),
    /// Something inside [`Paint::bounds`].
    Unknown,
}

/// A picture's own mask, read only when something is under the picture.
pub(crate) struct Mask {
    pub(crate) data: ImageData,
    /// Image space (the unit square) to user space.
    pub(crate) matrix: Matrix,
}

/// Something painted on the page.
pub(crate) struct Paint {
    /// Where it comes in the painting order.
    pub(crate) seq: u64,
    /// Its bounds, cut to the clipping rectangle and the page box.
    pub(crate) bounds: Area,
    pub(crate) shape: Shape,
    pub(crate) clip: Clip,
    pub(crate) alpha: f64,
    pub(crate) blend: Blend,
    /// `false` when it may leave parts of its outline free: a pattern, a
    /// shading, a soft mask, a dashed line.
    pub(crate) solid: bool,
    /// It is in a layer whose state cannot be told: it is painted as a whole or
    /// not at all.
    pub(crate) unsure: bool,
    pub(crate) colour: Colour,
    pub(crate) mask: Option<usize>,
    /// The group it is painted in.
    pub(crate) group: usize,
}

/// The paints of one page, looked up by place.
struct PaintGrid {
    page: Area,
    cells: Vec<Vec<u32>>,
    /// Paints over many cells.
    large: Vec<u32>,
}

impl PaintGrid {
    fn new(page: Area, paints: &[Paint]) -> Self {
        let mut grid = Self {
            page,
            cells: vec![Vec::new(); GRID * GRID],
            large: Vec::new(),
        };
        for (index, paint) in paints.iter().enumerate() {
            let (columns, rows) = grid.span(paint.bounds);
            if columns.len() * rows.len() > MAX_CELLS_PER_PAINT {
                grid.large.push(index as u32);
                continue;
            }
            for row in rows {
                for column in columns.clone() {
                    grid.cells[row * GRID + column].push(index as u32);
                }
            }
        }
        grid
    }

    /// The columns and rows an area touches.
    fn span(&self, area: Area) -> (Range<usize>, Range<usize>) {
        let along = |low: f64, high: f64, from: f64, to: f64| {
            let cell = |value: f64| {
                let position = (value - from) / (to - from) * GRID as f64;
                // Casting takes care of anything outside the page.
                (position.floor() as usize).min(GRID - 1)
            };
            cell(low)..cell(high) + 1
        };
        (
            along(area[0], area[1], self.page[0], self.page[1]),
            along(area[2], area[3], self.page[2], self.page[3]),
        )
    }

    /// The paints whose bounds overlap `area`, in painting order.
    fn over(&self, area: Area, paints: &[Paint], work: &mut Work) -> Result<Vec<u32>> {
        let mut found = Vec::new();
        let (columns, rows) = self.span(area);
        let cells = rows.flat_map(|row| {
            let cells = &self.cells;
            columns
                .clone()
                .map(move |column| &cells[row * GRID + column])
        });
        for list in cells.chain([&self.large]) {
            work.spend(list.len() + 1)?;
            found.extend(
                list.iter()
                    .copied()
                    .filter(|index| common(paints[*index as usize].bounds, area).is_some()),
            );
        }
        found.sort_unstable();
        found.dedup();
        Ok(found)
    }
}

// ---------------------------------------------------------------------------
// Judging
// ---------------------------------------------------------------------------

/// What a letter is painted with: its fill or its outline.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ink {
    pub(crate) alpha: f64,
    pub(crate) colour: Colour,
}

/// How the letters of one string are painted.
#[derive(Debug)]
pub(crate) struct LetterLook {
    pub(crate) clip: Clip,
    pub(crate) group: usize,
    pub(crate) inks: Vec<Ink>,
    /// It cannot be told how much of the letter itself is painted: a soft
    /// mask, a layer that may be off, or letters used as a clip that something
    /// is painted through.
    pub(crate) unclear: bool,
}

/// Where on the page a letter is judged.
#[derive(Debug, Clone, Copy)]
pub(crate) struct InkPlace {
    /// The unit square to the area looked at.
    matrix: Matrix,
    kind: InkKind,
    /// The letter is of a script whose letters can be lower than a small x.
    low_script: bool,
}

#[derive(Debug, Clone, Copy)]
enum InkKind {
    /// The middle of the letter's own box.
    Outline {
        /// The strip of [`Self::Strip`] at this letter, which says how much of
        /// its line is cut off. `None` in vertical writing.
        line: Option<Matrix>,
    },
    /// The strip above the baseline in which every letter has ink.
    Strip {
        /// The letter can have ink above it that a reader could tell it by.
        reaches_higher: bool,
    },
}

impl InkPlace {
    pub(crate) fn outline(matrix: Matrix, line: Option<Matrix>, low_script: bool) -> Self {
        Self {
            matrix,
            kind: InkKind::Outline { line },
            low_script,
        }
    }

    pub(crate) fn strip(matrix: Matrix, reaches_higher: bool, low_script: bool) -> Self {
        Self {
            matrix,
            kind: InkKind::Strip { reaches_higher },
            low_script,
        }
    }
}

/// The corners of the area between two heights, 0 being the lower side of the
/// unit square under `matrix` and 1 its upper one.
fn corners_between(matrix: Matrix, (low, high): (f64, f64)) -> [Point; 4] {
    [(0.0, low), (1.0, low), (1.0, high), (0.0, high)].map(|(x, y)| matrix.point(x, y))
}

/// The edges of the area between four `corners`, as an index in `parts`, unless
/// it is upright and so the area of `parts` itself.
fn own_edges(corners: &[Point; 4], parts: &mut Parts, work: &mut Work) -> Result<Option<usize>> {
    if polygon_size(corners) >= size(parts.area) * (1.0 - ROUNDING) {
        return Ok(None);
    }
    let shape = Outline::new(ClipRule::NonZero, vec![corners.to_vec()]);
    let part = shape.part(parts.area, work)?;
    Ok(parts.add(part).flatten())
}

/// One layer over or under what is judged.
struct Layer {
    /// The outlines, by index, that a piece must be inside of.
    parts: Vec<usize>,
    alpha: f64,
    blend: Blend,
    solid: bool,
    /// It may not be there at all.
    unsure: bool,
    colour: Colour,
    mask: Option<MaskView>,
    /// The group it is in, 0 when what is judged is in the same one.
    group: usize,
    /// Its colour is blended with Multiply together with its group.
    tinted: bool,
    /// The opacity of the groups it is in, up to the one it shares with what
    /// is judged.
    group_alpha: f64,
}

/// The light a layer passes, at least and at most: `light × pass + add`.
#[derive(Clone, Copy)]
struct Light {
    pass: (f64, f64),
    add: (f64, f64),
}

/// How opaque a layer is in one area, from 0 to 1.
#[derive(Debug, Clone, Copy)]
struct Opacity {
    least: f64,
    average: f64,
    most: f64,
}

impl Opacity {
    const FULL: Self = Self {
        least: 1.0,
        average: 1.0,
        most: 1.0,
    };

    fn times(self, alpha: f64) -> Self {
        Self {
            least: self.least * alpha,
            average: self.average * alpha,
            most: self.most * alpha,
        }
    }

    fn spread(self) -> f64 {
        self.most - self.least
    }
}

impl Layer {
    /// Its opacity in an area, with the samples of its mask there.
    fn opacity(&self, area: Area, work: &mut Work) -> Result<Opacity> {
        let mask = match &self.mask {
            Some(mask) => mask.opacity(area, work)?,
            None => Opacity::FULL,
        };
        Ok(mask.times(self.alpha))
    }

    /// Its opacity at one point.
    fn opacity_at(&self, x: f64, y: f64) -> f64 {
        self.alpha * self.mask.as_ref().map_or(1.0, |mask| mask.at(x, y))
    }

    fn covers(&self, inside: &[bool]) -> bool {
        self.parts.iter().all(|part| inside[*part])
    }

    /// The light it passes when its opacity is between `least` and `most`.
    fn light(&self, (least, most): (f64, f64)) -> Light {
        let brightest = self
            .colour
            .map(|colour| colour.iter().copied().fold(0.0, f64::max));
        let plain = |pass: (f64, f64)| Light {
            pass,
            add: (0.0, 0.0),
        };
        if !self.solid || self.unsure {
            return plain((1.0 - most, 1.0));
        }
        match self.blend {
            Blend::Normal if self.tinted => Light {
                pass: (1.0 - most, 1.0 - least),
                add: (
                    least * brightest.unwrap_or(0.0),
                    most * brightest.unwrap_or(1.0),
                ),
            },
            Blend::Normal => plain((1.0 - most, 1.0 - least)),
            Blend::Multiply => plain((
                1.0 - most * (1.0 - brightest.unwrap_or(0.0)),
                1.0 - least * (1.0 - brightest.unwrap_or(1.0)),
            )),
            // Such a mode can also turn the difference around.
            Blend::Other => plain(((1.0 - 2.0 * most).max(0.0), 1.0)),
        }
    }

    /// The colour of this layer painted on `behind`, when it is there.
    fn painted_on(&self, behind: Colour, alpha: f64) -> Colour {
        let alpha = alpha * self.group_alpha;
        if alpha <= 0.0 {
            return behind;
        }
        if !self.solid || self.tinted || self.blend == Blend::Other {
            return None;
        }
        let colour = self.colour?;
        if self.blend == Blend::Normal && alpha >= 1.0 - ROUNDING {
            return Some(colour);
        }
        let mut result = behind?;
        for (value, own) in result.iter_mut().zip(colour) {
            *value = match self.blend {
                Blend::Multiply => *value * (1.0 - alpha + alpha * own),
                _ => *value * (1.0 - alpha) + alpha * own,
            };
        }
        Some(result)
    }
}

/// The colours that may be behind a letter: `base` with `layers` (each with its
/// opacity) painted on it, with and without those that may not be there.
/// `false` when there are too many.
fn colours_behind<'l>(
    base: Colour,
    layers: impl Iterator<Item = (&'l Layer, f64)>,
    colours: &mut Vec<Colour>,
) -> bool {
    colours.clear();
    colours.push(base);
    for (layer, alpha) in layers {
        for index in 0..colours.len() {
            let painted = layer.painted_on(colours[index], alpha);
            if !layer.unsure {
                colours[index] = painted;
            } else if !colours.contains(&painted) {
                colours.push(painted);
            }
        }
        if colours.len() > MAX_COLOURS_BEHIND {
            return false;
        }
    }
    true
}

/// Whether a letter stands out from what is behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Contrast {
    None,
    /// It depends on a layer whose state cannot be told.
    Unsure,
    Certain,
}

/// What a reader sees of a small part of a letter or picture.
#[derive(Debug, Clone, Copy)]
struct Seen {
    /// The share of it that stands out, or may do so.
    share: f64,
    /// The light on that share, at least and at most.
    light: (f64, f64),
}

impl Seen {
    const NOTHING: Self = Self {
        share: 0.0,
        light: (0.0, 0.0),
    };
}

/// Finds the layers that cover a piece, with their opacity there. The answer
/// says how many masks vary within the piece.
fn layers_over<'l>(
    layers: &'l [Layer],
    inside: &[bool],
    piece: &Piece,
    work: &mut Work,
    found: &mut Vec<(&'l Layer, Opacity)>,
) -> Result<usize> {
    found.clear();
    let mut varying = 0;
    for layer in layers.iter().filter(|layer| layer.covers(inside)) {
        let opacity = layer.opacity(piece.area, work)?;
        varying += usize::from(opacity.spread() > 0.0);
        found.push((layer, opacity));
    }
    Ok(varying)
}

/// The average opacity of each layer, at least and at most.
fn on_average<'l>(found: &[(&'l Layer, Opacity)]) -> impl Iterator<Item = (&'l Layer, (f64, f64))> {
    found
        .iter()
        .map(|(layer, opacity)| (*layer, (opacity.average, opacity.average)))
}

/// Decoded mask samples and how to find those under an area.
struct MaskView {
    samples: Rc<ImageOpacity>,
    from_page: Matrix,
}

impl MaskView {
    /// The opacity of the sample at one point of the page.
    fn at(&self, x: f64, y: f64) -> f64 {
        let ImageOpacity::Samples {
            width,
            height,
            alpha,
        } = self.samples.as_ref()
        else {
            return 1.0;
        };
        let (across, up) = self.from_page.point(x, y);
        let nearest = |share: f64, count: u32| {
            // Casting takes care of anything outside the mask.
            ((share * f64::from(count)).floor() as usize).min(count.max(1) as usize - 1)
        };
        let index = nearest(1.0 - up, *height) * *width as usize + nearest(across, *width);
        alpha
            .get(index)
            .map_or(0.0, |value| f64::from(*value) / 255.0)
    }

    /// Adds the places where `area` is to be cut from left to right and from
    /// bottom to top, so that each part lies in one sample. A mask at an angle
    /// is cut into parts of about half a sample instead.
    fn add_cuts(
        &self,
        area: Area,
        columns: &mut Vec<f64>,
        rows: &mut Vec<f64>,
        work: &mut Work,
    ) -> Result<()> {
        let ImageOpacity::Samples { width, height, .. } = self.samples.as_ref() else {
            return Ok(());
        };
        let [left, right, bottom, top] = area;
        let (wide, high) = (f64::from(*width), f64::from(*height));
        let Matrix { a, b, c, d, .. } = self.from_page;
        let start = self.from_page.point(left, bottom);
        // How many samples along the mask's width and height one passes on the
        // way to the right and to the top of the area.
        let to_right = (a * wide * (right - left), b * high * (right - left));
        let to_top = (c * wide * (top - bottom), d * high * (top - bottom));
        let level = |samples: f64| samples.abs() <= SAMPLE_DRIFT;
        if level(to_right.1) && level(to_top.0) {
            add_sample_edges(columns, (left, right), start.0, to_right.0, wide, work)?;
            add_sample_edges(rows, (bottom, top), start.1, to_top.1, high, work)
        } else if level(to_right.0) && level(to_top.1) {
            add_sample_edges(columns, (left, right), start.1, to_right.1, high, work)?;
            add_sample_edges(rows, (bottom, top), start.0, to_top.0, wide, work)
        } else {
            let halves = |(x, y): (f64, f64)| (2.0 * x.abs().max(y.abs())).ceil().max(1.0) as usize;
            for (cuts, (from, to), count) in [
                (columns, (left, right), halves(to_right)),
                (rows, (bottom, top), halves(to_top)),
            ] {
                work.spend(count)?;
                cuts.extend(
                    (1..count).map(|index| from + (to - from) * index as f64 / count as f64),
                );
            }
            Ok(())
        }
    }

    /// The opacity in an area of the page, from every sample in it. A sample
    /// that is only partly in the area counts for that part of the average.
    fn opacity(&self, area: Area, work: &mut Work) -> Result<Opacity> {
        let ImageOpacity::Samples {
            width,
            height,
            alpha,
        } = self.samples.as_ref()
        else {
            return Ok(Opacity::FULL);
        };
        let [left, right, bottom, top] = area;
        let corners = bounds_of(
            [(left, bottom), (right, bottom), (left, top), (right, top)]
                .map(|(x, y)| self.from_page.point(x, y)),
        );
        let columns = SampleSpan::new(corners[0], corners[1], *width);
        let rows = SampleSpan::new(1.0 - corners[3], 1.0 - corners[2], *height);
        work.spend(columns.count().saturating_mul(rows.count()) / 4 + 1)?;
        let (mut least, mut most) = (255u8, 0u8);
        let (mut total, mut weight) = (0.0f64, 0.0f64);
        for row in rows.samples.clone() {
            let start = row * *width as usize;
            let Some(samples) =
                alpha.get(start + columns.samples.start..start + columns.samples.end)
            else {
                continue;
            };
            let mut sum = 0u64;
            for value in samples {
                least = least.min(*value);
                most = most.max(*value);
                sum += u64::from(*value);
            }
            // All samples but the first and the last lie wholly in the area.
            let mut inside = sum as f64;
            let mut share = samples.len() as f64;
            for column in columns.ends() {
                let outside = 1.0 - columns.share(column);
                inside -= outside * f64::from(samples[column - columns.samples.start]);
                share -= outside;
            }
            total += rows.share(row) * inside;
            weight += rows.share(row) * share;
        }
        let (least, most) = (f64::from(least.min(most)) / 255.0, f64::from(most) / 255.0);
        Ok(Opacity {
            least,
            // Rounding must not take it out of its range.
            average: (total / weight / 255.0).max(least).min(most),
            most,
        })
    }
}

/// Adds the edges between the samples of a mask that lie between `from` and `to`.
/// `start` is where `from` is on that side of the mask, as a share of its
/// `count` samples, and `passed` how many samples it is from there to `to`.
fn add_sample_edges(
    cuts: &mut Vec<f64>,
    (from, to): (f64, f64),
    start: f64,
    passed: f64,
    count: f64,
    work: &mut Work,
) -> Result<()> {
    let start = start * count;
    let first = start.min(start + passed).max(0.0).ceil();
    let last = start.max(start + passed).min(count).floor();
    if passed.abs() <= SAMPLE_EDGE || first > last {
        return Ok(());
    }
    let edges = (last - first) as usize + 1;
    work.spend(edges)?;
    cuts.extend(
        (0..edges).map(|index| from + (first + index as f64 - start) / passed * (to - from)),
    );
    Ok(())
}

/// Where to cut `area` so that all of `masks` are even in each part: from left
/// to right and from bottom to top, both ends included.
fn sample_cuts<'m>(
    masks: impl Iterator<Item = &'m MaskView>,
    area: Area,
    work: &mut Work,
) -> Result<(Vec<f64>, Vec<f64>)> {
    let [left, right, bottom, top] = area;
    let (mut columns, mut rows) = (vec![left, right], vec![bottom, top]);
    for mask in masks {
        mask.add_cuts(area, &mut columns, &mut rows, work)?;
    }
    for (cuts, from, to) in [(&mut columns, left, right), (&mut rows, bottom, top)] {
        cuts.retain(|cut| *cut >= from && *cut <= to);
        cuts.sort_by(f64::total_cmp);
        // Two masks with the same samples can differ by a rounding error.
        cuts.dedup_by(|next, cut| *next - *cut <= SLIVER);
    }
    Ok((columns, rows))
}

/// The samples along one side of a mask that an area reaches.
struct SampleSpan {
    low: f64,
    high: f64,
    samples: Range<usize>,
}

impl SampleSpan {
    /// `low` and `high` are shares of the side, of `count` samples.
    fn new(low: f64, high: f64, count: u32) -> Self {
        let side = f64::from(count.max(1));
        let (low, high) = (low.clamp(0.0, 1.0) * side, high.clamp(0.0, 1.0) * side);
        let first = ((low + SAMPLE_EDGE).floor() as usize).min(count.max(1) as usize - 1);
        let last = ((high - SAMPLE_EDGE).ceil().max(0.0) as usize).max(first + 1);
        Self {
            low,
            high,
            samples: first..last,
        }
    }

    fn count(&self) -> usize {
        self.samples.len()
    }

    /// How much of one sample the area reaches. A single one counts in full.
    fn share(&self, sample: usize) -> f64 {
        if self.count() == 1 {
            return 1.0;
        }
        let start = sample as f64;
        (self.high.min(start + 1.0) - self.low.max(start)).clamp(0.0, 1.0)
    }

    /// The first and the last sample, or the only one.
    fn ends(&self) -> impl Iterator<Item = usize> {
        let last = self.samples.end - 1;
        [
            Some(self.samples.start),
            (last > self.samples.start).then_some(last),
        ]
        .into_iter()
        .flatten()
    }
}

/// The answer for the last piece looked at. Without masks, a piece inside the
/// same outlines has the same one, and most neighbouring pieces are.
#[derive(Default)]
struct LastPiece {
    inside: Vec<bool>,
    /// `None` before the first piece.
    seen: Option<Seen>,
}

impl LastPiece {
    fn answer(&self, inside: &[bool]) -> Option<Seen> {
        self.seen.filter(|_| self.inside == inside)
    }

    fn keep(&mut self, inside: &[bool], seen: Seen) {
        self.inside.clear();
        self.inside.extend_from_slice(inside);
        self.seen = Some(seen);
    }
}

/// The outlines met in one area. Shapes shared by several paints, such as
/// their clipping, are worked out once.
struct Parts {
    area: Area,
    paths: Vec<PathPart>,
    clips: BTreeMap<*const ClipNode, Option<Option<usize>>>,
}

impl Parts {
    fn new(area: Area) -> Self {
        Self {
            area,
            paths: Vec::new(),
            clips: BTreeMap::new(),
        }
    }

    /// `None` when the outline misses the area, `Some(None)` when it holds
    /// all of it, else its index in [`Self::paths`].
    fn add(&mut self, part: Part) -> Option<Option<usize>> {
        match part {
            Part::Nothing => None,
            Part::Everything => Some(None),
            Part::Some(path) => {
                self.paths.push(path);
                Some(Some(self.paths.len() - 1))
            }
        }
    }

    /// Adds the outlines of `clip` to `indexes`. `None` when nothing of the
    /// area is inside them all; otherwise whether every one is known.
    fn add_clip(
        &mut self,
        clip: &Clip,
        indexes: &mut Vec<usize>,
        work: &mut Work,
    ) -> Result<Option<bool>> {
        match clip.rect {
            ClipRect::Unbounded => {}
            ClipRect::Empty => return Ok(None),
            ClipRect::Rect(rect) => match self.add(box_part(area_of(rect), self.area)) {
                None => return Ok(None),
                Some(index) => indexes.extend(index),
            },
        }
        let mut known = true;
        for node in clip.nodes() {
            work.spend(1)?;
            let key = std::ptr::from_ref(node);
            let part = match self.clips.get(&key) {
                Some(part) => *part,
                None => {
                    let part = match &node.shape {
                        ClipShape::Path(outline) => outline.part(self.area, work)?,
                        ClipShape::Unknown(bounds) | ClipShape::Letters(bounds, _) => {
                            box_part(*bounds, self.area)
                        }
                    };
                    let part = self.add(part);
                    self.clips.insert(key, part);
                    part
                }
            };
            match part {
                None => return Ok(None),
                Some(index) => indexes.extend(index),
            }
            known &= matches!(node.shape, ClipShape::Path(_));
        }
        Ok(Some(known))
    }
}

/// How a picture shows.
pub(crate) struct PictureLook<'a> {
    pub(crate) seq: u64,
    pub(crate) matrix: Matrix,
    pub(crate) clip: &'a Clip,
    pub(crate) group: usize,
    /// It is painted through a soft mask other than its own, or in a layer that
    /// may be off.
    pub(crate) unclear: bool,
}

/// Judges what shows of the letters and pictures of one page, once everything
/// on it has been painted.
pub(crate) struct Judge<'a> {
    document: &'a Document,
    page: Area,
    paints: &'a [Paint],
    groups: &'a [Group],
    masks: &'a [Mask],
    grid: PaintGrid,
    letter_work: Work,
    picture_work: Work,
    /// Decoded masks of picture objects; one that is not an object of its own
    /// is kept by its index in [`Self::masks`].
    opacities: BTreeMap<std::result::Result<ObjectId, usize>, Rc<ImageOpacity>>,
    mask_samples_left: u64,
}

impl<'a> Judge<'a> {
    pub(crate) fn new(
        document: &'a Document,
        page_index: u32,
        page: BoxPts,
        paints: &'a [Paint],
        groups: &'a [Group],
        masks: &'a [Mask],
    ) -> Self {
        let page = area_of(page);
        Self {
            document,
            page,
            paints,
            groups,
            masks,
            grid: PaintGrid::new(page, paints),
            letter_work: Work {
                left: MAX_LETTER_WORK,
                page_index,
            },
            picture_work: Work {
                left: MAX_PICTURE_WORK,
                page_index,
            },
            opacities: BTreeMap::new(),
            mask_samples_left: MAX_MASK_SAMPLES_PER_PAGE,
        }
    }

    /// A group and the groups it is in. The page itself, 0, comes last.
    fn groups_around(&self, group: usize) -> Vec<usize> {
        let mut around = vec![group];
        let mut current = group;
        while current != 0 {
            current = self.groups[current].parent;
            around.push(current);
        }
        around
    }

    fn opacity_of(&mut self, mask: usize) -> Rc<ImageOpacity> {
        let data = &self.masks[mask].data;
        let key = match data {
            ImageData::Indirect(id) => Ok(*id),
            ImageData::Owned(_) => Err(mask),
        };
        if let Some(opacity) = self.opacities.get(&key) {
            return Rc::clone(opacity);
        }
        let stream = match data {
            ImageData::Owned(stream) => Some(stream.as_ref()),
            ImageData::Indirect(id) => self
                .document
                .get_object(*id)
                .and_then(lopdf::Object::as_stream)
                .ok(),
        };
        let opacity = match stream {
            Some(stream) => {
                let limit = self.mask_samples_left;
                // Every mask counts with the size it claims, also one that
                // turns out to be opaque or cannot be read.
                self.mask_samples_left =
                    limit.saturating_sub(mask_samples(self.document, stream).max(1));
                image_opacity(self.document, stream, limit)
            }
            None => ImageOpacity::Unknown,
        };
        let opacity = Rc::new(opacity);
        self.opacities.insert(key, Rc::clone(&opacity));
        opacity
    }

    /// A paint as a layer over what is judged in `parts`, or `None` when it
    /// does not reach there. `around` are the groups of what is judged.
    fn layer(
        &mut self,
        paint: &Paint,
        around: &[usize],
        parts: &mut Parts,
        work: &mut Work,
    ) -> Result<Option<Layer>> {
        let mut indexes = Vec::new();
        let mut solid = paint.solid;
        match parts.add(box_part(paint.bounds, parts.area)) {
            None => return Ok(None),
            Some(index) => indexes.extend(index),
        }
        let shape = match &paint.shape {
            Shape::Bounds => Part::Everything,
            Shape::Fill(outline) => outline.part(parts.area, work)?,
            Shape::Line(stroke) => stroke.part(parts.area, work)?,
            Shape::Unknown => {
                solid = false;
                Part::Everything
            }
        };
        match parts.add(shape) {
            None => return Ok(None),
            Some(index) => indexes.extend(index),
        }
        match parts.add_clip(&paint.clip, &mut indexes, work)? {
            None => return Ok(None),
            Some(known) => solid &= known,
        }

        let mut alpha = paint.alpha;
        let mut mask = None;
        if let Some(index) = paint.mask {
            match inverted(self.masks[index].matrix) {
                None => solid = false,
                Some(from_page) => {
                    let samples = self.opacity_of(index);
                    match samples.as_ref() {
                        ImageOpacity::Opaque => {}
                        ImageOpacity::Unknown => solid = false,
                        ImageOpacity::Samples { .. } => {
                            let view = MaskView { samples, from_page };
                            let opacity = view.opacity(parts.area, work)?;
                            if opacity.most <= 0.0 {
                                return Ok(None);
                            }
                            if opacity.spread() <= 0.0 {
                                alpha *= opacity.most;
                            } else {
                                mask = Some(view);
                            }
                        }
                    }
                }
            }
        }

        // The groups between the paint and the one it shares with what is
        // judged. Inside an isolated group blend modes do not see what is
        // under it, so there they paint like Normal.
        let mut blend = paint.blend;
        let mut tinted = false;
        let mut group_alpha = 1.0;
        let mut current = paint.group;
        while !around.contains(&current) {
            work.spend(GROUP_WORK)?;
            let group = &self.groups[current];
            group_alpha *= group.alpha;
            if group.isolated {
                blend = Blend::Normal;
                tinted = false;
            }
            tinted |= group.blend == Blend::Multiply;
            if group.masked || group.blend == Blend::Other {
                solid = false;
            }
            current = group.parent;
        }
        Ok(Some(Layer {
            parts: indexes,
            alpha,
            blend,
            solid,
            unsure: paint.unsure,
            colour: paint.colour,
            mask,
            group: if around.contains(&paint.group) {
                0
            } else {
                paint.group
            },
            tinted,
            group_alpha,
        }))
    }

    /// The light that passes all of `layers` (each with its opacity, at least
    /// and at most), given in painting order, at least and at most.
    fn light_through<'l>(
        &self,
        layers: impl Iterator<Item = (&'l Layer, (f64, f64))>,
        around: &[usize],
        work: &mut Work,
    ) -> Result<(f64, f64)> {
        let mut page = (1.0, 1.0);
        // The other groups by number. A group is made after the one it is in,
        // so it has the higher number.
        let mut open: BTreeMap<usize, (f64, f64)> = BTreeMap::new();
        for (layer, alpha) in layers {
            let light = layer.light(alpha);
            let passed = match layer.group {
                0 => &mut page,
                group => open.entry(group).or_insert((1.0, 1.0)),
            };
            passed.0 = passed.0 * light.pass.0 + light.add.0;
            passed.1 = passed.1 * light.pass.1 + light.add.1;
        }
        while let Some((group, light)) = open.pop_last() {
            work.spend(GROUP_WORK)?;
            let Group { parent, alpha, .. } = self.groups[group];
            let passed = if parent == 0 || around.contains(&parent) {
                &mut page
            } else {
                open.entry(parent).or_insert((1.0, 1.0))
            };
            passed.0 *= 1.0 - alpha * (1.0 - light.0);
            passed.1 *= 1.0 - alpha * (1.0 - light.1);
        }
        Ok(page)
    }

    /// What a reader sees of the small parts of `area`, worked out at each
    /// sample of the masks and then averaged. Patterns that lie on each other are
    /// seen as they fall together this way.
    fn seen_by_sample(
        &self,
        behind: &[(&Layer, Opacity)],
        over: &[(&Layer, Opacity)],
        mut contrast: impl FnMut(&[(&Layer, Opacity)], &[f64]) -> Contrast,
        area: Area,
        around: &[usize],
        work: &mut Work,
    ) -> Result<Seen> {
        let varying: Vec<(usize, &MaskView, f64)> = behind
            .iter()
            .chain(over)
            .enumerate()
            .filter(|(_, (_, opacity))| opacity.spread() > 0.0)
            .filter_map(|(index, (layer, _))| Some((index, layer.mask.as_ref()?, layer.alpha)))
            .collect();
        let (columns, rows) = sample_cuts(varying.iter().map(|(_, mask, _)| *mask), area, work)?;
        work.spend(
            (columns.len() * varying.len())
                .saturating_mul(rows.len())
                .saturating_add(behind.len() + over.len()),
        )?;
        let mut opacities: Vec<f64> = behind
            .iter()
            .chain(over)
            .map(|(_, opacity)| opacity.average)
            .collect();
        let mut last: Option<(Contrast, (f64, f64))> = None;
        let (mut share, mut light) = (0.0, (0.0, 0.0));
        for row in rows.windows(2) {
            for column in columns.windows(2) {
                let (x, y) = (0.5 * (column[0] + column[1]), 0.5 * (row[0] + row[1]));
                let mut changed = false;
                for (index, mask, alpha) in &varying {
                    let opacity = mask.at(x, y) * alpha;
                    changed |= opacities[*index] != opacity;
                    opacities[*index] = opacity;
                }
                let (contrast, passed) = match last.filter(|_| !changed) {
                    Some(last) => last,
                    None => {
                        work.spend(opacities.len())?;
                        let contrast = contrast(behind, &opacities);
                        let passed = if contrast == Contrast::None {
                            (0.0, 0.0)
                        } else {
                            let layers = over
                                .iter()
                                .zip(&opacities[behind.len()..])
                                .map(|((layer, _), own)| (*layer, (*own, *own)));
                            self.light_through(layers, around, work)?
                        };
                        *last.insert((contrast, passed))
                    }
                };
                if contrast == Contrast::None {
                    continue;
                }
                let weight = (column[1] - column[0]) * (row[1] - row[0]);
                share += weight;
                light.1 += weight * passed.1;
                if contrast == Contrast::Certain {
                    light.0 += weight * passed.0;
                }
            }
        }
        if share <= 0.0 {
            return Ok(Seen::NOTHING);
        }
        Ok(Seen {
            share: (share / size(area)).min(1.0),
            light: (light.0 / share, light.1 / share),
        })
    }

    /// Whether a reader sees a letter.
    pub(crate) fn letter(
        &mut self,
        place: &InkPlace,
        seq: u64,
        look: &LetterLook,
    ) -> Result<GlyphVisibility> {
        let mut work = std::mem::replace(
            &mut self.letter_work,
            Work {
                left: 0,
                page_index: 0,
            },
        );
        let result = self.judge_place(place, seq, look, &mut work);
        self.letter_work = work;
        result
    }

    fn judge_place(
        &mut self,
        place: &InkPlace,
        seq: u64,
        look: &LetterLook,
        work: &mut Work,
    ) -> Result<GlyphVisibility> {
        use GlyphVisibility::{Clipped, OutsidePage, Unclear, Visible};
        let whole = (0.0, 1.0);
        let reaches_higher = match place.kind {
            InkKind::Strip { reaches_higher } => reaches_higher,
            InkKind::Outline { line } => {
                if let Some(line) = line
                    && self.is_cut_off(line, &look.clip, work)?
                {
                    let strip = corners_between(line, whole);
                    let strip = self.judge_letter(strip, SHOWING_STRIP, seq, look, work)?;
                    return self.judge_cut_off(line, place.low_script, strip, seq, look, work);
                }
                let own = corners_between(place.matrix, whole);
                return self.judge_letter(own, SHOWING_OUTLINE, seq, look, work);
            }
        };
        let strip = corners_between(place.matrix, whole);
        let strip = self.judge_letter(strip, SHOWING_STRIP, seq, look, work)?;
        if strip == Visible && !place.low_script {
            return Ok(strip);
        }
        if self.is_cut_off(place.matrix, &look.clip, work)? {
            return self.judge_cut_off(place.matrix, place.low_script, strip, seq, look, work);
        }
        if !reaches_higher || matches!(strip, Visible | Unclear | Clipped | OutsidePage) {
            return Ok(strip);
        }
        // The upper part of a letter may still show. What covers the rest may be
        // a bar that only leaves out where this font has no ink, so it cannot be
        // told.
        let higher = corners_between(place.matrix, (1.0, 1.0 + HIGHER_INK));
        Ok(
            match self.judge_letter(higher, SHOWING_HIGHER, seq, look, work)? {
                Visible | Unclear => Unclear,
                _ => strip,
            },
        )
    }

    /// Judges a letter of a line that is cut off at the bottom, such as the last
    /// one in a table cell. All letters of the line get the same answer: it is
    /// read as long as its small letters show. Only letters of a low script are
    /// left out earlier. What covers the rest is most often the border of the
    /// cell, so it never makes the letter unclear. `strip` is the answer for the
    /// strip.
    fn judge_cut_off(
        &mut self,
        line: Matrix,
        low_script: bool,
        strip: GlyphVisibility,
        seq: u64,
        look: &LetterLook,
        work: &mut Work,
    ) -> Result<GlyphVisibility> {
        use GlyphVisibility::{Clipped, Unclear, Visible};
        let found = self.judge_small_letters(line, strip, seq, look, work)?;
        if found != Visible || !low_script {
            return Ok(found);
        }
        let low = corners_between(line, LOW_LETTERS);
        Ok(
            match self.judge_letter(low, SHOWING_LOW_LETTERS, seq, look, work)? {
                Unclear => Clipped,
                low => low,
            },
        )
    }

    /// Judges a letter of a cut-off line by whether its small letters show.
    fn judge_small_letters(
        &mut self,
        line: Matrix,
        strip: GlyphVisibility,
        seq: u64,
        look: &LetterLook,
        work: &mut Work,
    ) -> Result<GlyphVisibility> {
        use GlyphVisibility::{Clipped, Unclear, Visible};
        if strip == Visible {
            return Ok(strip);
        }
        let tops = corners_between(line, SMALL_TOPS);
        let tops = self.judge_letter(tops, SHOWING_TOPS, seq, look, work)?;
        if tops == Visible {
            return Ok(tops);
        }
        if strip != Unclear && tops != Unclear {
            return Ok(strip);
        }
        // It is still unclear when that lies in the letter itself.
        work.spend(look.clip.depth)?;
        let unclear = look.unclear
            || look
                .clip
                .nodes()
                .any(|node| !matches!(node.shape, ClipShape::Path(_)))
            || self
                .groups_around(look.group)
                .iter()
                .any(|group| self.groups[*group].masked);
        Ok(match (unclear, strip) {
            (true, _) => Unclear,
            (false, Unclear) => Clipped,
            (false, _) => strip,
        })
    }

    /// Whether clipping or the edge of the page cuts off a line at the bottom.
    /// `line` is the strip at one of its letters.
    fn is_cut_off(&self, line: Matrix, clip: &Clip, work: &mut Work) -> Result<bool> {
        let foot = self.share_inside(&corners_between(line, LINE_FOOT), clip, work)?;
        if foot >= 1.0 - FOOT_CUT {
            return Ok(false);
        }
        let head = self.share_inside(&corners_between(line, LINE_HEAD), clip, work)?;
        // A letter that is cut at the side misses as much of both.
        Ok(foot < head * (1.0 - FOOT_CUT))
    }

    /// The share of the area between four `corners` that is on the page and inside
    /// `clip`.
    fn share_inside(&self, corners: &[Point; 4], clip: &Clip, work: &mut Work) -> Result<f64> {
        work.spend(1)?;
        let area = bounds_of(*corners);
        if clip.chain.is_none() && holds(self.page, area) && clip.cut(area) == Some(area) {
            return Ok(1.0);
        }
        let mut parts = Parts::new(area);
        let edge = own_edges(corners, &mut parts, work)?;
        let mut indexes: Vec<usize> = edge.into_iter().collect();
        match parts.add(box_part(self.page, area)) {
            None => return Ok(0.0),
            Some(index) => indexes.extend(index),
        }
        if parts.add_clip(clip, &mut indexes, work)?.is_none() {
            return Ok(0.0);
        }
        let mut inside_all = 0.0;
        sweep(area, &parts.paths, (0.0, 0.0), &[], work, |swept, work| {
            if let Swept::Piece(piece, inside) = swept {
                work.spend(1 + inside.len() / 16)?;
                if indexes.iter().all(|index| inside[*index]) {
                    inside_all += piece.size;
                }
            }
            Ok(true)
        })?;
        Ok(inside_all / polygon_size(corners))
    }

    /// Judges the area between four `corners`. It shows when at least the share
    /// `least` of it can be seen.
    fn judge_letter(
        &mut self,
        corners: [Point; 4],
        least: f64,
        seq: u64,
        look: &LetterLook,
        work: &mut Work,
    ) -> Result<GlyphVisibility> {
        work.spend(1)?;
        let area = bounds_of(corners);
        let whole = polygon_size(&corners);
        // The least that must be seen.
        let enough = least * whole * (1.0 - ROUNDING);
        if common(area, self.page).is_none_or(|part| size(part) < enough) {
            return Ok(GlyphVisibility::OutsidePage);
        }

        // The letter's own paint.
        let around = self.groups_around(look.group);
        let mut unclear = look.unclear;
        let mut group_alpha = 1.0;
        let mut judge_colour = true;
        for group in around.iter().map(|group| &self.groups[*group]) {
            group_alpha *= group.alpha;
            unclear |= group.masked;
            judge_colour &= group.blend == Blend::Normal;
        }
        let inks: Vec<Ink> = look
            .inks
            .iter()
            .map(|ink| Ink {
                alpha: ink.alpha * group_alpha,
                colour: ink.colour,
            })
            .filter(|ink| !is_faint(ink.alpha))
            .collect();
        if inks.is_empty() {
            return Ok(GlyphVisibility::Invisible);
        }
        judge_colour &= inks.iter().all(|ink| ink.colour.is_some());
        let shows_on = |behind: Colour| {
            inks.iter().any(|ink| match (ink.colour, behind) {
                (Some(own), Some(behind)) => {
                    let difference = own
                        .iter()
                        .zip(behind)
                        .map(|(own, behind)| (own - behind).abs())
                        .fold(0.0, f64::max);
                    ink.alpha * difference > SAME_COLOUR + ROUNDING
                }
                _ => true,
            })
        };

        let mut parts = Parts::new(area);
        let edge = own_edges(&corners, &mut parts, work)?;
        // Its clipping, the page box included.
        let mut clip = Vec::new();
        match parts.add(box_part(self.page, area)) {
            None => return Ok(GlyphVisibility::OutsidePage),
            Some(index) => clip.extend(index),
        }
        match parts.add_clip(&look.clip, &mut clip, work)? {
            None => return Ok(GlyphVisibility::Clipped),
            Some(known) => unclear |= !known,
        }

        let paints = self.paints;
        let near = self.grid.over(area, paints, work)?;
        let before = &near[..near.partition_point(|index| paints[*index as usize].seq < seq)];
        // What is painted through the letter itself, used as a clip, has its
        // number and is neither.
        let after = &near[near.partition_point(|index| paints[*index as usize].seq <= seq)..];
        let paint = |index: &u32| &paints[*index as usize];

        // What is behind it matters only when the letter could have the
        // colour of the page or of something painted before it.
        const PAGE_COLOUR: Colour = Some([1.0, 1.0, 1.0]);
        let cannot_blend_in = |paint: &Paint| {
            paint.colour.is_none()
                || (paint.solid
                    && paint.mask.is_none()
                    && paint.blend == Blend::Normal
                    && paint.alpha >= 1.0 - ROUNDING
                    && around.contains(&paint.group)
                    && shows_on(paint.colour))
        };
        judge_colour &= !(shows_on(PAGE_COLOUR) && before.iter().map(paint).all(cannot_blend_in));
        let mut base = PAGE_COLOUR;
        let mut behind: Vec<Layer> = Vec::new();
        if judge_colour {
            for index in before.iter().rev() {
                let Some(layer) = self.layer(paint(index), &around, &mut parts, work)? else {
                    continue;
                };
                let hides_the_rest = layer.parts.is_empty()
                    && layer.solid
                    && !layer.unsure
                    && layer.mask.is_none()
                    && layer.blend == Blend::Normal
                    && layer.alpha * layer.group_alpha >= 1.0 - ROUNDING;
                if hides_the_rest {
                    base = layer.painted_on(None, layer.alpha);
                    break;
                }
                behind.push(layer);
            }
            behind.reverse();
            if behind.is_empty() {
                if !shows_on(base) {
                    return Ok(GlyphVisibility::Invisible);
                }
                judge_colour = false;
            }
        }

        // What is painted over it.
        let mut over: Vec<Layer> = Vec::new();
        let mut most_covered = 0.0;
        for index in after.iter().rev() {
            let bounds = paint(index).bounds;
            most_covered += common(bounds, area).map_or(0.0, size);
        }
        if clip.is_empty() && !judge_colour && !unclear && most_covered <= whole - enough {
            // Too little is covered to hide it, whatever the shapes are.
            return Ok(GlyphVisibility::Visible);
        }
        for index in after.iter().rev() {
            let Some(layer) = self.layer(paint(index), &around, &mut parts, work)? else {
                continue;
            };
            let full = (layer.alpha, layer.alpha);
            let alone = self.light_through(std::iter::once((&layer, full)), &around, work)?;
            if alone.0 >= 1.0 - ROUNDING && !layer.tinted {
                // It leaves everything as it is.
                continue;
            }
            if layer.parts.is_empty()
                && layer.mask.is_none()
                && !layer.tinted
                && alone.1 <= HIDING_LIGHT + ROUNDING
            {
                return Ok(GlyphVisibility::Covered);
            }
            over.push(layer);
        }
        over.reverse();

        let masked = over.iter().chain(&behind).any(|layer| layer.mask.is_some());
        let cell = if masked {
            (
                (area[1] - area[0]) / MASK_CELLS,
                (area[3] - area[2]) / MASK_CELLS,
            )
        } else {
            (0.0, 0.0)
        };
        let layers = over.len() + behind.len() + 1;
        let mut colours = Vec::new();
        // Whether it stands out when the layers behind it have `opacities`.
        let mut contrast = |behind: &[(&Layer, Opacity)], opacities: &[f64]| {
            if !judge_colour {
                return Contrast::Certain;
            }
            let painted = behind
                .iter()
                .zip(opacities)
                .map(|((layer, _), own)| (*layer, *own));
            if !colours_behind(base, painted, &mut colours) {
                return Contrast::Unsure;
            }
            match colours.iter().filter(|colour| shows_on(**colour)).count() {
                0 => Contrast::None,
                count if count == colours.len() => Contrast::Certain,
                _ => Contrast::Unsure,
            }
        };
        // The size of what is inside the clipping, of that what stands out
        // from its background, and of that what may show and does show.
        let (mut clipped_in, mut coloured, mut may_show, mut shows) = (0.0, 0.0, 0.0, 0.0);
        let mut known = LastPiece::default();
        let (mut under, mut on_top) = (Vec::new(), Vec::new());
        sweep(area, &parts.paths, cell, &[], work, |swept, work| {
            let Swept::Piece(piece, inside) = swept else {
                return Ok(true);
            };
            work.spend(1 + inside.len() / 16)?;
            if edge.is_some_and(|index| !inside[index]) || !clip.iter().all(|index| inside[*index])
            {
                return Ok(true);
            }
            clipped_in += piece.size;
            let seen = match known.answer(inside).filter(|_| !masked) {
                Some(seen) => seen,
                None => {
                    work.spend(layers)?;
                    let mut varying = layers_over(&over, inside, piece, work, &mut on_top)?;
                    let mut varying_behind = 0;
                    if judge_colour {
                        varying_behind = layers_over(&behind, inside, piece, work, &mut under)?;
                        varying += varying_behind;
                    }
                    let seen = if varying > 1 {
                        self.seen_by_sample(
                            &under,
                            &on_top,
                            &mut contrast,
                            piece.area,
                            &around,
                            work,
                        )?
                    } else {
                        // The average of a single mask is exact.
                        let mut of = |own: fn(&Opacity) -> f64| {
                            let opacities: Vec<f64> =
                                under.iter().map(|(_, opacity)| own(opacity)).collect();
                            contrast(&under, &opacities)
                        };
                        let mut stands_out = of(|own| own.average);
                        if varying_behind > 0 && stands_out != Contrast::Certain {
                            // On a pattern it need only stand out from a part.
                            for other in [of(|own| own.least), of(|own| own.most)] {
                                if other == Contrast::Certain || stands_out == Contrast::None {
                                    stands_out = other;
                                }
                            }
                        }
                        if stands_out == Contrast::None {
                            Seen::NOTHING
                        } else {
                            let mut light =
                                self.light_through(on_average(&on_top), &around, work)?;
                            if stands_out == Contrast::Unsure {
                                light.0 = 0.0;
                            }
                            Seen { share: 1.0, light }
                        }
                    };
                    known.keep(inside, seen);
                    seen
                }
            };
            let part = seen.share * piece.size;
            coloured += part;
            if seen.light.1 > HIDING_LIGHT + ROUNDING {
                may_show += part;
            }
            if seen.light.0 > SHOWING_LIGHT + ROUNDING && !unclear {
                shows += part;
            }
            Ok(shows < enough)
        })?;
        Ok(if shows >= enough {
            GlyphVisibility::Visible
        } else if clipped_in < enough {
            GlyphVisibility::Clipped
        } else if coloured < enough {
            GlyphVisibility::Invisible
        } else if may_show < enough {
            GlyphVisibility::Covered
        } else {
            GlyphVisibility::Unclear
        })
    }

    /// The parts a picture is judged in: squares over its place on the page.
    fn tiles(&self, picture: &Outline) -> Vec<Area> {
        let Some([left, right, bottom, top]) = common(picture.bounds(), self.page) else {
            return Vec::new();
        };
        // A very large page gets larger tiles, not more of them.
        let side = PICTURE_TILE
            .max((right - left) / 64.0)
            .max((top - bottom) / 64.0);
        let columns = ((right - left) / side).ceil().max(1.0) as usize;
        let rows = ((top - bottom) / side).ceil().max(1.0) as usize;
        let mut tiles = Vec::with_capacity(columns * rows);
        for row in 0..rows {
            for column in 0..columns {
                tiles.push([
                    left + (right - left) * column as f64 / columns as f64,
                    left + (right - left) * (column + 1) as f64 / columns as f64,
                    bottom + (top - bottom) * row as f64 / rows as f64,
                    bottom + (top - bottom) * (row + 1) as f64 / rows as f64,
                ]);
            }
        }
        tiles
    }

    /// Whether any part of a picture is inside the page box and its clipping.
    /// `true` when that cannot be told.
    pub(crate) fn picture_is_drawn(&mut self, look: &PictureLook) -> bool {
        let picture = Outline::unit_square(look.matrix);
        if look.clip.chain.is_none() {
            // The bounds of the picture are exact for the rectangle alone.
            return common(picture.bounds(), self.page)
                .and_then(|shown| look.clip.cut(shown))
                .is_some();
        }
        let tiles = self.tiles(&picture);
        let work = &mut self.picture_work;
        for tile in tiles {
            let drawn = (|| -> Result<bool> {
                let mut parts = Parts::new(tile);
                let mut indexes = Vec::new();
                match parts.add(picture.part(tile, work)?) {
                    None => return Ok(false),
                    Some(index) => indexes.extend(index),
                }
                if parts.add_clip(look.clip, &mut indexes, work)?.is_none() {
                    return Ok(false);
                }
                let mut drawn = false;
                sweep(tile, &parts.paths, (0.0, 0.0), &[], work, |swept, _| {
                    if let Swept::Piece(_, inside) = swept {
                        drawn = indexes.iter().all(|index| inside[*index]);
                    }
                    Ok(!drawn)
                })?;
                Ok(drawn)
            })();
            if !matches!(drawn, Ok(false)) {
                return true;
            }
        }
        false
    }

    /// How much of a picture a reader sees. Strips up to 1 pt wide may be
    /// hidden; its own mask does not count.
    pub(crate) fn picture(&mut self, look: &PictureLook) -> ImageVisibility {
        let picture = Outline::unit_square(look.matrix);
        if reaches_out(&picture, self.page) {
            return ImageVisibility::PartlyHidden;
        }
        let around = self.groups_around(look.group);
        let mut unclear = look.unclear || around.iter().any(|group| self.groups[*group].masked);
        let (mut any_shows, mut may_show) = (false, false);
        let mut work = std::mem::replace(
            &mut self.picture_work,
            Work {
                left: 0,
                page_index: 0,
            },
        );
        let mut hidden = false;
        for tile in self.tiles(&picture) {
            // Tiles overlap, so that a hidden part on their border is seen.
            let Some(tile) = common(grown(tile, PICTURE_STRIP, PICTURE_STRIP), self.page) else {
                continue;
            };
            match self.judge_tile(&picture, tile, look, &around, &mut work) {
                Ok(tile) => {
                    any_shows |= tile.any_shows;
                    may_show |= tile.may_show;
                    unclear |= tile.unclear;
                    hidden = tile.hidden;
                }
                Err(_) => {
                    unclear = true;
                    may_show = true;
                }
            }
            if hidden {
                break;
            }
            if work.left == 0 {
                // The rest of it is not looked at.
                unclear = true;
                may_show = true;
                break;
            }
        }
        // Once the limit is met, the pictures that follow are unclear too.
        self.picture_work = work;
        if hidden || !may_show {
            ImageVisibility::PartlyHidden
        } else if unclear || !any_shows {
            ImageVisibility::Unclear
        } else {
            ImageVisibility::Shown
        }
    }

    fn judge_tile(
        &mut self,
        picture: &Outline,
        tile: Area,
        look: &PictureLook,
        around: &[usize],
        work: &mut Work,
    ) -> Result<TileAnswer> {
        let mut answer = TileAnswer::default();
        let mut parts = Parts::new(tile);
        let edge = match parts.add(picture.part(tile, work)?) {
            None => return Ok(answer),
            Some(index) => index,
        };
        let mut clip = Vec::new();
        let (clipped_away, clip_known) = match parts.add_clip(look.clip, &mut clip, work)? {
            None => (true, true),
            Some(known) => (false, known),
        };
        let paints = self.paints;
        let near = self.grid.over(tile, paints, work)?;
        let split = near.partition_point(|index| paints[*index as usize].seq <= look.seq);
        let mut over = Vec::new();
        for index in &near[split..] {
            if let Some(layer) = self.layer(&paints[*index as usize], around, &mut parts, work)? {
                over.push(layer);
            }
        }
        if !clipped_away && clip_known && clip.is_empty() && over.is_empty() {
            answer.any_shows = true;
            answer.may_show = true;
            return Ok(answer);
        }
        let masked = over.iter().any(|layer| layer.mask.is_some());
        let cell = if masked {
            (PATTERN_CELL, PATTERN_CELL)
        } else {
            (0.0, PICTURE_BAND)
        };
        let in_picture = |inside: &[bool]| edge.is_none_or(|index| inside[index]);
        let cut_away = |inside: &[bool]| clipped_away || !clip.iter().all(|index| inside[*index]);
        let mut search = HiddenSearch::default();
        let mut known = LastPiece::default();
        let mut found = Vec::new();
        sweep(tile, &parts.paths, cell, &[], work, |swept, work| {
            let (piece, inside) = match swept {
                Swept::Piece(piece, inside) => (piece, inside),
                Swept::BandEnd(low, high) => return search.end_band(low, high, &mut answer, work),
            };
            work.spend(1 + inside.len() / 16)?;
            if !in_picture(inside) {
                return Ok(true);
            }
            let light = if cut_away(inside) {
                (0.0, 0.0)
            } else if let Some(seen) = known.answer(inside).filter(|_| !masked) {
                seen.light
            } else {
                work.spend(over.len())?;
                let light = if layers_over(&over, inside, piece, work, &mut found)? > 1 {
                    let contrast = |_: &[(&Layer, Opacity)], _: &[f64]| Contrast::Certain;
                    self.seen_by_sample(&[], &found, contrast, piece.area, around, work)?
                        .light
                } else {
                    self.light_through(on_average(&found), around, work)?
                };
                known.keep(inside, Seen { share: 1.0, light });
                light
            };
            search.add(piece, light, clip_known, &mut answer);
            Ok(true)
        })?;
        if !masked || answer.hidden {
            return Ok(answer);
        }

        // Once more at each sample of the masks: a solid strip can be narrower
        // than the parts above.
        let masks = || over.iter().filter_map(|layer| layer.mask.as_ref());
        let (columns, rows) = sample_cuts(masks(), tile, work)?;
        let mut search = HiddenSearch::default();
        let mut last: Option<(Vec<bool>, Vec<f64>, (f64, f64))> = None;
        let bands = (0.0, PICTURE_BAND);
        sweep(tile, &parts.paths, bands, &rows, work, |swept, work| {
            let (piece, inside) = match swept {
                Swept::Piece(piece, inside) => (piece, inside),
                Swept::BandEnd(low, high) => return search.end_band(low, high, &mut answer, work),
            };
            work.spend(1 + inside.len() / 16)?;
            if !in_picture(inside) {
                return Ok(true);
            }
            if cut_away(inside) {
                search.add(piece, (0.0, 0.0), clip_known, &mut answer);
                return Ok(true);
            }
            work.spend(over.len())?;
            let covering: Vec<&Layer> = over.iter().filter(|layer| layer.covers(inside)).collect();
            let y = 0.5 * (piece.area[2] + piece.area[3]);
            // The cuts between its left and its right edge, which can be
            // slanted.
            let first = columns.partition_point(|x| *x <= piece.left.0.max(piece.left.1));
            let end = columns.partition_point(|x| *x < piece.right.0.min(piece.right.1));
            let cuts = columns.get(first..end).unwrap_or_default();
            let mut left = piece.left;
            for index in 0..=cuts.len() {
                let right = cuts.get(index).map_or(piece.right, |x| (*x, *x));
                let x = 0.25 * (left.0 + left.1 + right.0 + right.1);
                work.spend(covering.len())?;
                let same = last.as_ref().is_some_and(|(outlines, opacities, _)| {
                    outlines == inside
                        && covering
                            .iter()
                            .zip(opacities)
                            .all(|(layer, own)| layer.opacity_at(x, y) == *own)
                });
                if !same {
                    let opacities: Vec<f64> = covering
                        .iter()
                        .map(|layer| layer.opacity_at(x, y))
                        .collect();
                    let layers = covering
                        .iter()
                        .zip(&opacities)
                        .map(|(layer, own)| (*layer, (*own, *own)));
                    let light = self.light_through(layers, around, work)?;
                    last = Some((inside.to_vec(), opacities, light));
                }
                let light = last.as_ref().map_or((0.0, 0.0), |last| last.2);
                let part = Piece {
                    left,
                    right,
                    area: [
                        left.0.min(left.1),
                        right.0.max(right.1),
                        piece.area[2],
                        piece.area[3],
                    ],
                    size: 0.0,
                };
                search.add(&part, light, clip_known, &mut answer);
                left = right;
            }
            Ok(true)
        })?;
        Ok(answer)
    }
}

/// How many samples the mask of a picture claims to have. Its data counts too:
/// many pictures can name the same mask.
pub(crate) fn mask_samples(document: &Document, stream: &Stream) -> u64 {
    let mask = [b"SMask".as_slice(), b"Mask"]
        .iter()
        .find_map(|key| {
            let object = stream.dict.get(key).ok()?;
            document.dereference(object).ok()?.1.as_stream().ok()
        })
        .unwrap_or(stream);
    let side = |long: &[u8], short: &[u8]| {
        mask.dict
            .get(long)
            .or_else(|_| mask.dict.get(short))
            .and_then(|object| document.dereference(object))
            .and_then(|(_, object)| object.as_i64())
            .map_or(0, |value| u64::try_from(value).unwrap_or(0))
    };
    side(b"Width", b"W")
        .saturating_mul(side(b"Height", b"H"))
        .saturating_add(mask.content.len() as u64 / 4)
}

/// What one part of a picture shows.
#[derive(Default)]
struct TileAnswer {
    /// Some of it shows for certain.
    any_shows: bool,
    /// Some of it may show.
    may_show: bool,
    /// More than a thin strip is hidden.
    hidden: bool,
    /// More than a thin strip may be hidden.
    unclear: bool,
}

/// The parts of a picture that are hidden, and those that may be.
#[derive(Default)]
struct HiddenSearch {
    hidden: HiddenSquare,
    maybe_hidden: HiddenSquare,
}

impl HiddenSearch {
    /// Adds a part of the picture with the light on it, at least and at most.
    fn add(&mut self, piece: &Piece, light: (f64, f64), clip_known: bool, answer: &mut TileAnswer) {
        if light.1 <= HIDING_LIGHT + ROUNDING {
            self.hidden.add(piece);
            self.maybe_hidden.add(piece);
            return;
        }
        answer.may_show = true;
        if light.0 <= SHOWING_LIGHT + ROUNDING || !clip_known {
            self.maybe_hidden.add(piece);
        } else {
            answer.any_shows = true;
        }
    }

    /// Ends a band. `false` once something is hidden: that is the answer.
    fn end_band(
        &mut self,
        low: f64,
        high: f64,
        answer: &mut TileAnswer,
        work: &mut Work,
    ) -> Result<bool> {
        answer.hidden |= self.hidden.end_band(low, high, work)?;
        answer.unclear |= self.maybe_hidden.end_band(low, high, work)?;
        Ok(!answer.hidden)
    }
}

/// Looks for a square of more than 1 pt among the pieces added to it: a
/// hidden part without one is only a thin strip.
#[derive(Default)]
struct HiddenSquare {
    /// Runs of touching pieces in this band: left and right end at its bottom
    /// and top.
    runs: Vec<((f64, f64), (f64, f64))>,
    /// Upright boxes that end with the last band: left, right and bottom.
    boxes: Vec<(f64, f64, f64)>,
}

impl HiddenSquare {
    fn add(&mut self, piece: &Piece) {
        match self.runs.last_mut() {
            Some((_, right))
                if (right.0 - piece.left.0).abs() <= 1e-6
                    && (right.1 - piece.left.1).abs() <= 1e-6 =>
            {
                *right = piece.right;
            }
            _ => self.runs.push((piece.left, piece.right)),
        }
    }

    fn end_band(&mut self, low: f64, high: f64, work: &mut Work) -> Result<bool> {
        let before = std::mem::take(&mut self.boxes);
        work.spend(self.runs.len().saturating_mul(before.len() + 1))?;
        for (left, right) in self.runs.drain(..) {
            let (left, right) = (left.0.max(left.1), right.0.min(right.1));
            if right - left < PICTURE_STRIP {
                continue;
            }
            self.boxes.push((left, right, low));
            for (box_left, box_right, bottom) in &before {
                let (left, right) = (left.max(*box_left), right.min(*box_right));
                if right - left >= PICTURE_STRIP {
                    self.boxes.push((left, right, *bottom));
                }
            }
        }
        Ok(self
            .boxes
            .iter()
            .any(|(_, _, bottom)| high - bottom >= PICTURE_STRIP))
    }
}

/// Whether more than a thin strip of a picture lies outside the page box.
fn reaches_out(picture: &Outline, page: Area) -> bool {
    let Some(corners) = picture.lines.first() else {
        return true;
    };
    // Each side of the page in turn, the picture turned so that it is the
    // left one. `limit` is where the page starts.
    let sides: [(Vec<Point>, f64); 4] = [
        (corners.clone(), page[0]),
        (corners.iter().map(|p| (-p.0, p.1)).collect(), -page[1]),
        (corners.iter().map(|p| (p.1, p.0)).collect(), page[2]),
        (corners.iter().map(|p| (-p.1, p.0)).collect(), -page[3]),
    ];
    let mut outside = 0.0;
    for (corners, limit) in &sides {
        // A square next to the page side fits when both of its upright sides
        // do, as the picture has no dents.
        let near = upright_cut(corners, *limit);
        let far = upright_cut(corners, *limit - PICTURE_STRIP);
        if let (Some(near), Some(far)) = (near, far)
            && near.1.min(far.1) - near.0.max(far.0) >= PICTURE_STRIP
        {
            return true;
        }
        outside += size_left_of(corners, *limit);
    }
    let [left, right, bottom, top] = picture.bounds;
    outside > PICTURE_STRIP * (right - left).max(top - bottom)
        && outside > 0.1 * polygon_size(corners)
}

/// The lowest and highest point of a polygon without dents at `x`.
fn upright_cut(corners: &[Point], x: f64) -> Option<(f64, f64)> {
    let mut found: Option<(f64, f64)> = None;
    for index in 0..corners.len() {
        let (a, b) = (corners[index], corners[(index + 1) % corners.len()]);
        if a.0.min(b.0) > x || a.0.max(b.0) < x {
            continue;
        }
        let ends = if a.0 == b.0 {
            [a.1, b.1]
        } else {
            [a.1 + (x - a.0) * (b.1 - a.1) / (b.0 - a.0); 2]
        };
        for y in ends {
            found = Some(found.map_or((y, y), |(low, high)| (low.min(y), high.max(y))));
        }
    }
    found
}

fn polygon_size(corners: &[Point]) -> f64 {
    let doubled: f64 = (0..corners.len())
        .map(|index| {
            let (a, b) = (corners[index], corners[(index + 1) % corners.len()]);
            a.0 * b.1 - a.1 * b.0
        })
        .sum();
    doubled.abs() / 2.0
}

/// The size of the part of a polygon without dents left of `x`.
fn size_left_of(corners: &[Point], x: f64) -> f64 {
    let mut kept = Vec::with_capacity(corners.len() + 2);
    for index in 0..corners.len() {
        let (a, b) = (corners[index], corners[(index + 1) % corners.len()]);
        if a.0 <= x {
            kept.push(a);
        }
        if (a.0 < x && b.0 > x) || (a.0 > x && b.0 < x) {
            kept.push((x, a.1 + (x - a.0) * (b.1 - a.1) / (b.0 - a.0)));
        }
    }
    polygon_size(&kept)
}
