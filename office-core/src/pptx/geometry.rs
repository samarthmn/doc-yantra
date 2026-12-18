//! DrawingML shape geometry, guide formulas, and fill-color helpers.
//!
//! Preset shapes come from the ECMA-376 table in [`super::presets`]; custom
//! geometry (`a:custGeom`) runs through the same evaluator. Guides are
//! evaluated in EMU, the unit the table's formulas are written in, and the
//! results are converted to points.

use super::presets::{self, PathFill, PresetDef, TextRect};
use crate::layout::PathCommand;
use crate::oxml::Rgba;
use crate::oxml::pml::{
    ColorSpec, CustomGeometry, Fill, GeometryCommand, GeometryGuide, GeometryPoint, PresetGeometry,
    ShapeProps, Xfrm,
};
use crate::oxml::theme::{Theme, resolve_color};
use crate::{OfficeError, Result, UnsupportedCode};
use std::collections::HashMap;

const EMU_PER_PT: f64 = 12_700.0;
/// Upper bound on Bézier segments per `arcTo` (four full turns).
const MAX_ARC_SEGMENTS: usize = 16;

/// One point in page-relative shape coordinates.
#[derive(Debug, Clone, Copy)]
pub struct Point {
    /// X coordinate in points.
    pub x: f64,
    /// Y coordinate in points.
    pub y: f64,
}

/// One vector contour (subpath) with native cubic segments and representative points.
#[derive(Debug, Clone)]
pub struct Contour {
    /// Native path commands, starting with a `MoveTo`.
    pub commands: Vec<PathCommand>,
    /// Ordered endpoints/control points used for bounds and arrow directions.
    pub points: Vec<Point>,
    /// Whether last point connects to first.
    pub closed: bool,
}

/// One evaluated path of a shape: its subpaths and how it is painted.
#[derive(Debug, Clone)]
pub struct OutlinePath {
    /// Fill mode of this path.
    pub fill: PathFill,
    /// Whether this path is stroked with the shape's line.
    pub stroke: bool,
    /// Subpaths, filled together (nonzero winding).
    pub contours: Vec<Contour>,
}

/// A rectangle in shape coordinates (points from the shape's top-left corner).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextBox {
    /// Left edge.
    pub x_pt: f64,
    /// Top edge.
    pub y_pt: f64,
    /// Width.
    pub w_pt: f64,
    /// Height.
    pub h_pt: f64,
}

/// An evaluated shape: its paths in drawing order and its text rectangle.
#[derive(Debug, Clone)]
pub struct ShapeOutline {
    /// Paths in drawing order; each is filled, then stroked.
    pub paths: Vec<OutlinePath>,
    /// Where the shape's text goes, before the text body's insets.
    pub text_rect: TextBox,
}

impl ShapeOutline {
    /// Every subpath of every path, in drawing order.
    pub fn contours(&self) -> impl Iterator<Item = &Contour> {
        self.paths.iter().flat_map(|path| path.contours.iter())
    }
}

/// Resolves a [`ColorSpec`] against theme.
pub fn resolve_colorspec(theme: &Theme, spec: &ColorSpec) -> Rgba {
    resolve_color(spec.base.clone(), &spec.transforms, theme)
}

/// Returns representative solid color for fills that have one.
pub fn solid_fill_color(theme: &Theme, fill: &Fill) -> Option<Rgba> {
    match fill {
        Fill::Solid(c) => Some(resolve_colorspec(theme, c)),
        Fill::LinearGradient { stops, .. } => {
            stops.first().map(|(_, c)| resolve_colorspec(theme, c))
        }
        Fill::Pattern { background, .. } => Some(resolve_colorspec(theme, background)),
        Fill::None | Fill::Picture(_) | Fill::Unsupported(_) => None,
    }
}

/// Applies a path's fill mode to a fill color. Darkening scales the color
/// toward black and lightening mixes it toward white (60 % / 80 % of the
/// color for `darken` / `darkenLess`, 40 % / 20 % white for `lighten` /
/// `lightenLess`).
pub fn shade_color(color: Rgba, fill: PathFill) -> Rgba {
    let toward = |channel: u8, target: f64, amount: f64| {
        (channel as f64 + (target - channel as f64) * amount)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    let (target, amount) = match fill {
        PathFill::Norm | PathFill::None => return color,
        PathFill::Darken => (0.0, 0.4),
        PathFill::DarkenLess => (0.0, 0.2),
        PathFill::Lighten => (255.0, 0.4),
        PathFill::LightenLess => (255.0, 0.2),
    };
    Rgba {
        r: toward(color.r, target, amount),
        g: toward(color.g, target, amount),
        b: toward(color.b, target, amount),
        a: color.a,
    }
}

/// Evaluates shape geometry. Absence means default rectangle.
pub fn evaluate_shape(props: &ShapeProps, xfrm: Xfrm) -> Result<ShapeOutline> {
    let (w, h) = (xfrm.w_pt, xfrm.h_pt);
    if let Some(custom) = &props.custom_geom {
        return evaluate_custom(custom, w, h);
    }
    match &props.preset {
        Some(preset) => evaluate_preset(preset, w, h),
        None => Ok(rectangle(w, h)),
    }
}

/// Reports whether `name` is a preset this engine draws (every ECMA-376 preset).
pub fn supports_preset(name: &str) -> bool {
    presets::preset(name).is_some()
}

/// The frame a picture is clipped to: its preset geometry, when that is not
/// a plain rectangle. (A picture's custom geometry is not read.)
pub(crate) fn picture_frame(props: &ShapeProps, xfrm: Xfrm) -> Result<Option<ShapeOutline>> {
    let Some(preset) = props.preset.as_ref().filter(|preset| preset.name != "rect") else {
        return Ok(None);
    };
    let frame = ShapeProps {
        preset: Some(preset.clone()),
        ..ShapeProps::default()
    };
    evaluate_shape(&frame, xfrm)
        .map(Some)
        .map_err(|error| match error {
            OfficeError::Unsupported { code, detail } => {
                OfficeError::unsupported(code, format!("picture frame {detail}"))
            }
            other => other,
        })
}

/// A picture fill cannot be darkened or lightened, so a shape that would
/// need it refuses; this names the shape's geometry when that is the case.
pub(crate) fn shaded_picture_fill(props: &ShapeProps, outline: &ShapeOutline) -> Option<String> {
    let picture = matches!(props.fill, Some(Fill::Picture(_)));
    let shaded = outline
        .paths
        .iter()
        .any(|path| !matches!(path.fill, PathFill::Norm | PathFill::None));
    (picture && shaded).then(|| {
        let geometry = match (&props.custom_geom, &props.preset) {
            (Some(_), _) => "custGeom".to_string(),
            (None, Some(preset)) => format!("preset:{}", preset.name),
            (None, None) => "rect".to_string(),
        };
        format!("{geometry}: picture fill on a darkened or lightened path")
    })
}

/// The presets Excel drawings accept (the pre-DK-20 set; Excel drawn shapes
/// keep their own, narrower envelope and ignore adjust values).
pub(crate) fn supports_legacy_preset(name: &str) -> bool {
    let legacy = matches!(
        name,
        "rect"
            | "roundRect"
            | "ellipse"
            | "triangle"
            | "rtTriangle"
            | "diamond"
            | "parallelogram"
            | "trapezoid"
            | "pentagon"
            | "hexagon"
            | "octagon"
            | "rightArrow"
            | "leftArrow"
            | "upArrow"
            | "downArrow"
            | "leftRightArrow"
            | "chevron"
            | "plus"
            | "star4"
            | "star5"
            | "pie"
            | "arc"
            | "chord"
            | "line"
            | "straightConnector1"
            | "bentConnector2"
            | "bentConnector3"
            | "bentConnector4"
            | "bentConnector5"
    ) || name.contains("callout")
        || name.contains("Callout");
    legacy && supports_preset(name)
}

fn rectangle(w: f64, h: f64) -> ShapeOutline {
    let commands = vec![
        PathCommand::MoveTo { x: 0.0, y: 0.0 },
        PathCommand::LineTo { x: w, y: 0.0 },
        PathCommand::LineTo { x: w, y: h },
        PathCommand::LineTo { x: 0.0, y: h },
        PathCommand::Close,
    ];
    let points = vec![
        Point { x: 0.0, y: 0.0 },
        Point { x: w, y: 0.0 },
        Point { x: w, y: h },
        Point { x: 0.0, y: h },
    ];
    ShapeOutline {
        paths: vec![OutlinePath {
            fill: PathFill::Norm,
            stroke: true,
            contours: vec![Contour {
                commands,
                points,
                closed: true,
            }],
        }],
        text_rect: TextBox {
            x_pt: 0.0,
            y_pt: 0.0,
            w_pt: w,
            h_pt: h,
        },
    }
}

fn evaluate_preset(preset: &PresetGeometry, w: f64, h: f64) -> Result<ShapeOutline> {
    let name = preset.name.as_str();
    let def = presets::preset(name).ok_or_else(|| {
        OfficeError::unsupported(UnsupportedCode::ShapeGeometry, format!("preset:{name}"))
    })?;
    evaluate_def(def, &preset.adjustments, w, h).map_err(|detail| {
        OfficeError::unsupported(
            UnsupportedCode::ShapeGeometry,
            format!("preset:{name}: {detail}"),
        )
    })
}

fn evaluate_def(
    def: &PresetDef,
    adjustments: &[GeometryGuide],
    w: f64,
    h: f64,
) -> std::result::Result<ShapeOutline, String> {
    let (w_emu, h_emu) = (w * EMU_PER_PT, h * EMU_PER_PT);
    let mut env = builtin_env(w_emu, h_emu);
    evaluate_guides(&def.av, &mut env)?;
    // The shape's own adjust values replace the defaults they name.
    evaluate_guides(adjustments, &mut env)?;
    evaluate_guides(&def.gd, &mut env)?;
    let mut paths = Vec::with_capacity(def.paths.len());
    for path in &def.paths {
        paths.push(evaluate_path(
            PathSource {
                w: path.w.map(|value| value as f64),
                h: path.h.map(|value| value as f64),
                fill: path.fill,
                stroke: path.stroke,
                commands: &path.commands,
            },
            &env,
            w_emu,
            h_emu,
        )?);
    }
    // Filled paths are painted first, then line-only (`fill="none"`) ones,
    // each group in the table's order, so a preset's lines are never hidden
    // under its own fill. Only chartPlus, chartStar and chartX list a
    // line-only path before a filled one; LibreOffice draws them this way.
    let (mut paths, lines): (Vec<_>, Vec<_>) = paths
        .into_iter()
        .partition(|path| path.fill != PathFill::None);
    paths.extend(lines);
    let text_rect = text_box(def.rect.as_ref(), &env, w, h)?;
    Ok(ShapeOutline { paths, text_rect })
}

fn evaluate_custom(custom: &CustomGeometry, w: f64, h: f64) -> Result<ShapeOutline> {
    let fail = |detail: String| OfficeError::unsupported(UnsupportedCode::ShapeGeometry, detail);
    let (w_emu, h_emu) = (w * EMU_PER_PT, h * EMU_PER_PT);
    let mut env = builtin_env(w_emu, h_emu);
    evaluate_guides(&custom.guides, &mut env)
        .map_err(|detail| fail(format!("custGeom: {detail}")))?;
    let mut paths = Vec::new();
    for path in &custom.paths {
        if let Some(detail) = path.unsupported.first() {
            return Err(fail(detail.clone()));
        }
        let fill = PathFill::parse(path.fill.as_deref()).ok_or_else(|| {
            fail(format!(
                "custGeom path fill {}",
                path.fill.as_deref().unwrap_or("")
            ))
        })?;
        let evaluated = evaluate_path(
            PathSource {
                w: path.width,
                h: path.height,
                fill,
                stroke: path.stroke.unwrap_or(true),
                commands: &path.commands,
            },
            &env,
            w_emu,
            h_emu,
        )
        .map_err(|detail| fail(format!("custGeom: {detail}")))?;
        if !evaluated.contours.is_empty() {
            paths.push(evaluated);
        }
    }
    if paths.is_empty() {
        return Err(fail("custGeom:pathLst empty".to_string()));
    }
    let text_rect = text_box(custom.rect.as_ref(), &env, w, h)
        .map_err(|detail| fail(format!("custGeom: {detail}")))?;
    Ok(ShapeOutline { paths, text_rect })
}

fn text_box(
    rect: Option<&TextRect>,
    env: &HashMap<String, f64>,
    w: f64,
    h: f64,
) -> std::result::Result<TextBox, String> {
    let Some(rect) = rect else {
        return Ok(TextBox {
            x_pt: 0.0,
            y_pt: 0.0,
            w_pt: w,
            h_pt: h,
        });
    };
    let side = |token: &str| eval_token(token, env).map(|value| value / EMU_PER_PT);
    let (l, t, r, b) = (
        side(&rect.l)?,
        side(&rect.t)?,
        side(&rect.r)?,
        side(&rect.b)?,
    );
    if ![l, t, r, b].iter().all(|value| value.is_finite()) {
        return Err("text rectangle is not finite".to_string());
    }
    Ok(TextBox {
        x_pt: l.min(r),
        y_pt: t.min(b),
        w_pt: (r - l).abs(),
        h_pt: (b - t).abs(),
    })
}

struct PathSource<'a> {
    w: Option<f64>,
    h: Option<f64>,
    fill: PathFill,
    stroke: bool,
    commands: &'a [GeometryCommand],
}

/// Builds one path's subpaths. Coordinates are in the path's own space (its
/// `w`/`h`, or the shape's EMU box when absent), so arcs are traced there and
/// every point is then scaled to the shape and converted to points.
fn evaluate_path(
    source: PathSource,
    env: &HashMap<String, f64>,
    w_emu: f64,
    h_emu: f64,
) -> std::result::Result<OutlinePath, String> {
    let sx = match source.w {
        Some(path_w) if path_w > 0.0 => w_emu / path_w,
        _ => 1.0,
    } / EMU_PER_PT;
    let sy = match source.h {
        Some(path_h) if path_h > 0.0 => h_emu / path_h,
        _ => 1.0,
    } / EMU_PER_PT;
    let to_pt = |x: f64, y: f64| Point {
        x: x * sx,
        y: y * sy,
    };
    let point = |p: &GeometryPoint| -> std::result::Result<(f64, f64), String> {
        Ok((eval_token(&p.x, env)?, eval_token(&p.y, env)?))
    };

    let mut builder = ContourBuilder::default();
    // Current point and subpath start, in path space.
    let mut current = (0.0_f64, 0.0_f64);
    let mut start = current;
    for command in source.commands {
        match command {
            GeometryCommand::Move(p) => {
                current = point(p)?;
                start = current;
                builder.move_to(to_pt(current.0, current.1));
            }
            GeometryCommand::Line(p) => {
                builder.ensure_open(to_pt(current.0, current.1));
                current = point(p)?;
                builder.line_to(to_pt(current.0, current.1));
            }
            GeometryCommand::Quad(control, end) => {
                builder.ensure_open(to_pt(current.0, current.1));
                let control = point(control)?;
                let end = point(end)?;
                let c1 = (
                    current.0 + (control.0 - current.0) * 2.0 / 3.0,
                    current.1 + (control.1 - current.1) * 2.0 / 3.0,
                );
                let c2 = (
                    end.0 + (control.0 - end.0) * 2.0 / 3.0,
                    end.1 + (control.1 - end.1) * 2.0 / 3.0,
                );
                builder.cubic_to(to_pt(c1.0, c1.1), to_pt(c2.0, c2.1), to_pt(end.0, end.1));
                current = end;
            }
            GeometryCommand::Cubic(c1, c2, end) => {
                builder.ensure_open(to_pt(current.0, current.1));
                let c1 = point(c1)?;
                let c2 = point(c2)?;
                let end = point(end)?;
                builder.cubic_to(to_pt(c1.0, c1.1), to_pt(c2.0, c2.1), to_pt(end.0, end.1));
                current = end;
            }
            GeometryCommand::Arc {
                width_radius,
                height_radius,
                start_angle,
                sweep_angle,
            } => {
                builder.ensure_open(to_pt(current.0, current.1));
                let rx = eval_token(width_radius, env)?;
                let ry = eval_token(height_radius, env)?;
                let start_deg = eval_token(start_angle, env)? / 60_000.0;
                let sweep_deg = eval_token(sweep_angle, env)? / 60_000.0;
                current = trace_arc(&mut builder, current, rx, ry, start_deg, sweep_deg, &to_pt)?;
            }
            GeometryCommand::Close => {
                builder.close();
                current = start;
            }
        }
    }
    let contours = builder.finish();
    let finite = contours.iter().all(|contour| {
        contour
            .points
            .iter()
            .all(|point| point.x.is_finite() && point.y.is_finite())
    });
    if !finite {
        return Err("path has a non-finite coordinate".to_string());
    }
    Ok(OutlinePath {
        fill: source.fill,
        stroke: source.stroke,
        contours,
    })
}

/// Traces a DrawingML `arcTo` from `current`. The angles are visual angles (the
/// direction of the ray from the ellipse's center), clockwise from the +x
/// axis in y-down space, so they are converted to the ellipse's parameter
/// before the arc is split into Bézier segments of at most 90 degrees.
fn trace_arc(
    builder: &mut ContourBuilder,
    current: (f64, f64),
    rx: f64,
    ry: f64,
    start_deg: f64,
    sweep_deg: f64,
    to_pt: &dyn Fn(f64, f64) -> Point,
) -> std::result::Result<(f64, f64), String> {
    if ![rx, ry, start_deg, sweep_deg]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err("arcTo has a non-finite value".to_string());
    }
    let parametric = |visual: f64| (rx * visual.sin()).atan2(ry * visual.cos());
    let start_visual = start_deg.to_radians();
    let end_visual = (start_deg + sweep_deg).to_radians();
    let t0 = parametric(start_visual);
    let t0 = t0 + std::f64::consts::TAU * ((start_visual - t0) / std::f64::consts::TAU).round();
    let t1 = parametric(end_visual);
    let t1 = t1 + std::f64::consts::TAU * ((end_visual - t1) / std::f64::consts::TAU).round();
    let center = (current.0 - rx * t0.cos(), current.1 - ry * t0.sin());
    let span = t1 - t0;
    if span == 0.0 {
        return Ok(current);
    }
    let segments =
        ((span.abs() / std::f64::consts::FRAC_PI_2).ceil() as usize).clamp(1, MAX_ARC_SEGMENTS);
    let mut end = current;
    for segment in 0..segments {
        let a0 = t0 + span * segment as f64 / segments as f64;
        let a1 = t0 + span * (segment + 1) as f64 / segments as f64;
        let k = 4.0 / 3.0 * ((a1 - a0) / 4.0).tan();
        let c1 = (
            center.0 + rx * (a0.cos() - k * a0.sin()),
            center.1 + ry * (a0.sin() + k * a0.cos()),
        );
        let c2 = (
            center.0 + rx * (a1.cos() + k * a1.sin()),
            center.1 + ry * (a1.sin() - k * a1.cos()),
        );
        end = (center.0 + rx * a1.cos(), center.1 + ry * a1.sin());
        builder.cubic_to(to_pt(c1.0, c1.1), to_pt(c2.0, c2.1), to_pt(end.0, end.1));
    }
    Ok(end)
}

/// Collects subpaths: every subpath starts with a `MoveTo`, and drawing after a
/// `close` (or before any `moveTo`) starts a new one at the current point.
#[derive(Default)]
struct ContourBuilder {
    done: Vec<Contour>,
    open: Option<Contour>,
}

impl ContourBuilder {
    fn move_to(&mut self, at: Point) {
        self.flush();
        self.open = Some(Contour {
            commands: vec![PathCommand::MoveTo { x: at.x, y: at.y }],
            points: vec![at],
            closed: false,
        });
    }

    fn ensure_open(&mut self, at: Point) {
        if self.open.is_none() {
            self.move_to(at);
        }
    }

    fn line_to(&mut self, to: Point) {
        if let Some(contour) = &mut self.open {
            contour
                .commands
                .push(PathCommand::LineTo { x: to.x, y: to.y });
            contour.points.push(to);
        }
    }

    fn cubic_to(&mut self, c1: Point, c2: Point, end: Point) {
        if let Some(contour) = &mut self.open {
            contour.commands.push(PathCommand::CubicTo {
                x1: c1.x,
                y1: c1.y,
                x2: c2.x,
                y2: c2.y,
                x: end.x,
                y: end.y,
            });
            contour.points.extend([c1, c2, end]);
        }
    }

    fn close(&mut self) {
        if let Some(mut contour) = self.open.take() {
            contour.commands.push(PathCommand::Close);
            contour.closed = true;
            if contour.commands.len() > 2 {
                self.done.push(contour);
            }
        }
    }

    fn flush(&mut self) {
        if let Some(contour) = self.open.take()
            && contour.commands.len() > 1
        {
            self.done.push(contour);
        }
    }

    fn finish(mut self) -> Vec<Contour> {
        self.flush();
        self.done
    }
}

/// The built-in guides, in EMU (lengths) and 60,000ths of a degree (angles).
fn builtin_env(w: f64, h: f64) -> HashMap<String, f64> {
    let ss = w.min(h);
    let mut env = HashMap::new();
    for (name, value) in [
        ("l", 0.0),
        ("t", 0.0),
        ("r", w),
        ("b", h),
        ("w", w),
        ("h", h),
        ("hc", w / 2.0),
        ("vc", h / 2.0),
        ("wd2", w / 2.0),
        ("wd3", w / 3.0),
        ("wd4", w / 4.0),
        ("wd5", w / 5.0),
        ("wd6", w / 6.0),
        ("wd8", w / 8.0),
        ("wd10", w / 10.0),
        ("wd12", w / 12.0),
        ("wd32", w / 32.0),
        ("hd2", h / 2.0),
        ("hd3", h / 3.0),
        ("hd4", h / 4.0),
        ("hd5", h / 5.0),
        ("hd6", h / 6.0),
        ("hd8", h / 8.0),
        ("hd10", h / 10.0),
        ("ss", ss),
        ("ls", w.max(h)),
        ("ssd2", ss / 2.0),
        ("ssd4", ss / 4.0),
        ("ssd6", ss / 6.0),
        ("ssd8", ss / 8.0),
        ("ssd16", ss / 16.0),
        ("ssd32", ss / 32.0),
        ("cd2", 10_800_000.0),
        ("cd4", 5_400_000.0),
        ("cd8", 2_700_000.0),
        ("3cd4", 16_200_000.0),
        ("3cd8", 8_100_000.0),
        ("5cd8", 13_500_000.0),
        ("7cd8", 18_900_000.0),
    ] {
        env.insert(name.to_string(), value);
    }
    env
}

fn evaluate_guides(
    guides: &[GeometryGuide],
    env: &mut HashMap<String, f64>,
) -> std::result::Result<(), String> {
    for guide in guides {
        let value = eval_formula(&guide.formula, env)
            .map_err(|detail| format!("guide {}: {detail}", guide.name))?;
        if !value.is_finite() {
            return Err(format!("guide {} is not finite", guide.name));
        }
        env.insert(guide.name.clone(), value);
    }
    Ok(())
}

/// Evaluates one guide formula (ECMA-376 Part 1, 20.1.9.11). Angles are in
/// 60,000ths of a degree; a zero divisor yields zero.
fn eval_formula(formula: &str, env: &HashMap<String, f64>) -> std::result::Result<f64, String> {
    let parts: Vec<&str> = formula.split_whitespace().collect();
    let get = |index: usize| {
        parts
            .get(index)
            .ok_or_else(|| format!("bad formula {formula}"))
            .and_then(|token| eval_token(token, env))
    };
    let divide = |numerator: f64, divisor: f64| {
        if divisor == 0.0 {
            0.0
        } else {
            numerator / divisor
        }
    };
    let radians = |angle: f64| (angle / 60_000.0).to_radians();
    let op = parts.first().copied().unwrap_or("val");
    let value = match op {
        "val" => get(1)?,
        "*/" => divide(get(1)? * get(2)?, get(3)?),
        "+-" => get(1)? + get(2)? - get(3)?,
        "+/" => divide(get(1)? + get(2)?, get(3)?),
        "?:" => {
            if get(1)? > 0.0 {
                get(2)?
            } else {
                get(3)?
            }
        }
        "abs" => get(1)?.abs(),
        "min" => get(1)?.min(get(2)?),
        "max" => get(1)?.max(get(2)?),
        "sqrt" => get(1)?.max(0.0).sqrt(),
        "mod" => (get(1)?.powi(2) + get(2)?.powi(2) + get(3)?.powi(2)).sqrt(),
        "pin" => {
            let (low, value, high) = (get(1)?, get(2)?, get(3)?);
            if value < low {
                low
            } else if value > high {
                high
            } else {
                value
            }
        }
        "at2" => get(2)?.atan2(get(1)?).to_degrees() * 60_000.0,
        "sin" => get(1)? * radians(get(2)?).sin(),
        "cos" => get(1)? * radians(get(2)?).cos(),
        "tan" => get(1)? * radians(get(2)?).tan(),
        "cat2" => get(1)? * get(3)?.atan2(get(2)?).cos(),
        "sat2" => get(1)? * get(3)?.atan2(get(2)?).sin(),
        _ => return Err(format!("unknown formula op {op}")),
    };
    Ok(value)
}

fn eval_token(token: &str, env: &HashMap<String, f64>) -> std::result::Result<f64, String> {
    token
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .or_else(|| env.get(token).copied())
        .ok_or_else(|| format!("unknown guide token {token}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawingml_formula_subset_evaluates() {
        let mut env = builtin_env(200.0, 100.0);
        env.insert("x".to_string(), 40.0);
        for (formula, expected) in [
            ("*/ w 1 2", 100.0),
            ("*/ w 1 0", 0.0),
            ("*/ w -1 -2", 100.0),
            ("+- w h x", 260.0),
            ("+/ w h 3", 100.0),
            ("min w h", 100.0),
            ("max w h", 200.0),
            ("?: x w h", 200.0),
            ("abs -12", 12.0),
            ("sqrt 81", 9.0),
            ("mod 3 4 0", 5.0),
            ("pin 10 50 30", 30.0),
            ("pin 10 5 30", 10.0),
            // An inverted range never traps (f64::clamp would panic).
            ("pin 30 20 10", 30.0),
            ("at2 1 1", 2_700_000.0),
            ("cat2 10 3 4", 6.0),
            ("sat2 10 3 4", 8.0),
            ("val wd12", 200.0 / 12.0),
            ("val wd32", 6.25),
            ("val ssd16", 6.25),
            ("val 7cd8", 18_900_000.0),
        ] {
            let actual = eval_formula(formula, &env).unwrap();
            assert!((actual - expected).abs() < 0.001, "{formula}: {actual}");
        }
        assert!((eval_formula("sin 10 5400000", &env).unwrap() - 10.0).abs() < 0.001);
        assert!((eval_formula("cos 10 0", &env).unwrap() - 10.0).abs() < 0.001);
        assert!((eval_formula("tan 10 2700000", &env).unwrap() - 10.0).abs() < 0.001);
    }

    #[test]
    fn shading_moves_toward_black_or_white() {
        let color = Rgba {
            r: 100,
            g: 200,
            b: 0,
            a: 1.0,
        };
        let darken = shade_color(color, PathFill::Darken);
        assert_eq!((darken.r, darken.g, darken.b), (60, 120, 0));
        let lighten = shade_color(color, PathFill::LightenLess);
        assert_eq!((lighten.r, lighten.g, lighten.b), (131, 211, 51));
        let norm = shade_color(color, PathFill::Norm);
        assert_eq!((norm.r, norm.g, norm.b), (100, 200, 0));
    }
}
