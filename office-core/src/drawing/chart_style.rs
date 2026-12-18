//! Chart styling (DK-19): what each chart part's `c:spPr` and `c:txPr` say,
//! resolved against the theme, and the drawing primitives the chart renderer
//! paints with (boxes, lines, markers, text, the legend, pie slices and
//! smoothed lines).
//!
//! A missing fill, line or text property means Office's automatic look for
//! that part. Styling the engine cannot match is left out with a
//! [`CHART_STYLE_OMITTED`] warning when the part only decorates the chart;
//! on a data part (a series, a data point or a marker) it fails with
//! `chart`, because the colour is what tells the series apart.

use super::chart::CHART_STYLE_OMITTED;
use crate::fonts::{FaceId, FontDb, matching};
use crate::layout::{
    Decor, FillRule, GlyphRun, GraphicsStyle, Item, PathCommand, PathPaint, Positioned,
};
use crate::oxml::dml::{BodyProps, CharProps, TextBodyProps, parse_part_props};
use crate::oxml::pml::{ColorSpec, Fill, LineFill, LineProps, LineSpec};
use crate::oxml::theme::{ColorRef, ColorTransform, Theme};
use crate::oxml::{Rgb, Rgba};
use crate::pptx::geometry::resolve_colorspec;
use crate::pptx::lines::{self, Ends};
use crate::profile::Warning;
use crate::text::shape::{self, ShapedRun};
use crate::{OfficeError, Result, UnsupportedCode};
use roxmltree::Node;
use std::f64::consts::TAU;

/// The chart namespace.
pub(crate) const C: &str = "http://schemas.openxmlformats.org/drawingml/2006/chart";

/// Space between the chart area's edge and what it holds, in points.
pub(crate) const PAD: f64 = 7.0;
/// Line height as a multiple of the text size.
pub(crate) const LINE_HEIGHT: f64 = 1.2;
/// Distance from a line's top to its baseline, as a multiple of the size.
pub(crate) const BASELINE: f64 = 0.85;
/// Office's chart text size when nothing sets one.
pub(crate) const BASE_TEXT_PT: f64 = 10.0;
/// Office's chart title size when nothing sets one.
pub(crate) const TITLE_TEXT_PT: f64 = 18.0;
/// The automatic line of a line or scatter series.
pub(crate) const SERIES_LINE_PT: f64 = 2.25;
/// The automatic marker size (`c:size`).
pub(crate) const MARKER_SIZE: f64 = 5.0;
/// Office's automatic marker symbols, by series index.
pub(crate) const AUTO_MARKERS: [&str; 7] = [
    "diamond", "square", "triangle", "x", "star", "circle", "plus",
];

// ---------------------------------------------------------------- XML helpers

/// Whether `node` is the chart element `name`.
pub(crate) fn is(node: Node, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace() == Some(C) && node.tag_name().name() == name
}

/// The first chart child element `name` of `node`.
pub(crate) fn child<'a>(node: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    node.children().find(|candidate| is(*candidate, name))
}

/// The chart child elements `name` of `node`.
pub(crate) fn children<'a>(
    node: Node<'a, 'a>,
    name: &'a str,
) -> impl Iterator<Item = Node<'a, 'a>> + 'a {
    node.children()
        .filter(move |candidate| is(*candidate, name))
}

/// `@val` of the chart child element `name`.
pub(crate) fn val<'a>(node: Node<'a, 'a>, name: &str) -> Option<&'a str> {
    child(node, name).and_then(|child| child.attribute("val"))
}

/// `@val` of the chart child element `name` as a number.
pub(crate) fn num(node: Node, name: &str) -> Option<f64> {
    val(node, name)
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
}

/// A `CT_Boolean` child: absent is `None`, present without `@val` is true.
pub(crate) fn flag(node: Node, name: &str) -> Result<Option<bool>> {
    child(node, name).map(on_off).transpose()
}

/// Reads a `CT_Boolean` element.
pub(crate) fn on_off(node: Node) -> Result<bool> {
    match node.attribute("val").unwrap_or("true") {
        "1" | "true" | "on" => Ok(true),
        "0" | "false" | "off" => Ok(false),
        value => Err(refuse(format!("invalid chart boolean value {value}"))),
    }
}

/// A `chart` refusal with `detail`.
pub(crate) fn refuse(detail: impl Into<String>) -> OfficeError {
    OfficeError::unsupported(UnsupportedCode::Chart, detail)
}

// ---------------------------------------------------------------- warnings

/// Collects the [`CHART_STYLE_OMITTED`] warnings of one chart while it is read.
#[derive(Debug, Clone, Default)]
pub(crate) struct Notes {
    pub(crate) warnings: Vec<Warning>,
}

impl Notes {
    /// Records that `feature` was left out of `part`.
    pub(crate) fn omit(&mut self, feature: &str, part: &str) {
        let warning = Warning::new(CHART_STYLE_OMITTED, format!("{feature} left out of {part}"));
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }
}

// ---------------------------------------------------------------- colours

/// The Office theme's colours, used when the file's theme lacks a slot.
fn office_slot(slot: &str) -> Option<Rgb> {
    Some(match slot {
        "dk1" | "tx1" | "windowText" => Rgb::new(0, 0, 0),
        "lt1" | "bg1" | "window" => Rgb::new(0xFF, 0xFF, 0xFF),
        "dk2" | "tx2" => Rgb::new(0x44, 0x54, 0x6A),
        "lt2" | "bg2" => Rgb::new(0xE7, 0xE6, 0xE6),
        "accent1" => Rgb::new(0x44, 0x72, 0xC4),
        "accent2" => Rgb::new(0xED, 0x7D, 0x31),
        "accent3" => Rgb::new(0xA5, 0xA5, 0xA5),
        "accent4" => Rgb::new(0xFF, 0xC0, 0x00),
        "accent5" => Rgb::new(0x5B, 0x9B, 0xD5),
        "accent6" => Rgb::new(0x70, 0xAD, 0x47),
        "hlink" | "hyperlink" => Rgb::new(0x05, 0x63, 0xC1),
        "folHlink" | "followedHyperlink" => Rgb::new(0x95, 0x4F, 0x72),
        _ => return None,
    })
}

/// Resolves a chart colour. A scheme colour the theme lacks takes the Office
/// theme's value, as Office shows a chart whose theme part is missing.
pub(crate) fn resolve(theme: &Theme, spec: &ColorSpec) -> Rgba {
    if let ColorRef::Scheme(slot) = &spec.base
        && theme.color(slot).is_none()
        && let Some(rgb) = office_slot(slot)
    {
        return resolve_colorspec(
            theme,
            &ColorSpec {
                base: ColorRef::Srgb(rgb),
                transforms: spec.transforms.clone(),
            },
        );
    }
    resolve_colorspec(theme, spec)
}

/// The automatic colour of series (or point) `index`: the six accents, then
/// the accents darker and lighter, as Office's default colour style varies
/// them.
pub(crate) fn automatic(theme: &Theme, index: usize) -> Rgba {
    const VARIATIONS: [&[ColorTransform]; 9] = [
        &[],
        &[ColorTransform::LumMod(0.6)],
        &[ColorTransform::LumMod(0.8), ColorTransform::LumOff(0.2)],
        &[ColorTransform::LumMod(0.8)],
        &[ColorTransform::LumMod(0.6), ColorTransform::LumOff(0.4)],
        &[ColorTransform::LumMod(0.5)],
        &[ColorTransform::LumMod(0.7), ColorTransform::LumOff(0.3)],
        &[ColorTransform::LumMod(0.7)],
        &[ColorTransform::LumMod(0.5), ColorTransform::LumOff(0.5)],
    ];
    resolve(
        theme,
        &ColorSpec {
            base: ColorRef::Scheme(format!("accent{}", index % 6 + 1)),
            transforms: VARIATIONS[(index / 6) % VARIATIONS.len()].to_vec(),
        },
    )
}

/// A theme slot's colour (`tx1`, `bg1`, …).
pub(crate) fn slot(theme: &Theme, name: &str) -> Rgba {
    resolve(
        theme,
        &ColorSpec {
            base: ColorRef::Scheme(name.to_string()),
            transforms: Vec::new(),
        },
    )
}

/// An opaque grey or colour, as the automatic looks use.
pub(crate) const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
    Rgba { r, g, b, a: 1.0 }
}

fn spec_of(color: Rgba) -> ColorSpec {
    ColorSpec {
        base: ColorRef::Srgb(Rgb::new(color.r, color.g, color.b)),
        transforms: if color.a < 1.0 {
            vec![ColorTransform::Alpha(f64::from(color.a))]
        } else {
            Vec::new()
        },
    }
}

// ---------------------------------------------------------------- part shapes

/// A part's fill: automatic, none, or a solid colour.
#[derive(Debug, Clone, Default)]
pub(crate) enum FillChoice {
    /// No fill element: the part's automatic fill.
    #[default]
    Auto,
    /// `a:noFill`.
    None,
    /// `a:solidFill`.
    Solid(ColorSpec),
}

/// What a part's `c:spPr` asks for, after the engine decided what it draws.
#[derive(Debug, Clone, Default)]
pub(crate) struct Shape {
    /// The fill.
    pub(crate) fill: FillChoice,
    /// The `a:ln` element; `None` is the automatic line.
    pub(crate) line: Option<LineProps>,
}

/// A resolved line: its properties and its colour.
#[derive(Debug, Clone)]
pub(crate) struct Pen {
    /// The line (width, dash, caps, joins, compound type, ends).
    pub(crate) spec: LineSpec,
    /// Its colour.
    pub(crate) color: Rgba,
}

impl Shape {
    /// Reads `node` (a `c:spPr`, or nothing) for `part`. Fills, lines and
    /// effects the engine cannot draw fail with `chart` on a data part and are
    /// left out with a warning elsewhere.
    pub(crate) fn parse(
        node: Option<Node>,
        part: &str,
        data: bool,
        notes: &mut Notes,
    ) -> Result<Shape> {
        let Some(node) = node else {
            return Ok(Shape::default());
        };
        let props = parse_part_props(node);
        let mut shape = Shape::default();
        match props.fill {
            None => {}
            Some(Fill::None) => shape.fill = FillChoice::None,
            Some(Fill::Solid(color)) => shape.fill = FillChoice::Solid(color),
            Some(_) => {
                let feature = match props.fill_element.as_deref() {
                    Some("a:gradFill") => "gradient fill",
                    Some("a:pattFill") => "pattern fill",
                    Some("a:blipFill") => "picture fill",
                    Some("a:grpFill") => "group fill",
                    _ => "fill colour",
                };
                if data {
                    return Err(refuse(format!("{feature} on {part}")));
                }
                notes.omit(feature, part);
            }
        }
        if let Some(line) = props.line {
            let problem = match &line.fill {
                Some(LineFill::Unsupported(detail)) => Some(if detail.contains("gradFill") {
                    "gradient line"
                } else if detail.contains("pattFill") {
                    "pattern line"
                } else {
                    "line colour"
                }),
                _ => (!line.unsupported.is_empty()).then_some("line style"),
            };
            match problem {
                Some(feature) if data => return Err(refuse(format!("{feature} on {part}"))),
                Some(feature) => notes.omit(feature, part),
                None => shape.line = Some(line),
            }
        }
        for effect in &props.effects {
            notes.omit(&effect_feature(effect), part);
        }
        if let Some(geometry) = &props.geometry {
            notes.omit(&format!("{geometry} outline"), part);
        }
        Ok(shape)
    }

    /// The fill colour, `auto` when the file leaves it automatic.
    pub(crate) fn fill(&self, theme: &Theme, auto: Option<Rgba>) -> Option<Rgba> {
        match &self.fill {
            FillChoice::Auto => auto,
            FillChoice::None => None,
            FillChoice::Solid(color) => Some(resolve(theme, color)),
        }
    }

    /// Whether the file sets the fill (solid or none).
    pub(crate) fn sets_fill(&self) -> bool {
        !matches!(self.fill, FillChoice::Auto)
    }

    /// Whether the file sets the line's fill (solid or none).
    pub(crate) fn sets_line(&self) -> bool {
        self.line.as_ref().is_some_and(|line| line.fill.is_some())
    }

    /// Whether the file's line is explicitly `a:noFill`.
    pub(crate) fn line_off(&self) -> bool {
        self.line
            .as_ref()
            .is_some_and(|line| matches!(line.fill, Some(LineFill::None)))
    }

    /// The line, over `auto` (the automatic colour and width, or no line).
    pub(crate) fn line(&self, theme: &Theme, auto: Option<(Rgba, f64)>) -> Option<Pen> {
        let base = match auto {
            Some((color, width)) => LineProps {
                width_emu: Some((width * 12_700.0).round() as i64),
                fill: Some(LineFill::Solid(spec_of(color))),
                ..LineProps::default()
            },
            None => LineProps {
                width_emu: Some(9_525),
                fill: Some(LineFill::None),
                ..LineProps::default()
            },
        };
        let spec = LineProps::resolve(self.line.as_ref(), Some(&base))
            .ok()
            .flatten()?;
        let color = resolve(theme, &spec.color);
        Some(Pen { spec, color })
    }

    /// This shape with `over` set on top: each property `over` sets wins.
    pub(crate) fn under(&self, over: &Shape) -> Shape {
        Shape {
            fill: match &over.fill {
                FillChoice::Auto => self.fill.clone(),
                other => other.clone(),
            },
            line: match (&self.line, &over.line) {
                (Some(base), Some(top)) => Some(merge_line(base, top)),
                (base, None) => base.clone(),
                (None, top) => top.clone(),
            },
        }
    }
}

fn merge_line(base: &LineProps, top: &LineProps) -> LineProps {
    LineProps {
        width_emu: top.width_emu.or(base.width_emu),
        fill: top.fill.clone().or_else(|| base.fill.clone()),
        cap: top.cap.or(base.cap),
        compound: top.compound.or(base.compound),
        dash: top.dash.clone().or_else(|| base.dash.clone()),
        join: top.join.or(base.join),
        head: top.head.clone().or_else(|| base.head.clone()),
        tail: top.tail.clone().or_else(|| base.tail.clone()),
        unsupported: Vec::new(),
    }
}

/// How a warning names an effect element.
fn effect_feature(effect: &str) -> String {
    let name = match effect {
        "a:outerShdw" | "a:innerShdw" | "a:prstShdw" => "shadow",
        "a:glow" => "glow",
        "a:softEdge" => "soft edges",
        "a:reflection" => "reflection",
        "a:blur" => "blur",
        "a:scene3d" | "a:sp3d" => "3D effect",
        _ => "effect",
    };
    format!("{name} ({effect})")
}

/// A manual layout (`c:layout/c:manualLayout`), as fractions of the chart.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ManualLayout {
    /// `layoutTarget inner`: the box is the plot area inside its tick labels.
    pub(crate) inner: bool,
    /// `x`, and whether `xMode` is `edge` (else an offset from the default).
    pub(crate) x: Option<(f64, bool)>,
    /// `y` and its mode.
    pub(crate) y: Option<(f64, bool)>,
    /// `w`, and whether `wMode` is `edge` (the right edge, else the width).
    pub(crate) w: Option<(f64, bool)>,
    /// `h` and its mode.
    pub(crate) h: Option<(f64, bool)>,
}

impl ManualLayout {
    /// Reads the `c:layout` child of `node`, if it holds a manual layout.
    pub(crate) fn parse(node: Node) -> Option<ManualLayout> {
        let manual = child(child(node, "layout")?, "manualLayout")?;
        let part = |value: &str, mode: &str| {
            num(manual, value).map(|number| (number, val(manual, mode) == Some("edge")))
        };
        let layout = ManualLayout {
            inner: val(manual, "layoutTarget") == Some("inner"),
            x: part("x", "xMode"),
            y: part("y", "yMode"),
            w: part("w", "wMode"),
            h: part("h", "hMode"),
        };
        (layout.x.is_some() || layout.y.is_some() || layout.w.is_some() || layout.h.is_some())
            .then_some(layout)
    }

    /// The box this layout gives, from the default box `default` in a chart
    /// of `width` × `height`.
    pub(crate) fn apply(&self, default: Rect, width: f64, height: f64) -> Rect {
        let x = match self.x {
            Some((x, true)) => x * width,
            Some((x, false)) => default.x + x * width,
            None => default.x,
        };
        let y = match self.y {
            Some((y, true)) => y * height,
            Some((y, false)) => default.y + y * height,
            None => default.y,
        };
        let w = match self.w {
            Some((w, true)) => w * width - x,
            Some((w, false)) => w * width,
            None => default.w,
        };
        let h = match self.h {
            Some((h, true)) => h * height - y,
            Some((h, false)) => h * height,
            None => default.h,
        };
        Rect {
            x,
            y,
            w: w.max(1.0),
            h: h.max(1.0),
        }
    }
}

/// A box in chart coordinates (points from the chart's top-left corner).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Rect {
    /// Left.
    pub(crate) x: f64,
    /// Top.
    pub(crate) y: f64,
    /// Width.
    pub(crate) w: f64,
    /// Height.
    pub(crate) h: f64,
}

impl Rect {
    /// The right edge.
    pub(crate) fn right(&self) -> f64 {
        self.x + self.w
    }

    /// The bottom edge.
    pub(crate) fn bottom(&self) -> f64 {
        self.y + self.h
    }
}

// ---------------------------------------------------------------- text

/// Lines of styled runs: what a title or text block draws.
pub(crate) type Paragraphs = Vec<Vec<(String, TextStyle)>>;

/// Resolved formatting of one run of chart text.
#[derive(Debug, Clone)]
pub(crate) struct TextStyle {
    /// The typeface.
    pub(crate) family: String,
    /// Size in points.
    pub(crate) size: f64,
    /// Bold.
    pub(crate) bold: bool,
    /// Italic.
    pub(crate) italic: bool,
    /// Colour; `None` is `a:noFill` (measured, not drawn).
    pub(crate) color: Option<Rgba>,
    /// Underlined.
    pub(crate) underline: bool,
    /// Struck through.
    pub(crate) strike: bool,
}

/// Reads the default character properties of a `c:txPr` (its level-one list
/// style, then its first paragraph's), with its rotation, and checks them
/// for `part`.
pub(crate) fn parse_txpr(
    node: Option<Node>,
    part: &str,
    notes: &mut Notes,
) -> (CharProps, Option<f64>) {
    let Some(node) = node else {
        return (CharProps::default(), None);
    };
    let body = crate::oxml::dml::parse_text_body(node);
    check_text(&body.defaults, part, notes);
    let rotation = rotation_of(&body.body, part, notes);
    (body.defaults, rotation)
}

/// The turn of a text body in degrees: `rot`, plus a quarter turn for
/// `vert` (clockwise) or `vert270`. Stacked and East Asian vertical text is
/// drawn across, with a warning.
pub(crate) fn rotation_of(body: &BodyProps, part: &str, notes: &mut Notes) -> Option<f64> {
    match body.vertical.as_deref() {
        None => body.rotation_deg,
        Some("vert") => Some(body.rotation_deg.unwrap_or(0.0) + 90.0),
        Some("vert270") => Some(body.rotation_deg.unwrap_or(0.0) - 90.0),
        Some(_) => {
            notes.omit("vertical text", part);
            body.rotation_deg
        }
    }
}

/// Reads a rich text body (`c:rich`) for `part`, checking every run.
pub(crate) fn parse_rich(node: Node, part: &str, notes: &mut Notes) -> TextBodyProps {
    let body = crate::oxml::dml::parse_text_body(node);
    check_text(&body.defaults, part, notes);
    for paragraph in &body.paragraphs {
        check_text(&paragraph.defaults, part, notes);
        for (_, props) in &paragraph.runs {
            check_text(props, part, notes);
        }
    }
    body
}

/// Warns about the character properties of `part` the engine leaves out.
pub(crate) fn check_text(props: &CharProps, part: &str, notes: &mut Notes) {
    if let Some((name, _)) = &props.fill {
        match name.as_str() {
            "a:solidFill" | "a:noFill" => {}
            "a:gradFill" => notes.omit("gradient text fill", part),
            "a:pattFill" => notes.omit("pattern text fill", part),
            "a:blipFill" => notes.omit("picture text fill", part),
            _ => notes.omit("text fill", part),
        }
    }
    if let Some(underline) = props.underline.as_deref()
        && !matches!(underline, "none" | "sng")
    {
        notes.omit(&format!("{underline} underline"), part);
    }
    for item in &props.unsupported {
        let feature = match item.as_str() {
            "@baseline" => "raised or lowered text",
            "@spc" => "character spacing",
            "@cap" => "capitals",
            "a:ln" => "text outline",
            "a:highlight" => "text highlight",
            _ => "text effects",
        };
        notes.omit(feature, part);
    }
}

/// The body typeface of `theme`, or Calibri.
pub(crate) fn body_family(theme: &Theme) -> String {
    theme
        .minor_latin
        .clone()
        .filter(|family| !family.is_empty())
        .unwrap_or_else(|| "Calibri".to_string())
}

/// Resolves `props` over a base of `size` and `bold` in `theme`.
pub(crate) fn text_style(theme: &Theme, props: &CharProps, size: f64, bold: bool) -> TextStyle {
    let family = match props.typeface.as_deref() {
        Some(face) if face.starts_with('+') => theme
            .resolve_font_reference(face)
            .filter(|family| !family.is_empty())
            .unwrap_or_else(|| body_family(theme)),
        Some(face) => face.to_string(),
        None => body_family(theme),
    };
    let color = match &props.fill {
        Some((name, _)) if name == "a:noFill" => None,
        Some((name, Some(color))) if name == "a:solidFill" => Some(resolve(theme, color)),
        _ => Some(slot(theme, "tx1")),
    };
    TextStyle {
        family,
        size: props.size_pt.unwrap_or(size).clamp(1.0, 400.0),
        bold: props.bold.unwrap_or(bold),
        italic: props.italic.unwrap_or(false),
        color,
        underline: props
            .underline
            .as_deref()
            .is_some_and(|underline| underline != "none"),
        strike: props
            .strike
            .as_deref()
            .is_some_and(|strike| strike != "noStrike"),
    }
}

/// A chart title or axis title (`c:title`).
#[derive(Debug, Clone)]
pub(crate) struct Title {
    /// What the title says.
    pub(crate) text: TitleText,
    /// `c:overlay`: drawn over the plot instead of taking space from it.
    pub(crate) overlay: bool,
    /// The title box.
    pub(crate) shape: Shape,
    /// `c:txPr` defaults.
    pub(crate) props: CharProps,
    /// Text rotation in degrees, when the file sets one.
    pub(crate) rotation: Option<f64>,
    /// `c:layout/c:manualLayout`.
    pub(crate) manual: Option<ManualLayout>,
}

/// The text of a [`Title`].
#[derive(Debug, Clone)]
pub(crate) enum TitleText {
    /// `c:tx/c:rich`.
    Rich(Box<TextBodyProps>),
    /// `c:tx/c:strRef`: the cached cell text.
    Plain(String),
    /// No `c:tx`: Office's automatic title.
    Auto,
}

impl Title {
    /// Reads a `c:title` element for `part`.
    pub(crate) fn parse(node: Node, part: &str, notes: &mut Notes) -> Result<Title> {
        let (props, txpr_rotation) = parse_txpr(child(node, "txPr"), part, notes);
        let mut rotation = txpr_rotation;
        let text = match child(node, "tx") {
            Some(tx) => {
                if let Some(rich) = child(tx, "rich") {
                    let body = parse_rich(rich, part, notes);
                    rotation = rotation_of(&body.body, part, notes).or(rotation);
                    TitleText::Rich(Box::new(body))
                } else {
                    TitleText::Plain(
                        tx.descendants()
                            .find(|node| is(*node, "v"))
                            .and_then(|node| node.text())
                            .unwrap_or_default()
                            .to_string(),
                    )
                }
            }
            None => TitleText::Auto,
        };
        Ok(Title {
            text,
            overlay: flag(node, "overlay")?.unwrap_or(false),
            shape: Shape::parse(child(node, "spPr"), part, false, notes)?,
            props,
            rotation,
            manual: ManualLayout::parse(node),
        })
    }

    /// The title's paragraphs as styled runs over `base` (the defaults of the
    /// chart's text with the title's size and weight); `auto` is the text of
    /// an automatic title.
    pub(crate) fn paragraphs(
        &self,
        theme: &Theme,
        base: &CharProps,
        size: f64,
        bold: bool,
        auto: &str,
    ) -> Paragraphs {
        let props = self.props.over(base);
        match &self.text {
            TitleText::Rich(body) => body
                .paragraphs
                .iter()
                .map(|paragraph| {
                    let defaults = paragraph.defaults.over(&props);
                    paragraph
                        .runs
                        .iter()
                        .map(|(text, run)| {
                            (
                                text.clone(),
                                text_style(theme, &run.over(&defaults), size, bold),
                            )
                        })
                        .collect()
                })
                .collect(),
            TitleText::Plain(text) => {
                vec![vec![(text.clone(), text_style(theme, &props, size, bold))]]
            }
            TitleText::Auto => vec![vec![(
                auto.to_string(),
                text_style(theme, &props, size, bold),
            )]],
        }
    }
}

/// Shapes chart text with the font database.
pub(crate) struct Typesetter<'a> {
    /// The fonts.
    pub(crate) fonts: &'a FontDb,
}

/// One shaped run of text.
#[derive(Debug, Clone)]
pub(crate) struct Run {
    text: String,
    style: TextStyle,
    shaped: ShapedRun,
    faces: Vec<FaceId>,
    synthetic_bold: bool,
}

impl Run {
    /// The advance width in points.
    pub(crate) fn width(&self) -> f64 {
        self.shaped.width_pt
    }

    /// Draws the run with its baseline starting at `(x, baseline)`.
    pub(crate) fn draw(&self, x: f64, baseline: f64, out: &mut Vec<Positioned>) -> Result<()> {
        let Some(color) = self.style.color else {
            return Ok(());
        };
        let size = self.style.size;
        let underline = self.style.underline.then_some(Decor {
            thickness_pt: size * 0.06,
            y_offset_pt: size * 0.12,
        });
        let strike = self.style.strike.then_some(Decor {
            thickness_pt: size * 0.06,
            y_offset_pt: -size * 0.27,
        });
        let mapped = crate::text::semantic::map_shaped_run(&self.text, &self.shaped);
        let mut semantics = Some(mapped.semantic);
        let mut cursor = x;
        for (index, (glyph, visible)) in self.shaped.glyphs.iter().zip(mapped.visible).enumerate() {
            let face = *self.faces.get(glyph.face_index).ok_or_else(|| {
                OfficeError::unsupported(
                    UnsupportedCode::MissingGlyph,
                    "chart text fallback face is unavailable",
                )
            })?;
            let mut glyphs = vec![visible];
            if index == 0 {
                glyphs.extend(semantics.take().unwrap_or_default());
            }
            out.push(Positioned {
                x_pt: cursor,
                y_pt: baseline,
                item: Item::Glyphs(GlyphRun {
                    face,
                    size_pt: size,
                    color,
                    synthetic_bold: self.synthetic_bold,
                    base_direction: None,
                    glyphs,
                    underline,
                    strike,
                }),
            });
            cursor += glyph.advance_pt;
        }
        Ok(())
    }
}

/// Lines of shaped runs (a title, a label, a legend entry), with a rotation.
#[derive(Debug, Clone, Default)]
pub(crate) struct Block {
    lines: Vec<Vec<Run>>,
    /// Rotation in degrees, clockwise.
    pub(crate) rotation: f64,
}

impl Block {
    fn line_size(line: &[Run]) -> f64 {
        line.iter()
            .map(|run| run.style.size)
            .fold(0.0_f64, f64::max)
            .max(1.0)
    }

    fn line_width(line: &[Run]) -> f64 {
        line.iter().map(Run::width).sum()
    }

    /// Whether the block has no text.
    pub(crate) fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The widest line.
    pub(crate) fn width(&self) -> f64 {
        self.lines
            .iter()
            .map(|line| Self::line_width(line))
            .fold(0.0, f64::max)
    }

    /// The height of all lines.
    pub(crate) fn height(&self) -> f64 {
        self.lines
            .iter()
            .map(|line| Self::line_size(line) * LINE_HEIGHT)
            .sum()
    }

    /// The size of the box the rotated block takes.
    pub(crate) fn extent(&self) -> (f64, f64) {
        let (w, h) = (self.width(), self.height());
        if self.rotation == 0.0 {
            return (w, h);
        }
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        (
            (w * cos).abs() + (h * sin).abs(),
            (w * sin).abs() + (h * cos).abs(),
        )
    }

    /// Draws the block centred on `(cx, cy)`, each line centred.
    pub(crate) fn draw(&self, cx: f64, cy: f64, out: &mut Vec<Positioned>) -> Result<()> {
        let mut items = Vec::new();
        let mut top = cy - self.height() / 2.0;
        for line in &self.lines {
            let size = Self::line_size(line);
            let mut x = cx - Self::line_width(line) / 2.0;
            for run in line {
                run.draw(x, top + BASELINE * size, &mut items)?;
                x += run.width();
            }
            top += size * LINE_HEIGHT;
        }
        if self.rotation == 0.0 {
            out.extend(items);
        } else {
            let (sin, cos) = self.rotation.to_radians().sin_cos();
            out.push(Positioned {
                x_pt: 0.0,
                y_pt: 0.0,
                item: Item::Styled {
                    style: GraphicsStyle {
                        line_cap: None,
                        line_join: None,
                        miter_limit: None,
                        soft_mask: None,
                        transform: Some([
                            cos,
                            sin,
                            -sin,
                            cos,
                            cx - cos * cx + sin * cy,
                            cy - sin * cx - cos * cy,
                        ]),
                    },
                    items,
                },
            });
        }
        Ok(())
    }
}

impl Typesetter<'_> {
    /// Shapes `text` in `style`.
    pub(crate) fn run(&self, text: &str, style: &TextStyle) -> Result<Run> {
        let weight = if style.bold { 700 } else { 400 };
        let resolved = matching::resolve(self.fonts, &style.family, weight, style.italic);
        let face = resolved.face.ok_or_else(|| {
            OfficeError::unsupported(UnsupportedCode::MissingGlyph, "chart text has no font")
        })?;
        let faces = matching::coverage_fallbacks(self.fonts, face, weight, style.italic);
        let candidates: Vec<_> = faces
            .iter()
            .filter_map(|face| self.fonts.face(*face))
            .collect();
        let shaped = shape::require_glyphs(shape::shape_with_fallback(
            text,
            &candidates,
            style.size,
            0.0,
            false,
        ))?;
        let synthetic_bold =
            style.bold && self.fonts.face(face).is_some_and(|face| face.weight < 600);
        Ok(Run {
            text: text.to_string(),
            style: style.clone(),
            shaped,
            faces,
            synthetic_bold,
        })
    }

    /// One line per `\n`-separated part of `text`, in `style`.
    pub(crate) fn plain(&self, text: &str, style: &TextStyle) -> Result<Block> {
        self.block(&[vec![(text.to_string(), style.clone())]], None)
    }

    /// Paragraphs of styled runs (a run `"\n"` or a `\n` inside a run breaks
    /// the line), wrapped at spaces to `max_width` when one is given.
    pub(crate) fn block(
        &self,
        paragraphs: &[Vec<(String, TextStyle)>],
        max_width: Option<f64>,
    ) -> Result<Block> {
        let mut block = Block::default();
        for paragraph in paragraphs {
            let mut line: Vec<(String, TextStyle)> = Vec::new();
            let mut lines = Vec::new();
            for (text, style) in paragraph {
                let mut parts = text.split('\n').peekable();
                while let Some(part) = parts.next() {
                    if !part.is_empty() {
                        line.push((part.to_string(), style.clone()));
                    }
                    if parts.peek().is_some() {
                        lines.push(std::mem::take(&mut line));
                    }
                }
            }
            lines.push(line);
            for line in lines.into_iter().filter(|line| !line.is_empty()) {
                let runs = line
                    .iter()
                    .map(|(text, style)| self.run(text, style))
                    .collect::<Result<Vec<_>>>()?;
                match max_width {
                    Some(limit) if Block::line_width(&runs) > limit + 0.01 => {
                        block.lines.extend(self.wrap(&line, limit)?);
                    }
                    _ => block.lines.push(runs),
                }
            }
        }
        Ok(block)
    }

    /// Breaks one line of styled runs at spaces so each line fits `limit`.
    fn wrap(&self, line: &[(String, TextStyle)], limit: f64) -> Result<Vec<Vec<Run>>> {
        let mut words = Vec::new();
        for (text, style) in line {
            let mut start = 0;
            for (index, ch) in text.char_indices() {
                if ch == ' ' {
                    words.push((text[start..=index].to_string(), style.clone()));
                    start = index + 1;
                }
            }
            if start < text.len() {
                words.push((text[start..].to_string(), style.clone()));
            }
        }
        let mut lines: Vec<Vec<Run>> = Vec::new();
        let mut current: Vec<Run> = Vec::new();
        for (word, style) in words {
            let run = self.run(&word, &style)?;
            let trimmed = word.trim_end().len() < word.len();
            let width = Block::line_width(&current);
            if !current.is_empty() && width + run.width() > limit + 0.01 {
                let full = if trimmed {
                    width + self.run(word.trim_end(), &style)?.width()
                } else {
                    width + run.width()
                };
                if full > limit + 0.01 {
                    lines.push(std::mem::take(&mut current));
                }
            }
            current.push(run);
        }
        if !current.is_empty() {
            lines.push(current);
        }
        Ok(lines)
    }
}

// ---------------------------------------------------------------- drawing

/// Draws a box with an optional fill and line. A plain line goes on the same
/// rectangle; caps, joins, compound lines and line ends are stroked apart.
pub(crate) fn boxed(out: &mut Vec<Positioned>, rect: Rect, fill: Option<Rgba>, pen: Option<&Pen>) {
    let (x, w) = if rect.w < 0.0 {
        (rect.x + rect.w, -rect.w)
    } else {
        (rect.x, rect.w)
    };
    let (y, h) = if rect.h < 0.0 {
        (rect.y + rect.h, -rect.h)
    } else {
        (rect.y, rect.h)
    };
    let plain = pen.filter(|pen| {
        !lines::needs_group(&pen.spec) && pen.spec.head.is_none() && pen.spec.tail.is_none()
    });
    if fill.is_some() || plain.is_some() {
        out.push(Positioned {
            x_pt: x,
            y_pt: y,
            item: Item::Rect {
                w_pt: w,
                h_pt: h,
                fill,
                stroke: plain.map(|pen| lines::line_stroke(&pen.spec, pen.color)),
            },
        });
    }
    if let Some(pen) = pen
        && plain.is_none()
    {
        stroke(
            out,
            vec![
                PathCommand::MoveTo { x, y },
                PathCommand::LineTo { x: x + w, y },
                PathCommand::LineTo { x: x + w, y: y + h },
                PathCommand::LineTo { x, y: y + h },
                PathCommand::Close,
            ],
            pen,
        );
    }
}

/// Strokes `commands` (chart coordinates) with `pen`, with its line ends.
pub(crate) fn stroke(out: &mut Vec<Positioned>, commands: Vec<PathCommand>, pen: &Pen) {
    lines::stroke_subpaths(
        &[(
            commands,
            Ends {
                head: true,
                tail: true,
            },
        )],
        &pen.spec,
        pen.color,
        0.0,
        0.0,
        out,
    );
}

/// A straight line from `(x0, y0)` to `(x1, y1)`.
pub(crate) fn segment(
    out: &mut Vec<Positioned>,
    (x0, y0): (f64, f64),
    (x1, y1): (f64, f64),
    pen: &Pen,
) {
    stroke(
        out,
        vec![
            PathCommand::MoveTo { x: x0, y: y0 },
            PathCommand::LineTo { x: x1, y: y1 },
        ],
        pen,
    );
}

/// Fills `commands` (chart coordinates).
pub(crate) fn fill_path(
    out: &mut Vec<Positioned>,
    commands: Vec<PathCommand>,
    color: Rgba,
    fill_rule: FillRule,
) {
    out.push(Positioned {
        x_pt: 0.0,
        y_pt: 0.0,
        item: Item::Path {
            commands,
            paint: PathPaint {
                fill: Some(color),
                stroke: None,
                fill_rule,
            },
        },
    });
}

/// Fills and strokes `commands`, as a closed area or a slice is painted.
pub(crate) fn paint_path(
    out: &mut Vec<Positioned>,
    commands: Vec<PathCommand>,
    fill: Option<Rgba>,
    pen: Option<&Pen>,
    fill_rule: FillRule,
) {
    if let Some(fill) = fill {
        fill_path(out, commands.clone(), fill, fill_rule);
    }
    if let Some(pen) = pen {
        lines::stroke_subpaths(
            &[(commands, Ends::default())],
            &pen.spec,
            pen.color,
            0.0,
            0.0,
            out,
        );
    }
}

/// The cubic Bézier commands of an ellipse arc around `(cx, cy)` with radius
/// `r`, from `start` to `end` (radians clockwise from 12 o'clock), without
/// the move to its start.
pub(crate) fn arc(cx: f64, cy: f64, r: f64, start: f64, end: f64) -> Vec<PathCommand> {
    let point = |angle: f64| (cx + r * angle.sin(), cy - r * angle.cos());
    let sweep = end - start;
    let steps = ((sweep.abs() / std::f64::consts::FRAC_PI_2).ceil() as usize).max(1);
    let step = sweep / steps as f64;
    let k = 4.0 / 3.0 * (step / 4.0).tan();
    let mut commands = Vec::with_capacity(steps);
    for index in 0..steps {
        let a0 = start + step * index as f64;
        let a1 = a0 + step;
        let (x0, y0) = point(a0);
        let (x3, y3) = point(a1);
        // The tangent of a clockwise angle θ is (cos θ, sin θ) per radian.
        commands.push(PathCommand::CubicTo {
            x1: x0 + k * r * a0.cos(),
            y1: y0 + k * r * a0.sin(),
            x2: x3 - k * r * a1.cos(),
            y2: y3 - k * r * a1.sin(),
            x: x3,
            y: y3,
        });
    }
    commands
}

/// A point on the circle around `(cx, cy)` at `angle` (radians clockwise
/// from 12 o'clock).
pub(crate) fn on_circle(cx: f64, cy: f64, r: f64, angle: f64) -> (f64, f64) {
    (cx + r * angle.sin(), cy - r * angle.cos())
}

/// Draws a marker `symbol` of `size` centred on `(cx, cy)`.
pub(crate) fn marker(
    out: &mut Vec<Positioned>,
    symbol: &str,
    size: f64,
    (cx, cy): (f64, f64),
    fill: Option<Rgba>,
    pen: Option<&Pen>,
) {
    let h = size / 2.0;
    let polygon = |points: &[(f64, f64)]| {
        let mut commands: Vec<PathCommand> = points
            .iter()
            .enumerate()
            .map(|(index, &(x, y))| {
                if index == 0 {
                    PathCommand::MoveTo { x, y }
                } else {
                    PathCommand::LineTo { x, y }
                }
            })
            .collect();
        commands.push(PathCommand::Close);
        commands
    };
    match symbol {
        "square" => boxed(
            out,
            Rect {
                x: cx - h,
                y: cy - h,
                w: size,
                h: size,
            },
            fill,
            pen,
        ),
        "circle" => {
            let mut commands = vec![PathCommand::MoveTo { x: cx, y: cy - h }];
            commands.extend(arc(cx, cy, h, 0.0, std::f64::consts::TAU));
            commands.push(PathCommand::Close);
            paint_path(out, commands, fill, pen, FillRule::NonZero);
        }
        "diamond" => paint_path(
            out,
            polygon(&[(cx, cy - h), (cx + h, cy), (cx, cy + h), (cx - h, cy)]),
            fill,
            pen,
            FillRule::NonZero,
        ),
        "triangle" => paint_path(
            out,
            polygon(&[(cx, cy - h), (cx + h, cy + h), (cx - h, cy + h)]),
            fill,
            pen,
            FillRule::NonZero,
        ),
        "dash" => boxed(
            out,
            Rect {
                x: cx - h,
                y: cy - size / 10.0,
                w: size,
                h: size / 5.0,
            },
            fill,
            pen,
        ),
        "dot" => boxed(
            out,
            Rect {
                x: cx - size / 10.0,
                y: cy - size / 10.0,
                w: size / 5.0,
                h: size / 5.0,
            },
            fill,
            pen,
        ),
        "x" | "plus" | "star" => {
            let Some(color) = pen.map(|pen| pen.color).or(fill) else {
                return;
            };
            let mut spec = pen.map(|pen| pen.spec.clone()).unwrap_or(LineSpec {
                color: spec_of(color),
                width_pt: 0.75,
                head_end: None,
                tail_end: None,
                head: None,
                tail: None,
                dash: None,
                cap: Default::default(),
                join: None,
                compound: Default::default(),
            });
            spec.dash = None;
            spec.head = None;
            spec.tail = None;
            let pen = Pen { spec, color };
            let mut strokes = Vec::new();
            if symbol != "plus" {
                strokes.push(((cx - h, cy - h), (cx + h, cy + h)));
                strokes.push(((cx - h, cy + h), (cx + h, cy - h)));
            }
            if symbol != "x" {
                strokes.push(((cx, cy - h), (cx, cy + h)));
            }
            if symbol == "plus" {
                strokes.push(((cx - h, cy), (cx + h, cy)));
            }
            for (from, to) in strokes {
                segment(out, from, to, &pen);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- legend

/// A legend entry: its text, text style and key.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub(crate) text: String,
    pub(crate) style: TextStyle,
    pub(crate) key: Key,
}

/// A legend key.
#[derive(Debug, Clone)]
pub(crate) enum Key {
    /// A box in the series' fill and line.
    Box {
        fill: Option<Rgba>,
        pen: Option<Pen>,
    },
    /// A stretch of the series' line, with its marker.
    Line {
        pen: Option<Pen>,
        marker: Option<Box<MarkerLook>>,
    },
}

/// A resolved marker.
#[derive(Debug, Clone)]
pub(crate) struct MarkerLook {
    pub(crate) symbol: String,
    pub(crate) size: f64,
    pub(crate) fill: Option<Rgba>,
    pub(crate) pen: Option<Pen>,
}

/// A laid-out legend: its default box and each entry's place in it.
pub(crate) struct LaidLegend {
    /// The legend's box where Office would put it.
    pub(crate) rect: Rect,
    cells: Vec<Cell>,
}

/// One legend entry, shaped, with its offset from the legend's corner.
struct Cell {
    dx: f64,
    dy: f64,
    key: Key,
    block: Block,
    key_w: f64,
    key_h: f64,
    spacing: f64,
    h: f64,
}

/// Lays out a legend of `entries` at `position` (`r`, `l`, `t`, `b` or `tr`)
/// inside `inner`: a column at the sides, centred rows at the top and bottom.
pub(crate) fn layout_legend(
    ts: &Typesetter,
    entries: Vec<Entry>,
    position: &str,
    inner: Rect,
) -> Result<LaidLegend> {
    let vertical = matches!(position, "r" | "l" | "tr");
    let max_text = if vertical {
        inner.w * 0.3
    } else {
        inner.w * 0.9
    };
    let pad = entries
        .first()
        .map_or(BASE_TEXT_PT, |entry| entry.style.size)
        * 0.3;
    let mut cells = Vec::with_capacity(entries.len());
    let mut sizes = Vec::with_capacity(entries.len());
    for entry in entries {
        let size = entry.style.size;
        let block = ts.block(
            &[vec![(entry.text.clone(), entry.style.clone())]],
            Some(max_text),
        )?;
        let (key_w, key_h) = match entry.key {
            Key::Box { .. } => (0.6 * size, 0.6 * size),
            Key::Line { .. } => (2.0 * size, 0.6 * size),
        };
        let spacing = 0.3 * size;
        let h = block.height().max(key_h).max(size * LINE_HEIGHT);
        sizes.push((key_w + spacing + block.width(), h, size));
        cells.push(Cell {
            dx: 0.0,
            dy: 0.0,
            key: entry.key,
            block,
            key_w,
            key_h,
            spacing,
            h,
        });
    }
    let (mut width, mut height) = (0.0_f64, 0.0_f64);
    if vertical {
        for (cell, (w, h, _)) in cells.iter_mut().zip(&sizes) {
            cell.dx = pad;
            cell.dy = pad + height;
            height += h;
            width = width.max(*w);
        }
    } else {
        // Rows of entries, wrapped to the chart's width and centred.
        let limit = (inner.w - 2.0 * pad).max(1.0);
        let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
        let mut row_width = 0.0;
        for (index, (w, _, size)) in sizes.iter().enumerate() {
            let space = if rows.last().is_some_and(|row| !row.is_empty()) {
                0.9 * size
            } else {
                0.0
            };
            if row_width + space + w > limit && rows.last().is_some_and(|row| !row.is_empty()) {
                rows.push(Vec::new());
                row_width = 0.0;
            }
            let space = if rows.last().is_some_and(|row| !row.is_empty()) {
                0.9 * size
            } else {
                0.0
            };
            row_width += space + w;
            width = width.max(row_width);
            if let Some(row) = rows.last_mut() {
                row.push(index);
            }
        }
        for row in &rows {
            let total: f64 = row
                .iter()
                .enumerate()
                .map(|(position, index)| {
                    sizes[*index].0
                        + if position > 0 {
                            0.9 * sizes[*index].2
                        } else {
                            0.0
                        }
                })
                .sum();
            let row_h = row.iter().map(|index| sizes[*index].1).fold(0.0, f64::max);
            let mut x = pad + (width - total) / 2.0;
            for (position, index) in row.iter().enumerate() {
                if position > 0 {
                    x += 0.9 * sizes[*index].2;
                }
                cells[*index].dx = x;
                cells[*index].dy = pad + height + (row_h - sizes[*index].1) / 2.0;
                x += sizes[*index].0;
            }
            height += row_h;
        }
    }
    let (w, h) = (width + 2.0 * pad, height + 2.0 * pad);
    let (x, y) = match position {
        "l" => (inner.x, inner.y + (inner.h - h) / 2.0),
        "t" => (inner.x + (inner.w - w) / 2.0, inner.y),
        "b" => (inner.x + (inner.w - w) / 2.0, inner.bottom() - h),
        "tr" => (inner.right() - w, inner.y),
        _ => (inner.right() - w, inner.y + (inner.h - h) / 2.0),
    };
    Ok(LaidLegend {
        rect: Rect { x, y, w, h },
        cells,
    })
}

/// Draws a laid-out legend in `rect`, boxed in `shape`.
pub(crate) fn draw_legend(
    laid: &LaidLegend,
    rect: Rect,
    shape: &Shape,
    theme: &Theme,
    out: &mut Vec<Positioned>,
) -> Result<()> {
    boxed(
        out,
        rect,
        shape.fill(theme, None),
        shape.line(theme, None).as_ref(),
    );
    for cell in &laid.cells {
        let left = rect.x + cell.dx;
        let cy = rect.y + cell.dy + cell.h / 2.0;
        match &cell.key {
            Key::Box { fill, pen } => boxed(
                out,
                Rect {
                    x: left,
                    y: cy - cell.key_h / 2.0,
                    w: cell.key_w,
                    h: cell.key_h,
                },
                *fill,
                pen.as_ref(),
            ),
            Key::Line { pen, marker: look } => {
                if let Some(pen) = pen {
                    segment(out, (left, cy), (left + cell.key_w, cy), pen);
                }
                if let Some(look) = look {
                    marker(
                        out,
                        &look.symbol,
                        look.size,
                        (left + cell.key_w / 2.0, cy),
                        look.fill,
                        look.pen.as_ref(),
                    );
                }
            }
        }
        let text_left = left + cell.key_w + cell.spacing;
        cell.block
            .draw(text_left + cell.block.width() / 2.0, cy, out)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- shapes

/// A slice outline: a wedge for a pie, a ring segment for a doughnut.
pub(crate) fn slice_path(
    cx: f64,
    cy: f64,
    inner: f64,
    outer: f64,
    start: f64,
    end: f64,
) -> (Vec<PathCommand>, FillRule) {
    let full = end - start >= TAU - 1e-9;
    let move_to = |radius: f64, angle: f64| {
        let (x, y) = on_circle(cx, cy, radius, angle);
        PathCommand::MoveTo { x, y }
    };
    let line_to = |radius: f64, angle: f64| {
        let (x, y) = on_circle(cx, cy, radius, angle);
        PathCommand::LineTo { x, y }
    };
    let mut commands = Vec::new();
    if inner <= 0.0 {
        if full {
            commands.push(move_to(outer, start));
        } else {
            commands.push(PathCommand::MoveTo { x: cx, y: cy });
            commands.push(line_to(outer, start));
        }
        commands.extend(arc(cx, cy, outer, start, end));
        commands.push(PathCommand::Close);
        return (commands, FillRule::NonZero);
    }
    commands.push(move_to(outer, start));
    commands.extend(arc(cx, cy, outer, start, end));
    if full {
        commands.push(PathCommand::Close);
        commands.push(move_to(inner, start));
        commands.extend(arc(cx, cy, inner, start, end));
    } else {
        commands.push(line_to(inner, end));
        commands.extend(arc(cx, cy, inner, end, start));
    }
    commands.push(PathCommand::Close);
    (commands, FillRule::EvenOdd)
}

/// A line through `points`, straight or smoothed (Catmull-Rom curves).
pub(crate) fn polyline(points: &[(f64, f64)], smooth: bool) -> Vec<PathCommand> {
    let mut commands = vec![PathCommand::MoveTo {
        x: points[0].0,
        y: points[0].1,
    }];
    if !smooth || points.len() < 3 {
        commands.extend(
            points[1..]
                .iter()
                .map(|&(x, y)| PathCommand::LineTo { x, y }),
        );
        return commands;
    }
    let last = points.len() - 1;
    for index in 0..last {
        let p0 = points[index.saturating_sub(1)];
        let p1 = points[index];
        let p2 = points[index + 1];
        let p3 = points[(index + 2).min(last)];
        commands.push(PathCommand::CubicTo {
            x1: p1.0 + (p2.0 - p0.0) / 6.0,
            y1: p1.1 + (p2.1 - p0.1) / 6.0,
            x2: p2.0 - (p3.0 - p1.0) / 6.0,
            y2: p2.1 - (p3.1 - p1.1) / 6.0,
            x: p2.0,
            y: p2.1,
        });
    }
    commands
}
