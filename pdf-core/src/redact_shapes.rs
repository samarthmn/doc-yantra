//! What the outline of a path or clip says about an area.
//!
//! A shape whose outline runs through an area can be a letter drawn as a path.
//! One whose outline lies outside every area cannot say what is in them: the
//! background and the border around a text do not have to go with it. Neither
//! says a plain rectangle anything about letters, unless it is as small and
//! narrow as one.

use crate::redact_ir::{Colour, Point, Segment, round};
use crate::redact_pure::{ClipRule, Matrix};
use crate::redact_types::BoxPts;

/// `[left, right, bottom, top]` on the page.
pub(crate) type Area = [f64; 4];

/// A stem is no wider than this, in points.
const WIDEST_STEM: f64 = 20.0;
/// Bars lower than this, in points, may be dashes or stems of turned letters.
const LOWEST_BOX: f64 = 3.0;
/// Something this many times as long as it is wide is a rule, not a letter.
const RULE: f64 = 15.0;
/// A drawn line has to be this long as well, in points: thin letters are drawn
/// with lines too.
const SHORTEST_RULE: f64 = 36.0;
/// Straight pieces that stand for one curve where only its inside matters.
const CURVE_PIECES: u32 = 8;
/// Coordinates this close are the same, in points.
const SAME: f64 = 0.005;

pub(crate) fn area_of(bounds: BoxPts) -> Area {
    [bounds.left, bounds.right, bounds.bottom, bounds.top].map(f64::from)
}

pub(crate) fn box_of([left, right, bottom, top]: Area) -> BoxPts {
    BoxPts {
        left: left as f32,
        right: right as f32,
        bottom: bottom as f32,
        top: top as f32,
    }
}

/// The part of `a` that is in `b`; empty (left past right) if there is none.
pub(crate) fn common(a: Area, b: Area) -> Area {
    [
        a[0].max(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].min(b[3]),
    ]
}

/// The box around two boxes.
pub(crate) fn common_hull(a: Area, b: Area) -> Area {
    [
        a[0].min(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].max(b[3]),
    ]
}

pub(crate) fn is_empty([left, right, bottom, top]: Area) -> bool {
    !(left < right && bottom < top)
}

pub(crate) fn holds(outer: Area, inner: Area) -> bool {
    outer[0] <= inner[0] && outer[1] >= inner[1] && outer[2] <= inner[2] && outer[3] >= inner[3]
}

pub(crate) fn has_point([left, right, bottom, top]: Area, (x, y): Point) -> bool {
    left < x && x < right && bottom < y && y < top
}

pub(crate) fn grown([left, right, bottom, top]: Area, margin: f64) -> Area {
    [left - margin, right + margin, bottom - margin, top + margin]
}

pub(crate) fn around(points: impl IntoIterator<Item = Point>) -> Area {
    points.into_iter().fold(
        [
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ],
        |[left, right, bottom, top], (x, y)| [left.min(x), right.max(x), bottom.min(y), top.max(y)],
    )
}

/// Whether the box `area` meets a box that was turned or slanted, given by its
/// corners. The upright box around these is known to meet it.
pub(crate) fn meets_turned(area: Area, corners: &[Point; 4]) -> bool {
    let [left, right, bottom, top] = area;
    let area = [(left, bottom), (left, top), (right, bottom), (right, top)];
    // They are apart if they are when seen along one of the sides.
    [(0, 1), (1, 2)].into_iter().all(|(from, to)| {
        let (from, to) = (corners[from], corners[to]);
        let side = (to.0 - from.0, to.1 - from.1);
        let reach = |points: &[Point; 4]| {
            points
                .iter()
                .map(|point| point.1 * side.0 - point.0 * side.1)
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), place| {
                    (low.min(place), high.max(place))
                })
        };
        let (own, other) = (reach(corners), reach(&area));
        // A flat box has nothing to tell along its side.
        own.0 >= own.1 || (own.0 < other.1 && other.0 < own.1)
    })
}

/// Whether upright rectangles stay upright under `matrix`.
pub(crate) fn is_upright(matrix: Matrix) -> bool {
    let Matrix { a, b, c, d, .. } = matrix;
    let largest = a.abs().max(b.abs()).max(c.abs()).max(d.abs()) * 1e-7;
    (b.abs() <= largest && c.abs() <= largest) || (a.abs() <= largest && d.abs() <= largest)
}

pub(crate) fn inverted(matrix: Matrix) -> Option<Matrix> {
    let Matrix { a, b, c, d, e, f } = matrix;
    let determinant = a * d - b * c;
    let inverse = Matrix {
        a: d / determinant,
        b: -b / determinant,
        c: -c / determinant,
        d: a / determinant,
        e: (c * f - d * e) / determinant,
        f: (b * e - a * f) / determinant,
    };
    inverse.is_finite().then_some(inverse)
}

/// The upright rectangle `area` as a path in content that `base` takes to the
/// page, with this many decimals.
pub(crate) fn rectangle(area: Area, base: Matrix, decimals: i32) -> Option<Segment> {
    if !is_upright(base) {
        return None;
    }
    let back = inverted(base)?;
    let [left, right, bottom, top] =
        around([back.point(area[0], area[2]), back.point(area[1], area[3])])
            .map(|value| round(value, decimals));
    Some(Segment::Rect(
        (left, bottom),
        round(right - left, decimals),
        round(top - bottom, decimals),
    ))
}

// ---------------------------------------------------------------------------
// Outlines
// ---------------------------------------------------------------------------

/// The pieces of a path that do not hang together.
pub(crate) fn contours(shape: &[Segment]) -> impl Iterator<Item = &[Segment]> {
    // A path may go on from the corner of a rectangle; it is one piece with it.
    shape
        .chunk_by(|_, next| !matches!(next, Segment::Move(_) | Segment::Rect(..)))
        .filter(|contour| !matches!(contour, [Segment::Move(_)]))
}

/// The only piece of a path that has one.
pub(crate) fn only_contour(shape: &[Segment]) -> Option<&[Segment]> {
    let mut pieces = contours(shape);
    pieces.next().filter(|_| pieces.next().is_none())
}

/// Calls `see` with the points that hold each edge of a contour on the page:
/// the ends of a line, and the control points of a curve too. The edge that
/// closes it is always among them.
fn for_each_edge(contour: &[Segment], base: Matrix, mut see: impl FnMut(&[Point])) {
    if let Some((current, start)) = for_each_drawn_edge(contour, base, &mut see) {
        see(&[current, start]);
    }
}

/// The same without the edge from the end to the start of a contour that is
/// open; gives its ends.
fn for_each_drawn_edge(
    contour: &[Segment],
    base: Matrix,
    mut see: impl FnMut(&[Point]),
) -> Option<(Point, Point)> {
    let on_page = |(x, y): Point| base.point(x, y);
    let mut start = (0.0, 0.0);
    let mut current = start;
    for segment in contour {
        match *segment {
            Segment::Move(to) => {
                current = on_page(to);
                start = current;
            }
            Segment::Line(to) => {
                let to = on_page(to);
                see(&[current, to]);
                current = to;
            }
            Segment::Curve(first, second, to) => {
                let points = [current, on_page(first), on_page(second), on_page(to)];
                see(&points);
                current = points[3];
            }
            Segment::CurveFromCurrent(second, to) => {
                let points = [current, current, on_page(second), on_page(to)];
                see(&points);
                current = points[3];
            }
            Segment::CurveToEnd(first, to) => {
                let to = on_page(to);
                see(&[current, on_page(first), to, to]);
                current = to;
            }
            Segment::Rect((x, y), width, height) => {
                let corners = [
                    (x, y),
                    (x + width, y),
                    (x + width, y + height),
                    (x, y + height),
                ]
                .map(on_page);
                for index in 0..4 {
                    see(&[corners[index], corners[(index + 1) % 4]]);
                }
                start = corners[0];
                current = start;
            }
            Segment::Close => {
                see(&[current, start]);
                current = start;
            }
        }
    }
    (current != start).then_some((current, start))
}

/// Calls `see` with every point of a shape on the page, control points included.
pub(crate) fn for_each_point(shape: &[Segment], base: Matrix, mut see: impl FnMut(Point)) {
    for contour in contours(shape) {
        for_each_edge(contour, base, |points| {
            points.iter().copied().for_each(&mut see)
        });
    }
}

/// The direction of a contour in its own coordinates.
pub(crate) fn runs_clockwise(contour: &[Segment]) -> bool {
    let mut twice = 0.0;
    for_each_edge(contour, Matrix::IDENTITY, |points| {
        if let [a, .., b] = points {
            twice += a.0 * b.1 - b.0 * a.1;
        }
    });
    twice < 0.0
}

/// The box around a shape on the page.
pub(crate) fn reach(shape: &[Segment], base: Matrix) -> Area {
    let mut reach = around([]);
    for contour in contours(shape) {
        for_each_edge(contour, base, |points| {
            let edge = around(points.iter().copied());
            reach = common_hull(reach, edge);
        });
    }
    reach
}

/// Whether the outline of a shape, `pen` points thick to each side, runs
/// through what `meets` tells.
pub(crate) fn outline_meets(
    shape: &[Segment],
    base: Matrix,
    pen: f64,
    mut meets: impl FnMut(BoxPts) -> bool,
) -> bool {
    let mut found = false;
    for contour in contours(shape) {
        for_each_edge(contour, base, |points| {
            found = found || meets(box_of(grown(around(points.iter().copied()), pen)));
        });
    }
    found
}

/// The upright rectangle that a contour is on the page, if it is one.
pub(crate) fn plain_box(contour: &[Segment], base: Matrix) -> Option<Area> {
    let on_page = |(x, y): Point| base.point(x, y);
    let corners = match contour {
        [Segment::Rect((x, y), width, height)]
        | [Segment::Rect((x, y), width, height), Segment::Close]
            if is_upright(base) =>
        {
            return Some(around([
                on_page((*x, *y)),
                on_page((x + width, y + height)),
            ]));
        }
        [Segment::Move(a), rest @ ..] => {
            let mut corners = vec![on_page(*a)];
            for segment in rest.iter().take(6) {
                match segment {
                    Segment::Line(to) => corners.push(on_page(*to)),
                    Segment::Close => {}
                    _ => return None,
                }
            }
            if rest.len() > 5 {
                return None;
            }
            corners
        }
        _ => return None,
    };
    let near = |a: Point, b: Point| (a.0 - b.0).abs() <= SAME && (a.1 - b.1).abs() <= SAME;
    let corners = match corners.as_slice() {
        [a, b, c, d] => [*a, *b, *c, *d],
        [a, b, c, d, e] if near(*a, *e) => [*a, *b, *c, *d],
        _ => return None,
    };
    let area = around(corners);
    let level = |a: Point, b: Point| (a.1 - b.1).abs() <= SAME;
    let upright = |a: Point, b: Point| (a.0 - b.0).abs() <= SAME;
    let [a, b, c, d] = corners;
    let is_box = (level(a, b) && upright(b, c) && level(c, d) && upright(d, a))
        || (upright(a, b) && level(b, c) && upright(c, d) && level(d, a));
    is_box.then_some(area)
}

/// The place of a contour that is one level or upright line.
pub(crate) fn plain_line(contour: &[Segment], base: Matrix) -> Option<Area> {
    let ([Segment::Move((ax, ay)), Segment::Line((bx, by))]
    | [
        Segment::Move((ax, ay)),
        Segment::Line((bx, by)),
        Segment::Close,
    ]) = contour
    else {
        return None;
    };
    let (a, b) = (base.point(*ax, *ay), base.point(*bx, *by));
    ((a.0 - b.0).abs() <= SAME || (a.1 - b.1).abs() <= SAME).then_some(around([a, b]))
}

/// The box around a shape that fills at least this `share` of it.
pub(crate) fn fills_its_box(contour: &[Segment], base: Matrix, share: f64) -> Option<Area> {
    if !is_upright(base) {
        return None;
    }
    let mut fill = Fill::new(ClipRule::NonZero);
    fill.add(contour, base);
    let twice: f64 = fill
        .edges
        .iter()
        .map(|(a, b)| a.0 * b.1 - b.0 * a.1)
        .sum::<f64>()
        .abs();
    let area = reach(contour, base);
    let whole = (area[1] - area[0]) * (area[3] - area[2]);
    (whole > 0.0 && twice / 2.0 >= share * whole).then_some(area)
}

/// Where a plain box or line lies next to the areas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Meeting {
    /// Its outline is clear of them.
    Clear,
    /// It runs through an area from one side to another.
    Through,
    /// One of its corners is in an area.
    Corner,
    /// It is in an area, or may be a letter that reaches into one.
    Letter,
}

/// `line`: it was drawn as a line and not as a filled box.
pub(crate) fn meeting<'a, I: Iterator<Item = &'a BoxPts>>(
    place: Area,
    line: bool,
    near: impl Fn(f64, f64) -> I,
) -> Meeting {
    let [left, right, bottom, top] = place;
    let edges = [
        [left, right, bottom, bottom],
        [left, right, top, top],
        [left, left, bottom, top],
        [right, right, bottom, top],
    ];
    let mut found = Meeting::Clear;
    for area in near(bottom, top) {
        let area = area_of(*area);
        let meets = |edge: &Area| {
            area[0] < edge[1] && edge[0] < area[1] && area[2] < edge[3] && edge[2] < area[3]
        };
        if !edges.iter().any(meets) {
            // A line is no background, however thick it is.
            if line && holds(place, area) {
                return Meeting::Letter;
            }
            continue;
        }
        if holds(area, place) || may_be_letter(right - left, top - bottom, line) {
            return Meeting::Letter;
        }
        let corner = [(left, bottom), (left, top), (right, bottom), (right, top)]
            .into_iter()
            .any(|corner| has_point(area, corner));
        found = if corner || found == Meeting::Corner {
            Meeting::Corner
        } else {
            Meeting::Through
        };
    }
    found
}

/// Whether a box of this size may be the letter I, a dot, a dash or a stroke of
/// a letter.
pub(crate) fn may_be_letter(width: f64, height: f64, line: bool) -> bool {
    let (short, long) = (width.min(height), width.max(height));
    short <= WIDEST_STEM
        && (width < 1.5 * height || short < LOWEST_BOX)
        && (long < RULE * short || (line && long < SHORTEST_RULE))
}

// ---------------------------------------------------------------------------
// Insides
// ---------------------------------------------------------------------------

/// What a path fills, or a clip leaves, on the page.
pub(crate) struct Fill {
    rule: ClipRule,
    edges: Vec<(Point, Point)>,
}

impl Fill {
    fn new(rule: ClipRule) -> Self {
        Self {
            rule,
            edges: Vec::new(),
        }
    }

    pub(crate) fn of(shape: &[Segment], base: Matrix, rule: ClipRule) -> Self {
        let mut fill = Self::new(rule);
        for contour in contours(shape) {
            fill.add(contour, base);
        }
        fill
    }

    /// The line along a path, for [`Self::is_near`] only.
    pub(crate) fn line_of(shape: &[Segment], base: Matrix) -> Self {
        let mut line = Self::new(ClipRule::NonZero);
        for contour in contours(shape) {
            for_each_drawn_edge(contour, base, |points| line.add_edge(points));
        }
        line
    }

    /// Whether an edge comes as near as `distance` to a point.
    pub(crate) fn is_near(&self, (x, y): Point, distance: f64) -> bool {
        self.edges.iter().any(|(a, b)| {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let length = dx * dx + dy * dy;
            let along = if length > 0.0 {
                (((x - a.0) * dx + (y - a.1) * dy) / length).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (x - a.0 - along * dx).hypot(y - a.1 - along * dy) <= distance
        })
    }

    fn add(&mut self, contour: &[Segment], base: Matrix) {
        for_each_edge(contour, base, |points| self.add_edge(points));
    }

    fn add_edge(&mut self, points: &[Point]) {
        match *points {
            [a, b] => self.edges.push((a, b)),
            [a, b, c, d] => {
                let mut from = a;
                for piece in 1..=CURVE_PIECES {
                    let t = f64::from(piece) / f64::from(CURVE_PIECES);
                    let s = 1.0 - t;
                    let parts = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
                    let to = [a, b, c, d]
                        .iter()
                        .zip(parts)
                        .fold((0.0, 0.0), |sum, (point, part)| {
                            (sum.0 + point.0 * part, sum.1 + point.1 * part)
                        });
                    self.edges.push((from, to));
                    from = to;
                }
            }
            _ => {}
        }
    }

    /// The most edges that the fill of `shape` can have.
    pub(crate) fn most_edges(shape: &[Segment]) -> usize {
        shape.len().saturating_mul(CURVE_PIECES as usize)
    }

    pub(crate) fn len(&self) -> usize {
        self.edges.len()
    }

    pub(crate) fn holds(&self, (x, y): Point) -> bool {
        let mut winding = 0i64;
        for (a, b) in &self.edges {
            if (a.1 <= y) != (b.1 <= y) {
                let cross = a.0 + (y - a.1) / (b.1 - a.1) * (b.0 - a.0);
                if cross > x {
                    winding += if a.1 <= y { 1 } else { -1 };
                }
            }
        }
        match self.rule {
            ClipRule::NonZero => winding != 0,
            ClipRule::EvenOdd => winding % 2 != 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Colours
// ---------------------------------------------------------------------------

/// Red, green and blue from 0 to 1. `space` gives the number of colour values
/// of a named space whose values mean the same as those of a device.
pub(crate) fn rgb(colour: &Colour, space: impl Fn() -> Option<usize>) -> Option<[f64; 3]> {
    let (count, values) = match colour {
        Colour::Device { values, .. } => (values.len(), values),
        Colour::Space { values, .. } => (space()?, values),
        Colour::Pattern(_) => return None,
    };
    match (count, values.as_slice()) {
        (1, []) => Some([0.0; 3]),
        (3, []) => Some([0.0; 3]),
        (1, [gray]) => Some([*gray; 3]),
        (3, [red, green, blue]) => Some([*red, *green, *blue]),
        (4, [cyan, magenta, yellow, black]) => {
            Some([cyan, magenta, yellow].map(|ink| (1.0 - ink) * (1.0 - black)))
        }
        _ => None,
    }
}

pub(crate) fn is_black(rgb: Option<[f64; 3]>) -> bool {
    rgb.is_some_and(|rgb| rgb.iter().all(|part| *part <= 0.1))
}

pub(crate) fn is_light(rgb: Option<[f64; 3]>) -> bool {
    rgb.is_some_and(|rgb| rgb.iter().any(|part| *part >= 0.3))
}
