//! Zone 1 — outlines of glyphs, for the font programs that redaction reads and
//! writes itself.

use crate::redact_truetype::Refusal;

/// Most operators, operands and pieces of outline read from one font program.
const MAX_STEPS: usize = 20_000_000;

const TOO_COMPLEX: Refusal = "its program is too complex";

/// Counts the work that one font program causes. Glyphs can call shared parts
/// again and again, so the size of the program does not limit it.
pub(crate) struct Work {
    most: usize,
    left: usize,
}

impl Default for Work {
    fn default() -> Self {
        Self::of(MAX_STEPS)
    }
}

impl Work {
    pub(crate) fn of(steps: usize) -> Self {
        Self {
            most: steps,
            left: steps,
        }
    }

    pub(crate) fn step(&mut self) -> Result<(), Refusal> {
        self.steps(1)
    }

    pub(crate) fn steps(&mut self, count: usize) -> Result<(), Refusal> {
        let left = self.left.checked_sub(count);
        self.left = left.unwrap_or(0);
        left.map(|_| ()).ok_or(TOO_COMPLEX)
    }

    pub(crate) fn is_used_up(&self) -> bool {
        self.left == 0
    }

    pub(crate) fn done(&self) -> usize {
        self.most - self.left
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Segment {
    Move([f64; 2]),
    Line([f64; 2]),
    /// Two control points and the end.
    Curve([[f64; 2]; 3]),
}

/// Takes glyph units to text of size one.
pub(crate) type FontMatrix = [f64; 6];

/// A thousandth, the usual size of a glyph unit.
pub(crate) const USUAL_MATRIX: FontMatrix = [0.001, 0.0, 0.0, 0.001, 0.0, 0.0];

/// The outline of one glyph, in glyph units.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Outline(pub(crate) Vec<Segment>);

impl Outline {
    pub(crate) fn is_blank(&self) -> bool {
        self.0
            .iter()
            .all(|segment| matches!(segment, Segment::Move(_)))
    }

    pub(crate) fn curve_to(&mut self, points: [[f64; 2]; 3]) {
        self.0.push(Segment::Curve(points));
    }

    /// Adds another outline, moved by `dx` and `dy`.
    pub(crate) fn add(&mut self, other: &Self, dx: f64, dy: f64) {
        let moved = |[x, y]: [f64; 2]| [x + dx, y + dy];
        self.0.extend(other.0.iter().map(|segment| match segment {
            Segment::Move(to) => Segment::Move(moved(*to)),
            Segment::Line(to) => Segment::Line(moved(*to)),
            Segment::Curve(points) => Segment::Curve(points.map(moved)),
        }));
    }

    /// The box around all points that are drawn, in thousandths of the text
    /// size.
    pub(crate) fn bounds(&self, matrix: &FontMatrix) -> Option<[f64; 4]> {
        let [a, b, c, d, e, f] = matrix.map(|value| value * 1000.0);
        let mut bounds: Option<[f64; 4]> = None;
        let mut add = |[x, y]: [f64; 2]| {
            let (x, y) = (a * x + c * y + e, b * x + d * y + f);
            bounds = Some(bounds.map_or([x, y, x, y], |all| join(all, [x, y, x, y])));
        };
        let mut at = [0.0; 2];
        for segment in &self.0 {
            match segment {
                Segment::Move(_) => {}
                Segment::Line(to) => [at, *to].into_iter().for_each(&mut add),
                Segment::Curve([first, second, to]) => {
                    [at, *first, *second, *to].into_iter().for_each(&mut add);
                }
            }
            at = match segment {
                Segment::Move(to) | Segment::Line(to) | Segment::Curve([_, _, to]) => *to,
            };
        }
        bounds.filter(|bounds| bounds.iter().all(|value| value.is_finite()))
    }
}

/// The box around two boxes.
pub(crate) fn join(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// Draws an outline by steps from the point it is at.
#[derive(Default)]
pub(crate) struct Pen {
    pub(crate) at: [f64; 2],
    pub(crate) outline: Outline,
}

impl Pen {
    pub(crate) fn skip(&mut self, dx: f64, dy: f64) -> [f64; 2] {
        self.at = [self.at[0] + dx, self.at[1] + dy];
        self.at
    }

    pub(crate) fn move_by(&mut self, dx: f64, dy: f64) {
        let to = self.skip(dx, dy);
        self.outline.0.push(Segment::Move(to));
    }

    pub(crate) fn line_by(&mut self, dx: f64, dy: f64) {
        let to = self.skip(dx, dy);
        self.outline.0.push(Segment::Line(to));
    }

    /// Every step starts where the one before it ended.
    pub(crate) fn curve_by(&mut self, steps: [f64; 6]) {
        let [x1, y1, x2, y2, x3, y3] = steps;
        let points = [(x1, y1), (x2, y2), (x3, y3)].map(|(dx, dy)| self.skip(dx, dy));
        self.outline.curve_to(points);
    }

    /// Lines and curves need a start.
    pub(crate) fn has_started(&self) -> bool {
        !self.outline.0.is_empty()
    }
}
