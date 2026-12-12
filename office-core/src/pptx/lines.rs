//! Shape outlines: dash patterns, caps, joins, compound lines and line ends
//! (`a:headEnd`, `a:tailEnd`), painted with the layout primitives.
//!
//! Every function works in shape coordinates (points from the shape's
//! top-left corner) and positions its items at the shape origin, so the
//! shape's rotation and flips apply to the outline and its line ends alike.

use crate::layout::{
    FillRule, GraphicsStyle, Item, PathCommand, PathPaint, Positioned, Stroke, StrokeCap,
    StrokeJoin,
};
use crate::oxml::Rgba;
use crate::oxml::pml::{CompoundLine, LineCap, LineEnd, LineJoin, LineSpec};

/// The thinnest line drawn, in points.
const MIN_LINE_PT: f64 = 0.25;
/// Line ends never shrink below the size they have on a line this wide.
const MIN_END_BASE_PT: f64 = 2.0;
/// Straight segments each cubic segment is split into when a compound line's
/// off-center gap is traced.
const FLATTEN_STEPS: usize = 16;
/// A miter at a sharp corner of an offset gap stops at this many offsets.
const MAX_OFFSET_MITER: f64 = 4.0;

/// The stroke for `line` in `color`. Dash lengths are multiples of the line
/// width in DrawingML, so they scale with it.
pub(crate) fn line_stroke(line: &LineSpec, color: Rgba) -> Stroke {
    let width_pt = line.width_pt.max(MIN_LINE_PT);
    let dash = line
        .dash
        .as_ref()
        .filter(|pattern| {
            pattern.iter().all(|len| len.is_finite() && *len >= 0.0)
                && pattern.iter().any(|len| *len > 0.0)
        })
        .map(|pattern| pattern.iter().map(|len| len * width_pt).collect());
    Stroke {
        width_pt,
        color,
        dash,
    }
}

/// The cap, join and miter limit `line` sets; all `None` when it keeps the
/// defaults (flat caps, the PDF miter join).
pub(crate) fn line_graphics_style(line: &LineSpec) -> GraphicsStyle {
    GraphicsStyle {
        line_cap: match line.cap {
            LineCap::Flat => None,
            LineCap::Round => Some(StrokeCap::Round),
            LineCap::Square => Some(StrokeCap::Square),
        },
        line_join: line.join.map(|join| match join {
            LineJoin::Round => StrokeJoin::Round,
            LineJoin::Bevel => StrokeJoin::Bevel,
            LineJoin::Miter(_) => StrokeJoin::Miter,
        }),
        miter_limit: match line.join {
            Some(LineJoin::Miter(Some(limit))) => Some(limit.max(1.0)),
            _ => None,
        },
        soft_mask: None,
        transform: None,
    }
}

/// Whether painting `line` needs more than a plain stroke: a cap, join or
/// miter limit, or a compound line.
pub(crate) fn needs_group(line: &LineSpec) -> bool {
    let style = line_graphics_style(line);
    style.line_cap.is_some()
        || style.line_join.is_some()
        || style.miter_limit.is_some()
        || line.compound != CompoundLine::Single
}

/// Which line ends a stroked subpath carries.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Ends {
    /// Draw `a:headEnd` at the subpath's first point.
    pub head: bool,
    /// Draw `a:tailEnd` at the subpath's last point.
    pub tail: bool,
}

/// Strokes `subpaths` (each starting with a `MoveTo`) with `line` in `color`,
/// at shape origin `(x, y)`, and draws the requested line ends.
pub(crate) fn stroke_subpaths(
    subpaths: &[(Vec<PathCommand>, Ends)],
    line: &LineSpec,
    color: Rgba,
    x: f64,
    y: f64,
    out: &mut Vec<Positioned>,
) {
    let stroke = line_stroke(line, color);
    let mut commands = Vec::new();
    let mut end_items = Vec::new();
    for (subpath, ends) in subpaths {
        let mut subpath = subpath.clone();
        if ends.head
            && let Some(end) = &line.head
        {
            end_items.extend(line_end(&mut subpath, Side::Head, end, &stroke));
        }
        if ends.tail
            && let Some(end) = &line.tail
        {
            end_items.extend(line_end(&mut subpath, Side::Tail, end, &stroke));
        }
        commands.extend(subpath);
    }
    if !commands.is_empty() {
        let path = |commands: Vec<PathCommand>, stroke: Stroke| Positioned {
            x_pt: 0.0,
            y_pt: 0.0,
            item: Item::Path {
                commands,
                paint: PathPaint {
                    fill: None,
                    stroke: Some(stroke),
                    fill_rule: FillRule::NonZero,
                },
            },
        };
        let mut style = line_graphics_style(line);
        if line.compound != CompoundLine::Single {
            style.soft_mask = Some(compound_mask(&commands, line.compound, stroke.width_pt));
        }
        let plain = style.line_cap.is_none()
            && style.line_join.is_none()
            && style.miter_limit.is_none()
            && style.soft_mask.is_none();
        let stroked = path(commands, stroke.clone());
        if plain {
            out.push(Positioned {
                x_pt: x,
                y_pt: y,
                item: stroked.item,
            });
        } else {
            out.push(Positioned {
                x_pt: x,
                y_pt: y,
                item: Item::Styled {
                    style,
                    items: vec![stroked],
                },
            });
        }
    }
    for item in end_items {
        out.push(Positioned {
            x_pt: x + item.x_pt,
            y_pt: y + item.y_pt,
            item: item.item,
        });
    }
}

/// Splits contour commands into subpaths, each starting with its `MoveTo`.
pub(crate) fn split_subpaths(commands: &[PathCommand]) -> Vec<Vec<PathCommand>> {
    let mut subpaths: Vec<Vec<PathCommand>> = Vec::new();
    for command in commands {
        match command {
            PathCommand::MoveTo { .. } => subpaths.push(vec![*command]),
            _ => match subpaths.last_mut() {
                Some(current) => current.push(*command),
                None => subpaths.push(vec![*command]),
            },
        }
    }
    subpaths
}

/// Whether a subpath is closed (its last command is `Close`).
pub(crate) fn is_closed(subpath: &[PathCommand]) -> bool {
    matches!(subpath.last(), Some(PathCommand::Close))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Head,
    Tail,
}

type Vec2 = (f64, f64);

fn sub(a: Vec2, b: Vec2) -> Vec2 {
    (a.0 - b.0, a.1 - b.1)
}

fn length(v: Vec2) -> f64 {
    v.0.hypot(v.1)
}

fn end_point(command: &PathCommand) -> Option<Vec2> {
    match *command {
        PathCommand::MoveTo { x, y } | PathCommand::LineTo { x, y } => Some((x, y)),
        PathCommand::CubicTo { x, y, .. } => Some((x, y)),
        PathCommand::Close => None,
    }
}

/// The tip of a subpath end and the unit direction pointing out of the line
/// there, with the index of the command whose end point is the tip.
fn end_geometry(subpath: &[PathCommand], side: Side) -> Option<(Vec2, Vec2, usize)> {
    const EPSILON: f64 = 1e-9;
    let toward = |tip: Vec2, candidates: &[Vec2]| {
        candidates.iter().find_map(|point| {
            let out = sub(tip, *point);
            let len = length(out);
            (len > EPSILON).then_some((out.0 / len, out.1 / len))
        })
    };
    match side {
        Side::Head => {
            let tip = end_point(subpath.first()?)?;
            let next = subpath.get(1)?;
            let candidates: Vec<Vec2> = match *next {
                PathCommand::LineTo { x, y } => vec![(x, y)],
                PathCommand::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => vec![(x1, y1), (x2, y2), (x, y)],
                _ => return None,
            };
            Some((tip, toward(tip, &candidates)?, 0))
        }
        Side::Tail => {
            let last = subpath.len().checked_sub(1)?;
            if last == 0 {
                return None;
            }
            let tip = end_point(&subpath[last])?;
            let previous = end_point(&subpath[last - 1])?;
            let candidates: Vec<Vec2> = match subpath[last] {
                PathCommand::LineTo { .. } => vec![previous],
                PathCommand::CubicTo { x1, y1, x2, y2, .. } => {
                    vec![(x2, y2), (x1, y1), previous]
                }
                _ => return None,
            };
            Some((tip, toward(tip, &candidates)?, last))
        }
    }
}

/// Moves a subpath end back along the line by `distance`, keeping the end's
/// direction.
fn shorten(subpath: &mut [PathCommand], side: Side, index: usize, out: Vec2, distance: f64) {
    if distance <= 0.0 {
        return;
    }
    let shift = (-out.0 * distance, -out.1 * distance);
    match side {
        Side::Head => {
            // Keep a straight first segment from turning around.
            if let Some(PathCommand::LineTo { x, y }) = subpath.get(1).copied()
                && let Some(start) = end_point(&subpath[0])
                && length(sub((x, y), start)) <= distance
            {
                return;
            }
            if let PathCommand::MoveTo { x, y } = &mut subpath[0] {
                *x += shift.0;
                *y += shift.1;
            }
            if let Some(PathCommand::CubicTo { x1, y1, .. }) = subpath.get_mut(1) {
                *x1 += shift.0;
                *y1 += shift.1;
            }
        }
        Side::Tail => {
            if let PathCommand::LineTo { x, y } = subpath[index]
                && let Some(previous) = end_point(&subpath[index - 1])
                && length(sub((x, y), previous)) <= distance
            {
                return;
            }
            match &mut subpath[index] {
                PathCommand::LineTo { x, y } => {
                    *x += shift.0;
                    *y += shift.1;
                }
                PathCommand::CubicTo { x2, y2, x, y, .. } => {
                    *x2 += shift.0;
                    *y2 += shift.1;
                    *x += shift.0;
                    *y += shift.1;
                }
                _ => {}
            }
        }
    }
}

fn end_factor(size: &str) -> f64 {
    match size {
        "sm" => 2.0,
        "lg" => 5.0,
        _ => 3.0,
    }
}

/// Draws one line end at a subpath end and shortens the subpath so its
/// stroke stops inside the end. Items are in shape coordinates.
fn line_end(
    subpath: &mut [PathCommand],
    side: Side,
    end: &LineEnd,
    stroke: &Stroke,
) -> Option<Positioned> {
    let (tip, out, index) = end_geometry(subpath, side)?;
    let base = stroke.width_pt.max(MIN_END_BASE_PT);
    let width = end_factor(&end.width) * base;
    let len = end_factor(&end.length) * base;
    let normal = (-out.1, out.0);
    let at = |along: f64, across: f64| {
        (
            tip.0 + out.0 * along + normal.0 * across,
            tip.1 + out.1 * along + normal.1 * across,
        )
    };
    let filled = |points: Vec<Vec2>| {
        let mut commands = Vec::with_capacity(points.len() + 1);
        for (i, (x, y)) in points.into_iter().enumerate() {
            commands.push(if i == 0 {
                PathCommand::MoveTo { x, y }
            } else {
                PathCommand::LineTo { x, y }
            });
        }
        commands.push(PathCommand::Close);
        Item::Path {
            commands,
            paint: PathPaint {
                fill: Some(stroke.color),
                stroke: None,
                fill_rule: FillRule::NonZero,
            },
        }
    };
    let (item, cut) = match end.kind.as_str() {
        "triangle" => (
            filled(vec![tip, at(-len, width / 2.0), at(-len, -width / 2.0)]),
            len - (0.25 * len).min(stroke.width_pt),
        ),
        "stealth" => (
            filled(vec![
                tip,
                at(-len, width / 2.0),
                at(-len / 2.0, 0.0),
                at(-len, -width / 2.0),
            ]),
            len / 2.0,
        ),
        "diamond" => (
            filled(vec![
                at(len / 2.0, 0.0),
                at(0.0, width / 2.0),
                at(-len / 2.0, 0.0),
                at(0.0, -width / 2.0),
            ]),
            0.0,
        ),
        "oval" => (oval(tip, out, len / 2.0, width / 2.0, stroke.color), 0.0),
        "arrow" => {
            let (a, b) = (at(-len, width / 2.0), at(-len, -width / 2.0));
            (
                Item::Path {
                    commands: vec![
                        PathCommand::MoveTo { x: a.0, y: a.1 },
                        PathCommand::LineTo { x: tip.0, y: tip.1 },
                        PathCommand::LineTo { x: b.0, y: b.1 },
                    ],
                    paint: PathPaint {
                        fill: None,
                        stroke: Some(Stroke {
                            width_pt: stroke.width_pt,
                            color: stroke.color,
                            dash: None,
                        }),
                        fill_rule: FillRule::NonZero,
                    },
                },
                0.0,
            )
        }
        _ => return None,
    };
    shorten(subpath, side, index, out, cut);
    Some(Positioned {
        x_pt: 0.0,
        y_pt: 0.0,
        item,
    })
}

/// A filled ellipse centered on `center` with semi-axes `along` (in direction
/// `out`) and `across`.
fn oval(center: Vec2, out: Vec2, along: f64, across: f64, color: Rgba) -> Item {
    const K: f64 = 0.552_284_749_830_793_4;
    let normal = (-out.1, out.0);
    let at = |a: f64, c: f64| {
        (
            center.0 + out.0 * a + normal.0 * c,
            center.1 + out.1 * a + normal.1 * c,
        )
    };
    let quarter = |from: (f64, f64), to: (f64, f64)| {
        // Each quarter runs from one axis end to the next.
        let c1 = at(from.0 + K * to.0, from.1 + K * to.1);
        let c2 = at(to.0 + K * from.0, to.1 + K * from.1);
        let end = at(to.0, to.1);
        PathCommand::CubicTo {
            x1: c1.0,
            y1: c1.1,
            x2: c2.0,
            y2: c2.1,
            x: end.0,
            y: end.1,
        }
    };
    let axes = [(along, 0.0), (0.0, across), (-along, 0.0), (0.0, -across)];
    let start = at(along, 0.0);
    let mut commands = vec![PathCommand::MoveTo {
        x: start.0,
        y: start.1,
    }];
    for i in 0..4 {
        commands.push(quarter(axes[i], axes[(i + 1) % 4]));
    }
    commands.push(PathCommand::Close);
    Item::Path {
        commands,
        paint: PathPaint {
            fill: Some(color),
            stroke: None,
            fill_rule: FillRule::NonZero,
        },
    }
}

const WHITE: Rgba = Rgba {
    r: 255,
    g: 255,
    b: 255,
    a: 1.0,
};
const BLACK: Rgba = Rgba {
    r: 0,
    g: 0,
    b: 0,
    a: 1.0,
};

/// The soft mask that cuts a compound line's gaps out of its full-width
/// stroke: white where the lines are, black in the gaps. Widths follow
/// ECMA-376's line and gap ratios (`dbl` 1:1:1, `thickThin` 2:1:1,
/// `thinThick` 1:1:2, `tri` 1:1:1:1:1). For the two uneven types the first
/// listed line lies on the left of the direction of travel, which is the
/// outside of a clockwise shape.
fn compound_mask(commands: &[PathCommand], compound: CompoundLine, width: f64) -> Vec<Positioned> {
    let band = |commands: Vec<PathCommand>, width: f64, color: Rgba| Positioned {
        x_pt: 0.0,
        y_pt: 0.0,
        item: Item::Path {
            commands,
            paint: PathPaint {
                fill: None,
                stroke: Some(Stroke {
                    width_pt: width,
                    color,
                    dash: None,
                }),
                fill_rule: FillRule::NonZero,
            },
        },
    };
    let mut mask = vec![band(commands.to_vec(), width, WHITE)];
    match compound {
        CompoundLine::Single => {}
        CompoundLine::Double => mask.push(band(commands.to_vec(), width / 3.0, BLACK)),
        CompoundLine::Triple => {
            mask.push(band(commands.to_vec(), width * 3.0 / 5.0, BLACK));
            mask.push(band(commands.to_vec(), width / 5.0, WHITE));
        }
        CompoundLine::ThickThin => {
            // Thick [-w/2, 0], gap [0, w/4], thin [w/4, w/2] across the line.
            mask.push(band(
                offset_commands(commands, width / 8.0),
                width / 4.0,
                BLACK,
            ));
        }
        CompoundLine::ThinThick => {
            // Thin [-w/2, -w/4], gap [-w/4, 0], thick [0, w/2].
            mask.push(band(
                offset_commands(commands, -width / 8.0),
                width / 4.0,
                BLACK,
            ));
        }
    }
    mask
}

/// Traces `commands` at a constant distance to the right of the direction of
/// travel (negative: to the left), as straight segments.
fn offset_commands(commands: &[PathCommand], distance: f64) -> Vec<PathCommand> {
    let mut out = Vec::new();
    for subpath in split_subpaths(commands) {
        let closed = is_closed(&subpath);
        let points = flatten(&subpath, closed);
        let shifted = offset_polyline(&points, closed, distance);
        for (i, (x, y)) in shifted.into_iter().enumerate() {
            out.push(if i == 0 {
                PathCommand::MoveTo { x, y }
            } else {
                PathCommand::LineTo { x, y }
            });
        }
        if closed && !out.is_empty() {
            out.push(PathCommand::Close);
        }
    }
    out
}

/// The points of one subpath, curves split into straight segments, without
/// repeated points (and without repeating the start of a closed subpath).
fn flatten(subpath: &[PathCommand], closed: bool) -> Vec<Vec2> {
    let mut points: Vec<Vec2> = Vec::new();
    let mut push = |point: Vec2| {
        if points
            .last()
            .is_none_or(|last| length(sub(point, *last)) > 1e-6)
        {
            points.push(point);
        }
    };
    let mut current = (0.0, 0.0);
    for command in subpath {
        match *command {
            PathCommand::MoveTo { x, y } | PathCommand::LineTo { x, y } => {
                current = (x, y);
                push(current);
            }
            PathCommand::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let p0 = current;
                for step in 1..=FLATTEN_STEPS {
                    let t = step as f64 / FLATTEN_STEPS as f64;
                    let mt = 1.0 - t;
                    let a = mt * mt * mt;
                    let b = 3.0 * mt * mt * t;
                    let c = 3.0 * mt * t * t;
                    let d = t * t * t;
                    push((
                        a * p0.0 + b * x1 + c * x2 + d * x,
                        a * p0.1 + b * y1 + c * y2 + d * y,
                    ));
                }
                current = (x, y);
            }
            PathCommand::Close => {}
        }
    }
    if closed
        && points.len() > 1
        && let (Some(first), Some(last)) = (points.first().copied(), points.last().copied())
        && length(sub(first, last)) <= 1e-6
    {
        points.pop();
    }
    points
}

/// Offsets a polyline to the right of travel (y-down coordinates) by
/// `distance`, mitering corners up to [`MAX_OFFSET_MITER`] offsets.
fn offset_polyline(points: &[Vec2], closed: bool, distance: f64) -> Vec<Vec2> {
    let n = points.len();
    if n < 2 {
        return points.to_vec();
    }
    let right = |a: Vec2, b: Vec2| {
        let d = sub(b, a);
        let len = length(d);
        if len <= 0.0 {
            (0.0, 0.0)
        } else {
            (-d.1 / len, d.0 / len)
        }
    };
    let segment = |i: usize| right(points[i], points[(i + 1) % n]);
    let mut out = Vec::with_capacity(n);
    for (i, point) in points.iter().enumerate() {
        let before = if i > 0 {
            Some(segment(i - 1))
        } else if closed {
            Some(segment(n - 1))
        } else {
            None
        };
        let after = if i + 1 < n || closed {
            Some(segment(i))
        } else {
            None
        };
        let normal = match (before, after) {
            (Some(a), Some(b)) => {
                let sum = (a.0 + b.0, a.1 + b.1);
                let len = length(sum);
                if len < 1e-9 {
                    b
                } else {
                    let unit = (sum.0 / len, sum.1 / len);
                    let cos = unit.0 * b.0 + unit.1 * b.1;
                    let scale = if cos > 1.0 / MAX_OFFSET_MITER {
                        1.0 / cos
                    } else {
                        MAX_OFFSET_MITER
                    };
                    (unit.0 * scale, unit.1 * scale)
                }
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => (0.0, 0.0),
        };
        out.push((point.0 + normal.0 * distance, point.1 + normal.1 * distance));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(width_pt: f64) -> LineSpec {
        LineSpec {
            color: crate::oxml::pml::ColorSpec {
                base: crate::oxml::theme::ColorRef::Srgb(crate::oxml::Rgb::new(0, 0, 0)),
                transforms: Vec::new(),
            },
            width_pt,
            head_end: None,
            tail_end: None,
            head: None,
            tail: None,
            dash: None,
            cap: LineCap::Flat,
            join: None,
            compound: CompoundLine::Single,
        }
    }

    #[test]
    fn dash_lengths_scale_with_the_line_width() {
        let mut spec = line(2.0);
        spec.dash = Some(vec![4.0, 3.0]);
        let stroke = line_stroke(&spec, BLACK);
        assert_eq!(stroke.dash, Some(vec![8.0, 6.0]));
        spec.dash = Some(vec![0.0, 0.0]);
        assert_eq!(line_stroke(&spec, BLACK).dash, None);
    }

    #[test]
    fn offset_runs_to_the_right_of_travel() {
        let points = [(0.0, 0.0), (10.0, 0.0)];
        let shifted = offset_polyline(&points, false, 1.0);
        assert_eq!(shifted, vec![(0.0, 1.0), (10.0, 1.0)]);
        // A clockwise square's right side is its inside.
        let square = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        let inset = offset_polyline(&square, true, 1.0);
        assert!((inset[0].0 - 1.0).abs() < 1e-9 && (inset[0].1 - 1.0).abs() < 1e-9);
        assert!((inset[2].0 - 9.0).abs() < 1e-9 && (inset[2].1 - 9.0).abs() < 1e-9);
    }

    #[test]
    fn triangle_end_shortens_the_line() {
        let mut spec = line(1.0);
        spec.tail = Some(LineEnd {
            kind: "triangle".to_string(),
            width: "med".to_string(),
            length: "med".to_string(),
        });
        let subpath = vec![
            PathCommand::MoveTo { x: 0.0, y: 0.0 },
            PathCommand::LineTo { x: 100.0, y: 0.0 },
        ];
        let mut out = Vec::new();
        stroke_subpaths(
            &[(
                subpath,
                Ends {
                    head: false,
                    tail: true,
                },
            )],
            &spec,
            BLACK,
            0.0,
            0.0,
            &mut out,
        );
        assert_eq!(out.len(), 2);
        let Item::Path { commands, .. } = &out[0].item else {
            panic!("stroke first");
        };
        // 3 × the 2 pt minimum, less a 1 pt overlap.
        assert_eq!(commands[1], PathCommand::LineTo { x: 95.0, y: 0.0 });
        let Item::Path { commands, paint } = &out[1].item else {
            panic!("triangle second");
        };
        assert!(paint.fill.is_some());
        assert_eq!(commands[0], PathCommand::MoveTo { x: 100.0, y: 0.0 });
    }
}
