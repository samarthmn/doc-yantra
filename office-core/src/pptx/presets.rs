//! The DrawingML preset shapes, read from the ECMA-376 Part 1 table.
//!
//! `presets/presetShapeDefinitions.xml` is Ecma's own file from ECMA-376 Part 1,
//! 5th edition (December 2016), committed byte for byte (see
//! `THIRD_PARTY_NOTICES.md`). It is embedded at build time and parsed once, on
//! first use. Nothing here is drawn by hand: every preset's guides, text
//! rectangle and paths are the table's.
//!
//! Every Ecma edition of the table lists `upDownArrow` twice and has no
//! `upArrow`. `upArrow` is therefore derived from the table's own `downArrow`,
//! mirrored top to bottom (exactly what a `downArrow` with `flipV` draws).
//!
//! One erratum is corrected in code, never in the committed table: `pie`'s
//! text rectangle reads `<rect l="il" t="ir" r="it" b="ib"/>`, its top and
//! right guides swapped (`ir` is a horizontal and `it` a vertical position).
//! It is read as `l="il" t="it" r="ir" b="ib"`, the ellipse's inscribed box,
//! where PowerPoint lays a pie's text.

use crate::oxml::pml::{GeometryCommand, GeometryGuide, GeometryPoint, GeometryRect};
use std::collections::HashMap;
use std::sync::LazyLock;

/// Ecma's preset table, unchanged (UTF-8 with a byte-order mark, CRLF lines).
const TABLE_XML: &str = include_str!("presets/presetShapeDefinitions.xml");

/// One guide (`a:gd`): a name and a DrawingML formula.
pub type Guide = GeometryGuide;

/// One path command; coordinates are guide names or literal numbers.
pub type PathCommand = GeometryCommand;

/// A preset's text rectangle (`a:rect`); each side is a guide name or a number.
pub type TextRect = GeometryRect;

/// How a path is filled (`a:path/@fill`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathFill {
    /// The shape's fill as given.
    Norm,
    /// Not filled.
    None,
    /// The shape's fill, lightened.
    Lighten,
    /// The shape's fill, lightened a little.
    LightenLess,
    /// The shape's fill, darkened.
    Darken,
    /// The shape's fill, darkened a little.
    DarkenLess,
}

impl PathFill {
    /// Parses `a:path/@fill` (absent means `norm`); `None` for an unknown mode.
    pub(crate) fn parse(value: Option<&str>) -> Option<PathFill> {
        Some(match value {
            None | Some("norm") => PathFill::Norm,
            Some("none") => PathFill::None,
            Some("lighten") => PathFill::Lighten,
            Some("lightenLess") => PathFill::LightenLess,
            Some("darken") => PathFill::Darken,
            Some("darkenLess") => PathFill::DarkenLess,
            Some(_) => return None,
        })
    }
}

/// One path of a preset (`a:path`).
#[derive(Debug, Clone)]
pub struct PresetPath {
    /// Path-space width (`@w`); `None` means the shape's own width.
    pub w: Option<i64>,
    /// Path-space height (`@h`); `None` means the shape's own height.
    pub h: Option<i64>,
    /// Fill mode.
    pub fill: PathFill,
    /// Whether the path is stroked with the shape's line.
    pub stroke: bool,
    /// Commands, in order.
    pub commands: Vec<PathCommand>,
}

/// One preset shape definition.
#[derive(Debug, Clone)]
pub struct PresetDef {
    /// Adjust values with their defaults (`a:avLst`).
    pub av: Vec<Guide>,
    /// Guides, evaluated in order after the adjust values (`a:gdLst`).
    pub gd: Vec<Guide>,
    /// Text rectangle; `None` means the whole shape box.
    pub rect: Option<TextRect>,
    /// Paths, in drawing order.
    pub paths: Vec<PresetPath>,
}

struct Table {
    names: Vec<&'static str>,
    defs: HashMap<&'static str, PresetDef>,
}

static TABLE: LazyLock<Table> = LazyLock::new(|| parse_table(TABLE_XML));

/// Returns the preset named `name` (an `ST_ShapeType` value), if the table has it.
pub fn preset(name: &str) -> Option<&'static PresetDef> {
    TABLE.defs.get(name)
}

/// Every preset name, in table order (each name once).
pub fn preset_names() -> impl Iterator<Item = &'static str> {
    TABLE.names.iter().copied()
}

/// Parses the table. A shape whose definition does not parse is left out, so
/// it refuses with `shape_geometry` like any unknown preset (fail closed); an
/// unreadable table leaves every preset out.
fn parse_table(xml: &'static str) -> Table {
    let mut table = Table {
        names: Vec::new(),
        defs: HashMap::new(),
    };
    let xml = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return table;
    };
    for shape in doc
        .root_element()
        .children()
        .filter(|node| node.is_element())
    {
        let name: &'static str = shape.tag_name().name();
        if table.defs.contains_key(name) {
            // The duplicate `upDownArrow` entry is byte-identical; keep the first.
            continue;
        }
        if let Some(def) = parse_def(shape) {
            table.names.push(name);
            table.defs.insert(name, def);
        }
    }
    if !table.defs.contains_key("upArrow")
        && let Some(up) = table.defs.get("downArrow").and_then(mirror_vertically)
    {
        table.names.push("upArrow");
        table.defs.insert("upArrow", up);
    }
    if let Some(pie) = table.defs.get_mut("pie") {
        correct_pie_text_rect(pie);
    }
    table
}

/// The table's `pie` text rectangle swaps its top and right guides
/// (`t="ir" r="it"`); put them back (see the module notes). Any other
/// rectangle is left as the table has it.
fn correct_pie_text_rect(pie: &mut PresetDef) {
    if let Some(rect) = pie.rect.as_mut()
        && [&rect.l, &rect.t, &rect.r, &rect.b] == ["il", "ir", "it", "ib"]
    {
        std::mem::swap(&mut rect.t, &mut rect.r);
    }
}

fn parse_def(shape: roxmltree::Node) -> Option<PresetDef> {
    let mut def = PresetDef {
        av: Vec::new(),
        gd: Vec::new(),
        rect: None,
        paths: Vec::new(),
    };
    for section in shape.children().filter(|node| node.is_element()) {
        match section.tag_name().name() {
            "avLst" => def.av = parse_guides(section)?,
            "gdLst" => def.gd = parse_guides(section)?,
            "rect" => {
                let side = |name| section.attribute(name).map(str::to_string);
                def.rect = Some(TextRect {
                    l: side("l")?,
                    t: side("t")?,
                    r: side("r")?,
                    b: side("b")?,
                });
            }
            "pathLst" => {
                for path in section.children().filter(|node| node.is_element()) {
                    if path.tag_name().name() != "path" {
                        return None;
                    }
                    def.paths.push(parse_path(path)?);
                }
            }
            // Handles and connection sites do not change what is drawn.
            "ahLst" | "cxnLst" => {}
            _ => return None,
        }
    }
    (!def.paths.is_empty()).then_some(def)
}

fn parse_guides(list: roxmltree::Node) -> Option<Vec<Guide>> {
    list.children()
        .filter(|node| node.is_element())
        .map(|gd| {
            (gd.tag_name().name() == "gd").then_some(())?;
            Some(Guide {
                name: gd.attribute("name")?.to_string(),
                formula: gd.attribute("fmla")?.to_string(),
            })
        })
        .collect()
}

fn parse_path(path: roxmltree::Node) -> Option<PresetPath> {
    let size = |name| match path.attribute(name) {
        None => Some(None),
        Some(value) => value.parse::<i64>().ok().map(Some),
    };
    let mut out = PresetPath {
        w: size("w")?,
        h: size("h")?,
        fill: PathFill::parse(path.attribute("fill"))?,
        stroke: !matches!(path.attribute("stroke"), Some("false" | "0")),
        commands: Vec::new(),
    };
    for command in path.children().filter(|node| node.is_element()) {
        let points: Vec<GeometryPoint> = command
            .children()
            .filter(|node| node.is_element() && node.tag_name().name() == "pt")
            .map(|pt| {
                Some(GeometryPoint {
                    x: pt.attribute("x")?.to_string(),
                    y: pt.attribute("y")?.to_string(),
                })
            })
            .collect::<Option<_>>()?;
        let parsed = match (command.tag_name().name(), points.as_slice()) {
            ("moveTo", [point]) => GeometryCommand::Move(point.clone()),
            ("lnTo", [point]) => GeometryCommand::Line(point.clone()),
            ("quadBezTo", [control, end]) => GeometryCommand::Quad(control.clone(), end.clone()),
            ("cubicBezTo", [c1, c2, end]) => {
                GeometryCommand::Cubic(c1.clone(), c2.clone(), end.clone())
            }
            ("arcTo", []) => GeometryCommand::Arc {
                width_radius: command.attribute("wR")?.to_string(),
                height_radius: command.attribute("hR")?.to_string(),
                start_angle: command.attribute("stAng")?.to_string(),
                sweep_angle: command.attribute("swAng")?.to_string(),
            },
            ("close", []) => GeometryCommand::Close,
            _ => return None,
        };
        out.commands.push(parsed);
    }
    Some(out)
}

/// Mirrors a definition top to bottom: every vertical coordinate `y` becomes
/// `b - y` and every arc angle is negated. Returns `None` for a path in its own
/// coordinate space that uses guides (the table has none of those).
fn mirror_vertically(def: &PresetDef) -> Option<PresetDef> {
    let mut gd = def.gd.clone();
    let mut extra: HashMap<String, String> = HashMap::new();
    let mut derived = |prefix: &str, formula: String, token: &str| -> String {
        let name = format!("{prefix}{token}");
        if !extra.contains_key(&name) {
            extra.insert(name.clone(), formula.clone());
            gd.push(Guide {
                name: name.clone(),
                formula,
            });
        }
        name
    };
    let is_number = |token: &str| token.parse::<f64>().is_ok();
    let mut paths = Vec::with_capacity(def.paths.len());
    for path in &def.paths {
        let mut mirror_y = |token: &str| -> Option<String> {
            match (path.h, is_number(token)) {
                (Some(h), true) => Some(format_number(h as f64 - token.parse::<f64>().ok()?)),
                (Some(_), false) => None,
                (None, _) => Some(derived("mirrorY_", format!("+- b 0 {token}"), token)),
            }
        };
        let mut commands = Vec::with_capacity(path.commands.len());
        for command in &path.commands {
            let point = |point: &GeometryPoint,
                         mirror_y: &mut dyn FnMut(&str) -> Option<String>| {
                Some(GeometryPoint {
                    x: point.x.clone(),
                    y: mirror_y(&point.y)?,
                })
            };
            commands.push(match command {
                GeometryCommand::Move(p) => GeometryCommand::Move(point(p, &mut mirror_y)?),
                GeometryCommand::Line(p) => GeometryCommand::Line(point(p, &mut mirror_y)?),
                GeometryCommand::Quad(c, e) => {
                    GeometryCommand::Quad(point(c, &mut mirror_y)?, point(e, &mut mirror_y)?)
                }
                GeometryCommand::Cubic(c1, c2, e) => GeometryCommand::Cubic(
                    point(c1, &mut mirror_y)?,
                    point(c2, &mut mirror_y)?,
                    point(e, &mut mirror_y)?,
                ),
                GeometryCommand::Arc { .. } | GeometryCommand::Close => command.clone(),
            });
        }
        paths.push(PresetPath {
            w: path.w,
            h: path.h,
            fill: path.fill,
            stroke: path.stroke,
            commands,
        });
    }
    // Arc angles flip sign in a mirror; done after the points so the guide
    // closure above is released.
    let mut negated = |token: &str| -> String {
        if let Ok(value) = token.parse::<f64>() {
            format_number(-value)
        } else {
            derived("mirrorAng_", format!("+- 0 0 {token}"), token)
        }
    };
    for path in &mut paths {
        for command in &mut path.commands {
            if let GeometryCommand::Arc {
                start_angle,
                sweep_angle,
                ..
            } = command
            {
                *start_angle = negated(start_angle);
                *sweep_angle = negated(sweep_angle);
            }
        }
    }
    let rect = def.rect.as_ref().map(|rect| TextRect {
        l: rect.l.clone(),
        t: derived("mirrorY_", format!("+- b 0 {}", rect.b), &rect.b),
        r: rect.r.clone(),
        b: derived("mirrorY_", format!("+- b 0 {}", rect.t), &rect.t),
    });
    Some(PresetDef {
        av: def.av.clone(),
        gd,
        rect,
        paths,
    })
}

fn format_number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}
