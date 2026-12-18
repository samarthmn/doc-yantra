//! Shared DrawingML parsing for images (`w:drawing` in WML, `p:pic` in PML),
//! and the part properties (`spPr`, `txPr`) that parts outside a slide carry.
//!
//! Parses only what the profile and later layout need: inline-vs-anchor
//! disposition, extents (EMU), the blip relationship id, source-crop presence,
//! and the `a:graphicData` URI (used to classify charts/diagrams/pictures).
//! Preset-geometry evaluation lives in the pptx task.
//!
//! [`parse_part_props`], [`parse_char_props`] and [`parse_text_body`] read
//! fills, lines, effects and text formatting without resolving them, so the
//! caller (the chart renderer) decides what it draws, leaves out or refuses.

use super::pml::{Fill, FillUnsupported, LineProps, parse_line_props, parse_one_fill};
use super::{A, Node, R, WP, attr, child, children, emu_to_pt, parse_f64, parse_i64};
use crate::UnsupportedCode;

/// Whether a drawing flows inline with text or floats (anchored).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DrawingKind {
    /// `wp:inline` — participates in line layout.
    Inline,
    /// `wp:anchor` — floating; unsupported v1 (surfaced as `AnchoredDrawing`).
    Anchor,
}

/// A parsed `w:drawing` (or DrawingML picture) reference.
#[derive(Debug, Clone)]
pub struct Drawing {
    /// Inline vs anchored disposition.
    pub kind: DrawingKind,
    /// Extent in points `(width, height)`, from `wp:extent` (EMU → pt).
    pub extent_pt: Option<(f64, f64)>,
    /// Exact extent in EMU, retained for deterministic image-variant identity.
    pub extent_emu: Option<(i64, i64)>,
    /// Logical effect margins `(left, top, right, bottom)` around `wp:extent`.
    /// These participate in inline layout without changing the painted image.
    pub effect_extent_pt: [f64; 4],
    /// The image part relationship id (`a:blip @r:embed`), if any.
    pub blip_rel_id: Option<String>,
    /// Relationship id carried by a chart/diagram graphic reference.
    pub graphic_rel_id: Option<String>,
    /// True when a source crop (`a:srcRect`) is present → `ImageCrop`.
    pub cropped: bool,
    /// Source crop in 1/1000-percent units (`left, top, right, bottom`).
    pub crop_units: Option<[i32; 4]>,
    /// Drawing rotation in 1/60000-degree units.
    pub rotation_units: i32,
    /// `a:blip @cstate`, when authored.
    pub compression_state: Option<String>,
    /// Microsoft `a14:useLocalDpi`; `Some(false)` marks Word's export path.
    pub use_local_dpi: Option<bool>,
    /// The `a:graphicData @uri` — distinguishes picture / chart / diagram / ole.
    pub graphic_uri: Option<String>,
}

/// The DrawingML picture graphic-data URI.
pub const URI_PICTURE: &str = "http://schemas.openxmlformats.org/drawingml/2006/picture";
/// The chart graphic-data URI.
pub const URI_CHART: &str = "http://schemas.openxmlformats.org/drawingml/2006/chart";
/// The SmartArt/diagram graphic-data URI.
pub const URI_DIAGRAM: &str = "http://schemas.openxmlformats.org/drawingml/2006/diagram";

impl Drawing {
    /// Parses a `w:drawing` element into a [`Drawing`] model. Never errors —
    /// missing sub-parts leave their fields `None`; the profile/layout decide
    /// what is in-envelope.
    pub fn parse_w_drawing(node: Node) -> Drawing {
        let (kind, container) = if let Some(inline) = children(node).find(|c| is_wp(*c, "inline")) {
            (DrawingKind::Inline, Some(inline))
        } else if let Some(anchor) = children(node).find(|c| is_wp(*c, "anchor")) {
            (DrawingKind::Anchor, Some(anchor))
        } else {
            (DrawingKind::Inline, None)
        };

        let mut extent_pt = None;
        let mut extent_emu = None;
        let mut effect_extent_pt = [0.0; 4];
        let mut blip_rel_id = None;
        let mut graphic_rel_id = None;
        let mut cropped = false;
        let mut crop_units = None;
        let mut rotation_units = 0;
        let mut compression_state = None;
        let mut use_local_dpi = None;
        let mut graphic_uri = None;

        if let Some(container) = container {
            if let Some(ext) = children(container).find(|c| is_wp(*c, "extent")) {
                let cx = parse_i64(attr(ext, WP, "cx").or_else(|| attr(ext, A, "cx")));
                let cy = parse_i64(attr(ext, WP, "cy").or_else(|| attr(ext, A, "cy")));
                if let (Some(cx), Some(cy)) = (cx, cy) {
                    extent_pt = Some((emu_to_pt(cx), emu_to_pt(cy)));
                    extent_emu = Some((cx, cy));
                }
            }
            if let Some(ext) = children(container).find(|c| is_wp(*c, "effectExtent")) {
                effect_extent_pt = ["l", "t", "r", "b"].map(|name| {
                    parse_i64(attr(ext, WP, name))
                        .map(emu_to_pt)
                        .unwrap_or(0.0)
                        .max(0.0)
                });
            }
            for d in container.descendants() {
                if super::is(d, A, "graphicData") {
                    graphic_uri = attr(d, A, "uri").map(str::to_string);
                }
                if super::is(d, A, "blip") {
                    blip_rel_id = attr(d, R, "embed").map(str::to_string);
                    compression_state = d.attribute("cstate").map(str::to_string);
                }
                if d.tag_name().namespace() == Some(URI_CHART) && d.tag_name().name() == "chart" {
                    graphic_rel_id = attr(d, R, "id").map(str::to_string);
                }
                if d.tag_name().namespace() == Some(URI_DIAGRAM) && d.tag_name().name() == "relIds"
                {
                    graphic_rel_id = attr(d, R, "dm").map(str::to_string);
                }
                if super::is(d, A, "srcRect") {
                    cropped = true;
                    crop_units = Some([
                        d.attribute("l").and_then(|v| v.parse().ok()).unwrap_or(0),
                        d.attribute("t").and_then(|v| v.parse().ok()).unwrap_or(0),
                        d.attribute("r").and_then(|v| v.parse().ok()).unwrap_or(0),
                        d.attribute("b").and_then(|v| v.parse().ok()).unwrap_or(0),
                    ]);
                }
                if super::is(d, A, "xfrm") {
                    rotation_units = d.attribute("rot").and_then(|v| v.parse().ok()).unwrap_or(0);
                }
                if d.tag_name().name() == "useLocalDpi" {
                    use_local_dpi = d.attribute("val").map(|value| value != "0");
                }
            }
        }

        Drawing {
            kind,
            extent_pt,
            extent_emu,
            effect_extent_pt,
            blip_rel_id,
            graphic_rel_id,
            cropped,
            crop_units,
            rotation_units,
            compression_state,
            use_local_dpi,
            graphic_uri,
        }
    }
}

fn is_wp(node: Node, local: &str) -> bool {
    super::is(node, WP, local)
}

/// The visual properties of a DrawingML part (`c:spPr` and the like): one
/// fill, one line, the effects it applies and its geometry. Values stay
/// unresolved; a missing element means the part's automatic look.
#[derive(Debug, Clone, Default)]
pub struct PartProps {
    /// The fill, if one is set. A fill that does not parse is
    /// [`Fill::Unsupported`].
    pub fill: Option<Fill>,
    /// The element name of the fill (`a:gradFill`, …), if one is set.
    pub fill_element: Option<String>,
    /// The `a:ln` element, if set.
    pub line: Option<LineProps>,
    /// Visible effects, as `a:` names (`a:outerShdw`, `a:glow`, `a:sp3d`, …).
    /// An empty `a:effectLst` adds nothing.
    pub effects: Vec<String>,
    /// A geometry other than a rectangle (`a:prstGeom/@prst`, or `custGeom`).
    pub geometry: Option<String>,
}

/// Reads an `spPr`-style element: its fill, line, effects and geometry.
pub fn parse_part_props(node: Node) -> PartProps {
    let mut props = PartProps::default();
    for c in children(node).filter(|c| c.tag_name().namespace() == Some(A)) {
        let name = c.tag_name().name();
        match name {
            "noFill" | "solidFill" | "gradFill" | "pattFill" | "blipFill" | "grpFill" => {
                if props.fill.is_none() {
                    props.fill = Some(if name == "grpFill" {
                        Fill::Unsupported(FillUnsupported {
                            code: UnsupportedCode::InvalidFill,
                            detail: "a:grpFill".to_string(),
                        })
                    } else {
                        parse_one_fill(c).unwrap_or_else(Fill::Unsupported)
                    });
                    props.fill_element = Some(format!("a:{name}"));
                }
            }
            "ln" => props.line = Some(parse_line_props(c)),
            "effectLst" => props
                .effects
                .extend(children(c).map(|effect| format!("a:{}", effect.tag_name().name()))),
            "effectDag" => {
                if children(c).next().is_some() {
                    props.effects.push("a:effectDag".to_string());
                }
            }
            "scene3d" => {
                let flat = child(c, A, "camera").is_none_or(|camera| {
                    attr(camera, A, "prst") == Some("orthographicFront")
                        && child(camera, A, "rot").is_none()
                });
                if !flat {
                    props.effects.push("a:scene3d".to_string());
                }
            }
            "sp3d" => {
                let raised = ["extrusionH", "contourW"]
                    .into_iter()
                    .any(|name| parse_f64(attr(c, A, name)).is_some_and(|value| value != 0.0))
                    || child(c, A, "bevelT").is_some()
                    || child(c, A, "bevelB").is_some();
                if raised {
                    props.effects.push("a:sp3d".to_string());
                }
            }
            "prstGeom" => {
                if let Some(preset) = attr(c, A, "prst").filter(|preset| *preset != "rect") {
                    props.geometry = Some(preset.to_string());
                }
            }
            "custGeom" => props.geometry = Some("custGeom".to_string()),
            _ => {}
        }
    }
    props
}

/// The character properties of one DrawingML text level (`a:defRPr`,
/// `a:rPr`), unresolved.
#[derive(Debug, Clone, Default)]
pub struct CharProps {
    /// Size in points (`@sz` is in hundredths of a point).
    pub size_pt: Option<f64>,
    /// `@b`.
    pub bold: Option<bool>,
    /// `@i`.
    pub italic: Option<bool>,
    /// The text fill (`a:solidFill`, `a:noFill`, …), with its element name.
    pub fill: Option<(String, Option<super::pml::ColorSpec>)>,
    /// `a:latin/@typeface`; theme references such as `+mn-lt` stay unresolved.
    pub typeface: Option<String>,
    /// `@u` (`none`, `sng`, `dbl`, …).
    pub underline: Option<String>,
    /// `@strike` (`noStrike`, `sngStrike`, `dblStrike`).
    pub strike: Option<String>,
    /// Visible properties outside what is drawn, as names (`@baseline`,
    /// `a:ln`, `a:effectLst`, …).
    pub unsupported: Vec<String>,
}

impl CharProps {
    /// These properties over `base`: each one set here wins.
    pub fn over(&self, base: &CharProps) -> CharProps {
        let mut unsupported = base.unsupported.clone();
        for name in &self.unsupported {
            if !unsupported.contains(name) {
                unsupported.push(name.clone());
            }
        }
        CharProps {
            size_pt: self.size_pt.or(base.size_pt),
            bold: self.bold.or(base.bold),
            italic: self.italic.or(base.italic),
            fill: self.fill.clone().or_else(|| base.fill.clone()),
            typeface: self.typeface.clone().or_else(|| base.typeface.clone()),
            underline: self.underline.clone().or_else(|| base.underline.clone()),
            strike: self.strike.clone().or_else(|| base.strike.clone()),
            unsupported,
        }
    }
}

/// Reads one `a:defRPr` / `a:rPr` / `a:endParaRPr` element.
pub fn parse_char_props(node: Node) -> CharProps {
    let toggle = |name| attr(node, A, name).map(|value| matches!(value, "1" | "true" | "on"));
    let mut props = CharProps {
        size_pt: parse_f64(attr(node, A, "sz"))
            .filter(|size| size.is_finite() && *size > 0.0)
            .map(|size| size / 100.0),
        bold: toggle("b"),
        italic: toggle("i"),
        underline: attr(node, A, "u").map(str::to_string),
        strike: attr(node, A, "strike").map(str::to_string),
        ..CharProps::default()
    };
    for name in ["baseline", "spc"] {
        if parse_f64(attr(node, A, name)).is_some_and(|value| value != 0.0) {
            props.unsupported.push(format!("@{name}"));
        }
    }
    if attr(node, A, "cap").is_some_and(|cap| cap != "none") {
        props.unsupported.push("@cap".to_string());
    }
    for c in children(node).filter(|c| c.tag_name().namespace() == Some(A)) {
        let name = c.tag_name().name();
        match name {
            "noFill" | "solidFill" | "gradFill" | "pattFill" | "blipFill" | "grpFill" => {
                if props.fill.is_none() {
                    let color = (name == "solidFill")
                        .then(|| super::pml::color_from_solid(c))
                        .flatten();
                    props.fill = Some((format!("a:{name}"), color));
                }
            }
            "latin" => {
                props.typeface = attr(c, A, "typeface")
                    .filter(|typeface| !typeface.is_empty())
                    .map(str::to_string);
            }
            "ln" => {
                let visible = children(c).any(|fill| {
                    matches!(
                        fill.tag_name().name(),
                        "solidFill" | "gradFill" | "pattFill"
                    )
                });
                if visible {
                    props.unsupported.push("a:ln".to_string());
                }
            }
            "effectLst" | "effectDag" => {
                if children(c).next().is_some() {
                    props.unsupported.push(format!("a:{name}"));
                }
            }
            "highlight" => props.unsupported.push("a:highlight".to_string()),
            _ => {}
        }
    }
    props
}

/// The `a:bodyPr` settings that change where text is drawn.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BodyProps {
    /// `@rot` in degrees (clockwise); `None` when absent or automatic
    /// (`-60000000`).
    pub rotation_deg: Option<f64>,
    /// `@vert`, when it is not `horz`.
    pub vertical: Option<String>,
}

/// Reads an `a:bodyPr` element.
pub fn parse_body_props(node: Node) -> BodyProps {
    BodyProps {
        rotation_deg: parse_f64(attr(node, A, "rot"))
            .filter(|rot| rot.is_finite() && *rot != -60_000_000.0)
            .map(|rot| rot / 60_000.0),
        vertical: attr(node, A, "vert")
            .filter(|vert| *vert != "horz")
            .map(str::to_string),
    }
}

/// One paragraph of a DrawingML text body: its default character properties
/// and its runs. A line break is a run whose text is `"\n"`.
#[derive(Debug, Clone, Default)]
pub struct TextParagraphProps {
    /// `a:pPr/a:defRPr`.
    pub defaults: CharProps,
    /// The runs (`a:r`, `a:fld`, `a:br`) with their `a:rPr`.
    pub runs: Vec<(String, CharProps)>,
}

/// A DrawingML text body as charts store it (`c:txPr`, `c:rich`).
#[derive(Debug, Clone, Default)]
pub struct TextBodyProps {
    /// `a:bodyPr`.
    pub body: BodyProps,
    /// The level-one list style's `a:defRPr`, then the first paragraph's
    /// `a:pPr/a:defRPr` over it.
    pub defaults: CharProps,
    /// The paragraphs, in order.
    pub paragraphs: Vec<TextParagraphProps>,
}

/// Reads a `c:txPr` / `c:rich` element.
pub fn parse_text_body(node: Node) -> TextBodyProps {
    let body = child(node, A, "bodyPr")
        .map(parse_body_props)
        .unwrap_or_default();
    let list_defaults = child(node, A, "lstStyle")
        .and_then(|list| child(list, A, "lvl1pPr"))
        .and_then(|level| child(level, A, "defRPr"))
        .map(parse_char_props)
        .unwrap_or_default();
    let mut paragraphs = Vec::new();
    for paragraph in children(node).filter(|c| super::is(*c, A, "p")) {
        let defaults = child(paragraph, A, "pPr")
            .and_then(|ppr| child(ppr, A, "defRPr"))
            .map(parse_char_props)
            .unwrap_or_default()
            .over(&list_defaults);
        let mut runs = Vec::new();
        for run in children(paragraph) {
            match run.tag_name().name() {
                "r" | "fld" => {
                    let text = child(run, A, "t")
                        .and_then(|text| text.text())
                        .unwrap_or_default()
                        .to_string();
                    let props = child(run, A, "rPr")
                        .map(parse_char_props)
                        .unwrap_or_default();
                    runs.push((text, props));
                }
                "br" => runs.push((
                    "\n".to_string(),
                    child(run, A, "rPr")
                        .map(parse_char_props)
                        .unwrap_or_default(),
                )),
                _ => {}
            }
        }
        paragraphs.push(TextParagraphProps { defaults, runs });
    }
    let defaults = paragraphs
        .first()
        .map(|paragraph| paragraph.defaults.clone())
        .unwrap_or(list_defaults);
    TextBodyProps {
        body,
        defaults,
        paragraphs,
    }
}
