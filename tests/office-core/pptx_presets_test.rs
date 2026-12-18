//! DK-20: every PowerPoint preset shape drawn from the ECMA-376 table, with
//! line styles, line ends, `p:style` theme references, soft-effect warnings,
//! picture frames and shape links.

use office_core::layout::{Item, LinkTarget, Page, PathCommand, PathPaint};
use office_core::oxml::pml::{GeometryGuide, PresetGeometry, ShapeProps, Xfrm};
use office_core::pptx::geometry::{ShapeOutline, evaluate_shape};
use office_core::pptx::presets::{PathFill, preset, preset_names};
use office_core::pptx::{PptxDoc, render_pptx};
use office_core::testkit::{one_shape_pptx, one_shape_pptx_with, preset_sp};
use office_core::{ConvertOptions, OfficeError, OfficeFormat, convert, profile};
use sha2::{Digest, Sha256};

/// `ST_ShapeType` in ECMA-376 Part 1 (5th edition), `dml-main.xsd`.
const SHAPE_TYPES: [&str; 187] = [
    "line",
    "lineInv",
    "triangle",
    "rtTriangle",
    "rect",
    "diamond",
    "parallelogram",
    "trapezoid",
    "nonIsoscelesTrapezoid",
    "pentagon",
    "hexagon",
    "heptagon",
    "octagon",
    "decagon",
    "dodecagon",
    "star4",
    "star5",
    "star6",
    "star7",
    "star8",
    "star10",
    "star12",
    "star16",
    "star24",
    "star32",
    "roundRect",
    "round1Rect",
    "round2SameRect",
    "round2DiagRect",
    "snipRoundRect",
    "snip1Rect",
    "snip2SameRect",
    "snip2DiagRect",
    "plaque",
    "ellipse",
    "teardrop",
    "homePlate",
    "chevron",
    "pieWedge",
    "pie",
    "blockArc",
    "donut",
    "noSmoking",
    "rightArrow",
    "leftArrow",
    "upArrow",
    "downArrow",
    "stripedRightArrow",
    "notchedRightArrow",
    "bentUpArrow",
    "leftRightArrow",
    "upDownArrow",
    "leftUpArrow",
    "leftRightUpArrow",
    "quadArrow",
    "leftArrowCallout",
    "rightArrowCallout",
    "upArrowCallout",
    "downArrowCallout",
    "leftRightArrowCallout",
    "upDownArrowCallout",
    "quadArrowCallout",
    "bentArrow",
    "uturnArrow",
    "circularArrow",
    "leftCircularArrow",
    "leftRightCircularArrow",
    "curvedRightArrow",
    "curvedLeftArrow",
    "curvedUpArrow",
    "curvedDownArrow",
    "swooshArrow",
    "cube",
    "can",
    "lightningBolt",
    "heart",
    "sun",
    "moon",
    "smileyFace",
    "irregularSeal1",
    "irregularSeal2",
    "foldedCorner",
    "bevel",
    "frame",
    "halfFrame",
    "corner",
    "diagStripe",
    "chord",
    "arc",
    "leftBracket",
    "rightBracket",
    "leftBrace",
    "rightBrace",
    "bracketPair",
    "bracePair",
    "straightConnector1",
    "bentConnector2",
    "bentConnector3",
    "bentConnector4",
    "bentConnector5",
    "curvedConnector2",
    "curvedConnector3",
    "curvedConnector4",
    "curvedConnector5",
    "callout1",
    "callout2",
    "callout3",
    "accentCallout1",
    "accentCallout2",
    "accentCallout3",
    "borderCallout1",
    "borderCallout2",
    "borderCallout3",
    "accentBorderCallout1",
    "accentBorderCallout2",
    "accentBorderCallout3",
    "wedgeRectCallout",
    "wedgeRoundRectCallout",
    "wedgeEllipseCallout",
    "cloudCallout",
    "cloud",
    "ribbon",
    "ribbon2",
    "ellipseRibbon",
    "ellipseRibbon2",
    "leftRightRibbon",
    "verticalScroll",
    "horizontalScroll",
    "wave",
    "doubleWave",
    "plus",
    "flowChartProcess",
    "flowChartDecision",
    "flowChartInputOutput",
    "flowChartPredefinedProcess",
    "flowChartInternalStorage",
    "flowChartDocument",
    "flowChartMultidocument",
    "flowChartTerminator",
    "flowChartPreparation",
    "flowChartManualInput",
    "flowChartManualOperation",
    "flowChartConnector",
    "flowChartPunchedCard",
    "flowChartPunchedTape",
    "flowChartSummingJunction",
    "flowChartOr",
    "flowChartCollate",
    "flowChartSort",
    "flowChartExtract",
    "flowChartMerge",
    "flowChartOfflineStorage",
    "flowChartOnlineStorage",
    "flowChartMagneticTape",
    "flowChartMagneticDisk",
    "flowChartMagneticDrum",
    "flowChartDisplay",
    "flowChartDelay",
    "flowChartAlternateProcess",
    "flowChartOffpageConnector",
    "actionButtonBlank",
    "actionButtonHome",
    "actionButtonHelp",
    "actionButtonInformation",
    "actionButtonForwardNext",
    "actionButtonBackPrevious",
    "actionButtonEnd",
    "actionButtonBeginning",
    "actionButtonReturn",
    "actionButtonDocument",
    "actionButtonSound",
    "actionButtonMovie",
    "gear6",
    "gear9",
    "funnel",
    "mathPlus",
    "mathMinus",
    "mathMultiply",
    "mathDivide",
    "mathEqual",
    "mathNotEqual",
    "cornerTabs",
    "squareTabs",
    "plaqueTabs",
    "chartX",
    "chartStar",
    "chartPlus",
];

/// The 100 × 100 pt box most shapes here use, in EMU.
const BOX: (i64, i64, i64, i64) = (1_270_000, 1_270_000, 1_270_000, 1_270_000);
const SOLID_AND_LINE: &str = r#"<a:solidFill><a:srgbClr val="4472C4"/></a:solidFill><a:ln w="12700"><a:solidFill><a:srgbClr val="1F3864"/></a:solidFill></a:ln>"#;
const LINK_REL: &str = r#"<Relationship Id="rIdLink" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com" TargetMode="External"/>"#;
const FILE_REL: &str = r#"<Relationship Id="rIdLink" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="file:///C:/private/notes.txt" TargetMode="External"/>"#;

fn opts() -> ConvertOptions {
    ConvertOptions::default()
}

fn outline_with(name: &str, w: f64, h: f64, adjustments: &[(&str, i64)]) -> ShapeOutline {
    let props = ShapeProps {
        preset: Some(PresetGeometry {
            name: name.to_string(),
            adjustments: adjustments
                .iter()
                .map(|(guide, value)| GeometryGuide {
                    name: guide.to_string(),
                    formula: format!("val {value}"),
                })
                .collect(),
        }),
        ..ShapeProps::default()
    };
    let xfrm = Xfrm {
        w_pt: w,
        h_pt: h,
        present: true,
        ..Xfrm::default()
    };
    evaluate_shape(&props, xfrm).unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn outline(name: &str, w: f64, h: f64) -> ShapeOutline {
    outline_with(name, w, h, &[])
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-3
}

fn end_point(command: &PathCommand) -> Option<(f64, f64)> {
    match *command {
        PathCommand::MoveTo { x, y } | PathCommand::LineTo { x, y } => Some((x, y)),
        PathCommand::CubicTo { x, y, .. } => Some((x, y)),
        PathCommand::Close => None,
    }
}

/// Points along every segment (each cubic sampled 64 times).
fn curve_samples(commands: &[PathCommand]) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut current = (0.0, 0.0);
    for command in commands {
        match *command {
            PathCommand::MoveTo { x, y } | PathCommand::LineTo { x, y } => {
                current = (x, y);
                out.push(current);
            }
            PathCommand::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                for step in 1..=64 {
                    let t = f64::from(step) / 64.0;
                    let m = 1.0 - t;
                    out.push((
                        m * m * m * current.0
                            + 3.0 * m * m * t * x1
                            + 3.0 * m * t * t * x2
                            + t * t * t * x,
                        m * m * m * current.1
                            + 3.0 * m * m * t * y1
                            + 3.0 * m * t * t * y2
                            + t * t * t * y,
                    ));
                }
                current = (x, y);
            }
            PathCommand::Close => {}
        }
    }
    out
}

/// Every segment end point of every subpath.
fn end_points(outline: &ShapeOutline) -> Vec<(f64, f64)> {
    outline
        .contours()
        .flat_map(|contour| contour.commands.iter().filter_map(end_point))
        .collect()
}

/// One closed four-corner rectangle and nothing else.
fn is_plain_box(outline: &ShapeOutline, w: f64, h: f64) -> bool {
    let contours: Vec<_> = outline.contours().collect();
    contours.len() == 1
        && contours[0].closed
        && contours[0].points.iter().all(|point| {
            (near(point.x, 0.0) || near(point.x, w)) && (near(point.y, 0.0) || near(point.y, h))
        })
}

fn render(bytes: &[u8]) -> Page {
    let doc = PptxDoc::open(bytes, &opts()).expect("open deck");
    let (mut laid, _) = render_pptx(&doc).expect("render deck");
    laid.pages.remove(0)
}

/// Every vector path on a page, flattened out of groups, at absolute offsets.
fn page_paths(page: &Page) -> Vec<(f64, f64, Vec<PathCommand>, PathPaint)> {
    fn walk(x: f64, y: f64, item: &Item, out: &mut Vec<(f64, f64, Vec<PathCommand>, PathPaint)>) {
        match item {
            Item::Path { commands, paint } => out.push((x, y, commands.clone(), paint.clone())),
            Item::Transform { item, .. } => walk(x, y, item, out),
            Item::Clip { items, .. } | Item::Styled { items, .. } => {
                for child in items {
                    walk(x + child.x_pt, y + child.y_pt, &child.item, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for positioned in &page.items {
        walk(positioned.x_pt, positioned.y_pt, &positioned.item, &mut out);
    }
    out
}

fn rgb(paint_color: Option<office_core::oxml::Rgba>) -> Option<(u8, u8, u8)> {
    paint_color.map(|color| (color.r, color.g, color.b))
}

fn inflated_streams(pdf: &[u8]) -> String {
    let find = |from: usize, needle: &[u8]| {
        pdf[from..]
            .windows(needle.len())
            .position(|window| window == needle)
            .map(|position| position + from)
    };
    let mut out = String::new();
    let mut cursor = 0;
    while let Some(start) = find(cursor, b"stream") {
        let data_start = match pdf.get(start + 6) {
            Some(b'\r') => start + 8,
            Some(b'\n') => start + 7,
            _ => start + 6,
        };
        let Some(end) = find(data_start, b"endstream") else {
            break;
        };
        if let Ok(inflated) = miniz_oxide::inflate::decompress_to_vec_zlib(&pdf[data_start..end]) {
            out.push_str(&String::from_utf8_lossy(&inflated));
            out.push('\n');
        }
        cursor = end + 9;
    }
    out
}

/// Profile, convert and a direct render all refuse with `expected`.
fn assert_refused(bytes: &[u8], expected: &str) -> String {
    let detail = assert_profile_and_convert_refuse(bytes, expected);
    let doc = PptxDoc::open(bytes, &opts()).expect("open deck");
    let direct = render_pptx(&doc).unwrap_err();
    let OfficeError::Unsupported { code, .. } = direct else {
        panic!("direct render did not refuse typed: {direct:?}");
    };
    assert_eq!(serde_json::to_value(code).unwrap(), expected);
    detail
}

/// Profile and convert both refuse with `expected`; returns the detail.
fn assert_profile_and_convert_refuse(bytes: &[u8], expected: &str) -> String {
    let prof = profile(bytes, OfficeFormat::Pptx).expect("profile");
    assert!(!prof.supported, "profile accepted a {expected} deck");
    let first = prof.reasons.first().expect("a reason");
    assert_eq!(serde_json::to_value(first.code).unwrap(), expected);
    let error = convert(bytes, OfficeFormat::Pptx, &opts()).unwrap_err();
    let OfficeError::Unsupported { code, detail } = error else {
        panic!("convert did not refuse typed: {error:?}");
    };
    assert_eq!(serde_json::to_value(code).unwrap(), expected);
    assert_eq!(detail, first.detail);
    detail
}

#[test]
fn ecma_table_has_every_shape_type() {
    let names: Vec<&str> = preset_names().collect();
    assert_eq!(names.len(), 187);
    for name in SHAPE_TYPES {
        let def = preset(name).unwrap_or_else(|| panic!("{name} is missing from the table"));
        assert!(!def.paths.is_empty(), "{name} has no path");
    }
    for name in &names {
        assert!(SHAPE_TYPES.contains(name), "{name} is not an ST_ShapeType");
    }
}

#[test]
fn ecma_table_is_committed_unchanged() {
    let table = include_bytes!("../../office-core/src/pptx/presets/presetShapeDefinitions.xml");
    let digest = Sha256::digest(table);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(
        hex,
        "2f7c868d857c1e3c4b5a6068759fe0e07d77ad58377a6618d1b02ba3507b6939"
    );
}

#[test]
fn every_preset_converts() {
    // Each preset evaluates to something drawable on its own...
    for name in SHAPE_TYPES {
        let shape = outline(name, 120.0, 80.0);
        assert!(
            shape.contours().any(|contour| contour.commands.len() > 1),
            "{name} has no drawable subpath"
        );
    }
    // ...and all 187 on one slide (a 17 × 11 grid) profile, convert and draw.
    let shapes: String = SHAPE_TYPES
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let (col, row) = ((index % 17) as i64, (index / 17) as i64);
            let frame = (
                100_000 + col * 530_000,
                100_000 + row * 600_000,
                450_000,
                450_000,
            );
            preset_sp(index as u32 + 2, name, frame, SOLID_AND_LINE, "", "")
        })
        .collect();
    let bytes = one_shape_pptx(&shapes);
    let prof = profile(&bytes, OfficeFormat::Pptx).expect("profile");
    assert!(prof.supported, "{:?}", prof.reasons);
    assert_eq!(prof.stats.shapes, 187);
    let output = convert(&bytes, OfficeFormat::Pptx, &opts()).expect("convert");
    assert_eq!(output.page_count, 1);
    assert!(page_paths(&render(&bytes)).len() >= 187);
}

#[test]
fn bent_connector2_is_an_l() {
    let shape = outline("bentConnector2", 100.0, 50.0);
    let contours: Vec<_> = shape.contours().collect();
    assert_eq!(contours.len(), 1);
    assert!(!contours[0].closed);
    assert_eq!(
        contours[0].commands,
        vec![
            PathCommand::MoveTo { x: 0.0, y: 0.0 },
            PathCommand::LineTo { x: 100.0, y: 0.0 },
            PathCommand::LineTo { x: 100.0, y: 50.0 },
        ]
    );
}

#[test]
fn up_arrow_points_up() {
    let points = end_points(&outline("upArrow", 60.0, 100.0));
    let top: Vec<_> = points.iter().filter(|point| near(point.1, 0.0)).collect();
    assert_eq!(top.len(), 1, "one tip at the top: {points:?}");
    assert!(near(top[0].0, 30.0));
    let mut bottom: Vec<f64> = points
        .iter()
        .filter(|point| near(point.1, 100.0))
        .map(|point| point.0)
        .collect();
    bottom.sort_by(f64::total_cmp);
    assert!(bottom.len() == 2 && near(bottom[0], 15.0) && near(bottom[1], 45.0));
}

#[test]
fn down_arrow_points_down() {
    let points = end_points(&outline("downArrow", 60.0, 100.0));
    let bottom: Vec<_> = points.iter().filter(|point| near(point.1, 100.0)).collect();
    assert_eq!(bottom.len(), 1, "one tip at the bottom: {points:?}");
    assert!(near(bottom[0].0, 30.0));
    let mut top: Vec<f64> = points
        .iter()
        .filter(|point| near(point.1, 0.0))
        .map(|point| point.0)
        .collect();
    top.sort_by(f64::total_cmp);
    assert!(top.len() == 2 && near(top[0], 15.0) && near(top[1], 45.0));
}

#[test]
fn pie_default_angles() {
    // adj1 = 0°, adj2 = 270°: clockwise from the right through the bottom and
    // the left to the top, then back to the center.
    let shape = outline("pie", 100.0, 100.0);
    let contours: Vec<_> = shape.contours().collect();
    assert_eq!(contours.len(), 1);
    let commands = &contours[0].commands;
    assert_eq!(end_point(&commands[0]), Some((100.0, 50.0)));
    let ends: Vec<(f64, f64)> = commands.iter().filter_map(end_point).collect();
    let at = |x: f64, y: f64| ends.iter().position(|p| near(p.0, x) && near(p.1, y));
    let (bottom, left, top, center) = (
        at(50.0, 100.0).expect("passes the bottom"),
        at(0.0, 50.0).expect("passes the left"),
        at(50.0, 0.0).expect("ends at the top"),
        at(50.0, 50.0).expect("returns to the center"),
    );
    assert!(bottom < left && left < top && top < center);
    assert_eq!(center, ends.len() - 1);
    assert!(contours[0].closed);
}

#[test]
fn chord_and_arc_default_angles() {
    // chord: 45° to 270° clockwise, closed by the straight chord.
    let chord = outline("chord", 100.0, 100.0);
    let contour = chord.contours().next().unwrap();
    let ends: Vec<(f64, f64)> = contour.commands.iter().filter_map(end_point).collect();
    let diagonal = 50.0 + 50.0 * std::f64::consts::FRAC_1_SQRT_2;
    assert!(near(ends[0].0, diagonal) && near(ends[0].1, diagonal));
    let last = ends[ends.len() - 1];
    assert!(near(last.0, 50.0) && near(last.1, 0.0));
    // Clockwise, so the arc runs through the left of the circle.
    let leftmost = curve_samples(&contour.commands)
        .into_iter()
        .fold(f64::INFINITY, |left, point| left.min(point.0));
    assert!(
        near(leftmost.max(0.0), 0.0) && leftmost > -0.01,
        "{leftmost}"
    );
    assert!(contour.closed);

    // arc: 270° to 0°, a quarter from the top to the right, open.
    let arc = outline("arc", 100.0, 100.0);
    let stroked: Vec<_> = arc.paths.iter().filter(|path| path.stroke).collect();
    assert_eq!(stroked.len(), 1);
    let contour = &stroked[0].contours[0];
    assert!(!contour.closed);
    let ends: Vec<(f64, f64)> = contour.commands.iter().filter_map(end_point).collect();
    assert!(near(ends[0].0, 50.0) && near(ends[0].1, 0.0));
    let last = ends[ends.len() - 1];
    assert!(near(last.0, 100.0) && near(last.1, 50.0));
}

#[test]
fn wedge_rect_callout_tail() {
    // The defaults put the tail tip at (hc - 20.833 % w, vc + 62.5 % h).
    for shape in [
        outline("wedgeRectCallout", 100.0, 100.0),
        outline_with(
            "wedgeRectCallout",
            100.0,
            100.0,
            &[("adj1", -20833), ("adj2", 62500)],
        ),
    ] {
        let points = end_points(&shape);
        assert!(
            points.iter().any(|p| near(p.0, 29.167) && near(p.1, 112.5)),
            "{points:?}"
        );
    }
}

fn assert_callouts_are_not_plain_boxes(names: &[&str]) {
    for name in names {
        let shape = outline(name, 100.0, 60.0);
        assert!(
            !is_plain_box(&shape, 100.0, 60.0),
            "{name} drew a plain box"
        );
    }
}

#[test]
fn wedge_callouts_are_not_plain_boxes() {
    assert_callouts_are_not_plain_boxes(&[
        "wedgeRectCallout",
        "wedgeRoundRectCallout",
        "wedgeEllipseCallout",
    ]);
}

#[test]
fn border_callouts_are_not_plain_boxes() {
    assert_callouts_are_not_plain_boxes(&[
        "borderCallout1",
        "borderCallout2",
        "borderCallout3",
        "accentBorderCallout1",
        "accentBorderCallout2",
        "accentBorderCallout3",
    ]);
}

#[test]
fn accent_callouts_are_not_plain_boxes() {
    assert_callouts_are_not_plain_boxes(&["accentCallout1", "accentCallout2", "accentCallout3"]);
}

#[test]
fn plain_callouts_are_not_plain_boxes() {
    assert_callouts_are_not_plain_boxes(&["callout1", "callout2", "callout3"]);
}

#[test]
fn cloud_callout_is_not_a_plain_box() {
    assert_callouts_are_not_plain_boxes(&["cloudCallout"]);
}

fn connector(ends: &str) -> String {
    format!(
        r#"<p:cxnSp><p:nvCxnSpPr><p:cNvPr id="2" name="Connector 2"/><p:cNvCxnSpPr/><p:nvPr/></p:nvCxnSpPr><p:spPr><a:xfrm><a:off x="1270000" y="1270000"/><a:ext cx="2540000" cy="0"/></a:xfrm><a:prstGeom prst="straightConnector1"><a:avLst/></a:prstGeom><a:ln w="12700"><a:solidFill><a:srgbClr val="000000"/></a:solidFill>{ends}</a:ln></p:spPr></p:cxnSp>"#
    )
}

#[test]
fn line_ends() {
    // A medium triangle at the tail: filled, its tip on the end point, and
    // the line stopping inside it.
    let page = render(&one_shape_pptx(&connector(
        r#"<a:tailEnd type="triangle" w="med" len="med"/>"#,
    )));
    let paths = page_paths(&page);
    assert_eq!(paths.len(), 2, "{paths:?}");
    let (x, y, line, paint) = &paths[0];
    assert!(paint.stroke.is_some() && paint.fill.is_none());
    let line_end = end_point(line.last().unwrap()).unwrap();
    assert!(x + line_end.0 < 300.0 && x + line_end.0 > 290.0, "{line:?}");
    assert!(near(y + line_end.1, 100.0));
    let (x, y, triangle, paint) = &paths[1];
    assert_eq!(rgb(paint.fill), Some((0, 0, 0)));
    let tip = end_point(&triangle[0]).unwrap();
    assert!(near(x + tip.0, 300.0) && near(y + tip.1, 100.0));
    assert_eq!(triangle.len(), 4, "three corners and a close");

    // Every head type draws its own path at the start point.
    for kind in ["triangle", "stealth", "diamond", "oval", "arrow"] {
        let page = render(&one_shape_pptx(&connector(&format!(
            r#"<a:headEnd type="{kind}" w="sm" len="lg"/>"#
        ))));
        let paths = page_paths(&page);
        assert_eq!(paths.len(), 2, "{kind}: {paths:?}");
        let (x, y, commands, _) = &paths[1];
        let near_start = commands
            .iter()
            .filter_map(end_point)
            .any(|point| (x + point.0 - 100.0).abs() < 12.0 && (y + point.1 - 100.0).abs() < 12.0);
        assert!(
            near_start,
            "{kind} is not at the line's start: {commands:?}"
        );
    }
}

#[test]
fn p_style_uses_theme() {
    let style = r#"<p:style><a:lnRef idx="2"><a:schemeClr val="accent1"/></a:lnRef><a:fillRef idx="1"><a:schemeClr val="accent1"/></a:fillRef><a:effectRef idx="0"><a:schemeClr val="accent1"/></a:effectRef><a:fontRef idx="minor"><a:schemeClr val="lt1"/></a:fontRef></p:style>"#;
    let bytes = one_shape_pptx(&preset_sp(2, "rect", BOX, "", style, ""));
    let prof = profile(&bytes, OfficeFormat::Pptx).expect("profile");
    assert!(prof.supported, "{:?}", prof.reasons);
    convert(&bytes, OfficeFormat::Pptx, &opts()).expect("convert");
    let paths = page_paths(&render(&bytes));
    let accent1 = Some((0x44, 0x72, 0xC4));
    assert!(
        paths.iter().any(|(.., paint)| rgb(paint.fill) == accent1),
        "filled with accent1: {paths:?}"
    );
    assert!(
        paths.iter().any(|(.., paint)| {
            paint.stroke.as_ref().is_some_and(|stroke| {
                rgb(Some(stroke.color)) == accent1 && near(stroke.width_pt, 1.0)
            })
        }),
        "stroked with theme line 2 in accent1: {paths:?}"
    );

    // Explicit p:spPr wins over the style.
    let explicit = one_shape_pptx(&preset_sp(
        2,
        "rect",
        BOX,
        r#"<a:solidFill><a:srgbClr val="FF0000"/></a:solidFill>"#,
        style,
        "",
    ));
    let paths = page_paths(&render(&explicit));
    assert!(
        paths
            .iter()
            .any(|(.., paint)| rgb(paint.fill) == Some((255, 0, 0)))
    );
    assert!(!paths.iter().any(|(.., paint)| rgb(paint.fill) == accent1));
}

#[test]
fn line_settings() {
    let line = |attrs: &str, children: &str| {
        format!(
            r#"<a:ln w="25400"{attrs}><a:solidFill><a:srgbClr val="000000"/></a:solidFill>{children}</a:ln>"#
        )
    };
    let shapes = [
        preset_sp(
            2,
            "rect",
            BOX,
            &line("", r#"<a:prstDash val="dash"/>"#),
            "",
            "",
        ),
        preset_sp(3, "rect", BOX, &line(r#" cap="rnd""#, ""), "", ""),
        preset_sp(4, "rect", BOX, &line("", "<a:round/>"), "", ""),
        preset_sp(5, "rect", BOX, &line("", "<a:bevel/>"), "", ""),
        preset_sp(
            6,
            "rect",
            BOX,
            &line("", r#"<a:miter lim="800000"/>"#),
            "",
            "",
        ),
    ]
    .concat();
    let bytes = one_shape_pptx(&shapes);
    let output = convert(&bytes, OfficeFormat::Pptx, &opts()).expect("convert");
    let streams = inflated_streams(&output.pdf);
    // Dash lengths are multiples of the 2 pt width (dash = 4 on, 3 off).
    assert!(streams.contains("[8 6] 0 d"), "{streams}");
    assert!(streams.contains("1 J"), "round cap");
    assert!(streams.contains("1 j"), "round join");
    assert!(streams.contains("2 j"), "bevel join");
    assert!(
        streams.contains("0 j") && streams.contains("8 M"),
        "miter join and limit"
    );

    // A double line paints through a luminosity soft mask that cuts the gap.
    let double = one_shape_pptx(&preset_sp(
        2,
        "rect",
        BOX,
        &line(r#" cmpd="dbl""#, ""),
        "",
        "",
    ));
    let output = convert(&double, OfficeFormat::Pptx, &opts()).expect("convert");
    let text = String::from_utf8_lossy(&output.pdf);
    assert!(
        text.contains("/SMask") && text.contains("/Luminosity"),
        "soft mask state"
    );
    let streams = inflated_streams(&output.pdf);
    assert!(streams.contains("/SM0 gs"), "mask installed: {streams}");
    let page = render(&double);
    let masked = page.items.iter().any(|positioned| {
        matches!(&positioned.item, Item::Styled { style, .. } if style.soft_mask.as_ref().is_some_and(|mask| mask.len() == 2))
    });
    assert!(masked, "a white band and a black gap");
}

#[test]
fn soft_effects_are_omitted_with_warning() {
    for effect in [
        r#"<a:outerShdw blurRad="40000" dist="23000" dir="5400000" rotWithShape="0"><a:srgbClr val="000000"><a:alpha val="35000"/></a:srgbClr></a:outerShdw>"#,
        r#"<a:innerShdw blurRad="63500" dist="50800" dir="13500000"><a:prstClr val="black"><a:alpha val="50000"/></a:prstClr></a:innerShdw>"#,
        r#"<a:prstShdw prst="shdw1" dist="38100" dir="2700000"><a:srgbClr val="000000"/></a:prstShdw>"#,
        r#"<a:glow rad="139700"><a:schemeClr val="accent1"><a:alpha val="40000"/></a:schemeClr></a:glow>"#,
        r#"<a:softEdge rad="63500"/>"#,
        r#"<a:reflection blurRad="6350" stA="50000" endA="300" endPos="55000" dir="5400000" sy="-100000" algn="bl" rotWithShape="0"/>"#,
    ] {
        let sp_pr = format!("{SOLID_AND_LINE}<a:effectLst>{effect}</a:effectLst>");
        let bytes = one_shape_pptx(&preset_sp(2, "ellipse", BOX, &sp_pr, "", ""));
        let prof = profile(&bytes, OfficeFormat::Pptx).expect("profile");
        assert!(prof.supported, "{effect}: {:?}", prof.reasons);
        let warning = prof
            .warnings
            .iter()
            .find(|warning| warning.code == "effect_omitted")
            .unwrap_or_else(|| panic!("profile has no effect_omitted for {effect}"));
        let name = effect
            .split([' ', '>', '/'])
            .next()
            .unwrap()
            .trim_start_matches('<');
        assert!(
            warning.detail.contains(name) && warning.detail.contains("Shape 2"),
            "{}",
            warning.detail
        );
        let output = convert(&bytes, OfficeFormat::Pptx, &opts()).expect("convert");
        assert!(
            output
                .warnings
                .iter()
                .any(|warning| warning.code == "effect_omitted"),
            "convert has no effect_omitted for {effect}"
        );
    }

    // A theme effect style that p:style points at warns the same way.
    let style = r#"<p:style><a:lnRef idx="1"><a:schemeClr val="accent1"/></a:lnRef><a:fillRef idx="1"><a:schemeClr val="accent1"/></a:fillRef><a:effectRef idx="3"><a:schemeClr val="accent1"/></a:effectRef><a:fontRef idx="minor"><a:schemeClr val="lt1"/></a:fontRef></p:style>"#;
    let bytes = one_shape_pptx(&preset_sp(2, "rect", BOX, "", style, ""));
    let prof = profile(&bytes, OfficeFormat::Pptx).expect("profile");
    assert!(
        prof.warnings
            .iter()
            .any(|warning| warning.code == "effect_omitted")
    );
    let output = convert(&bytes, OfficeFormat::Pptx, &opts()).expect("convert");
    assert!(
        output
            .warnings
            .iter()
            .any(|warning| warning.code == "effect_omitted")
    );
}

fn picture(preset_name: &str) -> String {
    format!(
        r#"<p:pic><p:nvPicPr><p:cNvPr id="3" name="Picture 3"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="rIdImg"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="1270000" y="1270000"/><a:ext cx="2540000" cy="1270000"/></a:xfrm><a:prstGeom prst="{preset_name}"><a:avLst/></a:prstGeom><a:ln w="12700"><a:solidFill><a:srgbClr val="000000"/></a:solidFill></a:ln></p:spPr></p:pic>"#
    )
}

#[test]
fn picture_in_frame_is_clipped() {
    for frame in ["ellipse", "roundRect"] {
        let bytes = one_shape_pptx(&picture(frame));
        let prof = profile(&bytes, OfficeFormat::Pptx).expect("profile");
        assert!(prof.supported, "{frame}: {:?}", prof.reasons);
        let page = render(&bytes);
        let clipped = page
            .items
            .iter()
            .find_map(|positioned| match &positioned.item {
                Item::Clip {
                    commands, items, ..
                } if items
                    .iter()
                    .any(|child| matches!(child.item, Item::Image { .. })) =>
                {
                    Some(commands.clone())
                }
                _ => None,
            });
        let commands = clipped.unwrap_or_else(|| panic!("{frame}: picture is not clipped"));
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, PathCommand::CubicTo { .. })),
            "{frame}: the clip follows the frame's curves"
        );
        let output = convert(&bytes, OfficeFormat::Pptx, &opts()).expect("convert");
        let streams = inflated_streams(&output.pdf);
        let clip = streams.find("W\nn").expect("a clip path");
        let image = streams.find(" Do").expect("the picture");
        assert!(clip < image, "the clip comes before the picture");
    }
    // A rectangular frame draws the picture unclipped, as before.
    let page = render(&one_shape_pptx(&picture("rect")));
    assert!(
        page.items
            .iter()
            .any(|positioned| matches!(positioned.item, Item::Image { .. }))
    );
}

fn linked_shape() -> String {
    r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="Shape 2"><a:hlinkClick r:id="rIdLink"/></p:cNvPr><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="1270000" y="1270000"/><a:ext cx="2540000" cy="1270000"/></a:xfrm><a:prstGeom prst="ellipse"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="4472C4"/></a:solidFill></p:spPr></p:sp>"#.to_string()
}

#[test]
fn shape_link_becomes_pdf_link() {
    let bytes = one_shape_pptx_with(&linked_shape(), Some(LINK_REL), &[]);
    let prof = profile(&bytes, OfficeFormat::Pptx).expect("profile");
    assert!(prof.supported, "{:?}", prof.reasons);
    let page = render(&bytes);
    let link = page
        .items
        .iter()
        .find_map(|positioned| match &positioned.item {
            Item::Link {
                w_pt,
                h_pt,
                target: LinkTarget::Url(url),
            } => Some((positioned.x_pt, positioned.y_pt, *w_pt, *h_pt, url.clone())),
            _ => None,
        });
    let (x, y, w, h, url) = link.expect("a link over the shape");
    assert!(near(x, 100.0) && near(y, 100.0) && near(w, 200.0) && near(h, 100.0));
    assert_eq!(url, "https://example.com");
    let output = convert(&bytes, OfficeFormat::Pptx, &opts()).expect("convert");
    let text = String::from_utf8_lossy(&output.pdf);
    assert!(text.contains("/Link") && text.contains("(https://example.com)"));

    // A target that text links refuse is refused the same way on a shape.
    let refused = one_shape_pptx_with(&linked_shape(), Some(FILE_REL), &[]);
    let shape_detail = assert_refused(&refused, "hyperlink");
    let text_link = one_shape_pptx_with(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="Text 2"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="1270000" y="1270000"/><a:ext cx="2540000" cy="1270000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"><a:hlinkClick r:id="rIdLink"/></a:rPr><a:t>notes</a:t></a:r></a:p></p:txBody></p:sp>"#,
        Some(FILE_REL),
        &[],
    );
    assert_eq!(
        assert_profile_and_convert_refuse(&text_link, "hyperlink"),
        shape_detail
    );
}

#[test]
fn three_d_and_warp_still_refused() {
    let three_d = one_shape_pptx(&preset_sp(
        2,
        "rect",
        BOX,
        r#"<a:solidFill><a:srgbClr val="4472C4"/></a:solidFill><a:scene3d><a:camera prst="orthographicFront"/><a:lightRig rig="threePt" dir="t"/></a:scene3d><a:sp3d><a:bevelT/></a:sp3d>"#,
        "",
        "",
    ));
    assert_eq!(assert_refused(&three_d, "unknown_element"), "a:scene3d");

    let warp = one_shape_pptx(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="WordArt 2"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="1270000" y="1270000"/><a:ext cx="2540000" cy="1270000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr><a:prstTxWarp prst="textArchUp"><a:avLst/></a:prstTxWarp></a:bodyPr><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>Arch</a:t></a:r></a:p></p:txBody></p:sp>"#,
    );
    assert_eq!(assert_refused(&warp, "word_art"), "a:prstTxWarp:textArchUp");
}

#[test]
fn text_sits_in_the_preset_text_rectangle() {
    // An ellipse's text rectangle is the inscribed square's box: 29.3 pt in
    // from the left of a 200 pt wide ellipse, plus the 7.2 pt inset.
    let bytes = one_shape_pptx(
        &preset_sp(
            2,
            "ellipse",
            (1_270_000, 1_270_000, 2_540_000, 1_270_000),
            SOLID_AND_LINE,
            "",
            "Hi",
        )
        .replace(
            "<a:bodyPr/><a:lstStyle/><a:p>",
            r#"<a:bodyPr/><a:lstStyle/><a:p><a:pPr algn="l"/>"#,
        ),
    );
    let page = render(&bytes);
    let x = page
        .items
        .iter()
        .find_map(|positioned| match &positioned.item {
            Item::Glyphs(_) => Some(positioned.x_pt),
            _ => None,
        })
        .expect("the text is drawn");
    let inscribed = 100.0 + 100.0 * (1.0 - std::f64::consts::FRAC_1_SQRT_2);
    assert!(near(x, inscribed + 7.2), "text starts at {x}");
}

#[test]
fn pie_text_sits_in_the_inscribed_box() {
    // Ecma's table gives the pie `<rect l="il" t="ir" r="it" b="ib"/>`, top
    // and right swapped; the engine reads it as the box between `il`/`ir`
    // and `it`/`ib` (the ellipse's inscribed rectangle), where PowerPoint
    // lays pie text. The committed table stays byte for byte Ecma's.
    let rect = outline("pie", 288.0, 180.0).text_rect;
    let (dx, dy) = (
        144.0 * std::f64::consts::FRAC_1_SQRT_2,
        90.0 * std::f64::consts::FRAC_1_SQRT_2,
    );
    assert!(
        near(rect.x_pt, 144.0 - dx)
            && near(rect.y_pt, 90.0 - dy)
            && near(rect.w_pt, 2.0 * dx)
            && near(rect.h_pt, 2.0 * dy),
        "pie text rectangle {rect:?}"
    );
    // About x 42.18, y 26.36, w 203.65, h 127.28.
    assert!((rect.x_pt - 42.18).abs() < 0.01 && (rect.h_pt - 127.28).abs() < 0.01);
}

/// The top of a one-shape deck's first drawn line of text (the smallest
/// glyph-run y on the page).
fn first_line_y(sp: &str) -> f64 {
    let page = render(&one_shape_pptx(sp));
    page.items
        .iter()
        .filter_map(|positioned| match &positioned.item {
            Item::Glyphs(_) => Some(positioned.y_pt),
            _ => None,
        })
        .fold(f64::INFINITY, f64::min)
}

/// A 72 pt wide rectangle at (100 pt, 100 pt), `cy` EMU tall, whose six 18 pt
/// words wrap to one per line, anchored `anchor`.
fn anchored_words(anchor: &str, cy: i64) -> String {
    preset_sp(
        2,
        "rect",
        (1_270_000, 1_270_000, 914_400, cy),
        SOLID_AND_LINE,
        "",
        "one two three four five six",
    )
    .replace("<a:bodyPr/>", &format!(r#"<a:bodyPr anchor="{anchor}"/>"#))
}

#[test]
fn overflowing_text_keeps_its_anchor() {
    // PowerPoint lets text taller than its box overflow: centred text
    // equally above and below, bottom-anchored text upward, top-anchored
    // text downward. The box is 36 pt tall (28.8 pt inside the default
    // 3.6 pt insets); the same text fits a 288 pt box.
    let (short, tall) = (457_200, 3_657_600);
    let inset = 3.6;
    let top = |anchor| first_line_y(&anchored_words(anchor, short));
    let (t, ctr, b) = (top("t"), top("ctr"), top("b"));
    // The first line's offset below the block top, and the block's height,
    // from the tall box: top-anchored text starts at the top inset and
    // bottom-anchored text ends at the bottom inset.
    let lead = first_line_y(&anchored_words("t", tall)) - (100.0 + inset);
    let block = (100.0 + 288.0 - inset) - (first_line_y(&anchored_words("b", tall)) - lead);
    assert!(
        block > 36.0,
        "the words must overflow the short box: {block}"
    );
    let inside = 36.0 - 2.0 * inset;
    assert!(
        (t - (100.0 + inset + lead)).abs() < 0.01,
        "top-anchored text starts at the top inset: {t}"
    );
    assert!(
        (ctr - (100.0 + inset + (inside - block) / 2.0 + lead)).abs() < 0.01,
        "centred text overflows equally, its middle at the box's middle: {ctr}"
    );
    assert!(
        (b - (100.0 + 36.0 - inset - block + lead)).abs() < 0.01,
        "bottom-anchored text ends at the bottom inset and overflows upward: {b}"
    );
}

#[test]
fn filled_paths_paint_before_line_only_paths() {
    // Filled paths are painted first and line-only (`fill="none"`) paths
    // after them, each group in the table's order, so a preset's lines are
    // never hidden under its own fill (LibreOffice draws them the same way).
    // Only chartPlus, chartStar and chartX list a line-only path before a
    // filled one; every other preset keeps the table's order.
    let mut changed = Vec::new();
    for name in SHAPE_TYPES {
        let table: Vec<(PathFill, bool)> = preset(name)
            .unwrap()
            .paths
            .iter()
            .map(|path| (path.fill, path.stroke))
            .collect();
        let drawn: Vec<(PathFill, bool)> = outline(name, 288.0, 180.0)
            .paths
            .iter()
            .map(|path| (path.fill, path.stroke))
            .collect();
        let mut expected: Vec<_> = table
            .iter()
            .copied()
            .filter(|(fill, _)| *fill != PathFill::None)
            .collect();
        expected.extend(
            table
                .iter()
                .copied()
                .filter(|(fill, _)| *fill == PathFill::None),
        );
        assert_eq!(drawn, expected, "{name}: drawing order");
        if drawn != table {
            changed.push(name);
        }
    }
    changed.sort_unstable();
    assert_eq!(changed, ["chartPlus", "chartStar", "chartX"]);
}

#[test]
fn chart_plus_lines_are_drawn_over_its_fill() {
    // chartPlus: the fill of the square, then its two centre lines stroked
    // with the shape's 1 pt line on top.
    let page = render(&one_shape_pptx(&preset_sp(
        2,
        "chartPlus",
        BOX,
        SOLID_AND_LINE,
        "",
        "",
    )));
    let paints: Vec<_> = page_paths(&page)
        .into_iter()
        .map(|(_, _, _, paint)| (rgb(paint.fill), paint.stroke.is_some()))
        .collect();
    assert_eq!(
        paints,
        [(Some((0x44, 0x72, 0xC4)), false), (None, true)],
        "fill, then the lines"
    );
}

/// Every top-level item of `kind` on a page with its drawing matrix (the
/// identity when the item is not transformed).
fn drawn_with_matrix(page: &Page, kind: fn(&Item) -> bool) -> Vec<[f64; 6]> {
    page.items
        .iter()
        .filter_map(|positioned| match &positioned.item {
            Item::Transform { matrix, item } if kind(item) => Some(*matrix),
            item if kind(item) => Some([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
            _ => None,
        })
        .collect()
}

#[test]
fn flipped_shape_text_is_never_mirrored() {
    // A 200 x 100 pt right triangle at (100 pt, 100 pt), centre (200, 150),
    // with text. The outline flips; the text box moves with it, to the
    // flipped text rectangle, but the letters are never mirrored: a
    // horizontal flip only moves them, a vertical flip turns them upside
    // down (a half turn, as PowerPoint and LibreOffice draw it), and both
    // flips are a half turn of the whole shape.
    let rect = outline("rtTriangle", 200.0, 100.0).text_rect;
    let centre = (
        100.0 + rect.x_pt + rect.w_pt / 2.0,
        100.0 + rect.y_pt + rect.h_pt / 2.0,
    );
    let mirrored = (400.0 - centre.0, 300.0 - centre.1);
    for (flip, outline_turn, text_turn, text_centre) in [
        (
            r#"flipH="1""#,
            [-1.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 1.0],
            (mirrored.0, centre.1),
        ),
        (
            r#"flipV="1""#,
            [1.0, 0.0, 0.0, -1.0],
            [-1.0, 0.0, 0.0, -1.0],
            (centre.0, mirrored.1),
        ),
        (
            r#"flipH="1" flipV="1""#,
            [-1.0, 0.0, 0.0, -1.0],
            [-1.0, 0.0, 0.0, -1.0],
            mirrored,
        ),
    ] {
        let sp = preset_sp(
            2,
            "rtTriangle",
            (1_270_000, 1_270_000, 2_540_000, 1_270_000),
            SOLID_AND_LINE,
            "",
            "Flipped",
        )
        .replace("<a:xfrm>", &format!("<a:xfrm {flip}>"));
        let page = render(&one_shape_pptx(&sp));
        let linear =
            |matrix: [f64; 6]| [matrix[0], matrix[1], matrix[2], matrix[3]].map(|v| v.round());
        let outlines = drawn_with_matrix(&page, |item| matches!(item, Item::Path { .. }));
        assert!(!outlines.is_empty(), "{flip}: the outline is drawn");
        for matrix in outlines {
            assert_eq!(linear(matrix), outline_turn, "{flip}: the outline flips");
        }
        let runs = drawn_with_matrix(&page, |item| matches!(item, Item::Glyphs(_)));
        assert!(!runs.is_empty(), "{flip}: the text is drawn");
        for matrix in runs {
            assert_eq!(
                linear(matrix),
                text_turn,
                "{flip}: the text is not mirrored"
            );
            let [a, b, c, d, e, f] = matrix;
            let moved = (
                a * centre.0 + c * centre.1 + e,
                b * centre.0 + d * centre.1 + f,
            );
            assert!(
                (moved.0 - text_centre.0).abs() < 1e-6 && (moved.1 - text_centre.1).abs() < 1e-6,
                "{flip}: the text box moves to the flipped text rectangle: {moved:?} vs {text_centre:?}"
            );
        }
    }
}

/// Every glyph run on a page with the product of the transforms it is drawn
/// through: a group adds one transform around what its children drew.
fn glyph_matrices(page: &Page) -> Vec<[f64; 6]> {
    fn compose(left: [f64; 6], right: [f64; 6]) -> [f64; 6] {
        let [a1, b1, c1, d1, e1, f1] = left;
        let [a2, b2, c2, d2, e2, f2] = right;
        [
            a1 * a2 + c1 * b2,
            b1 * a2 + d1 * b2,
            a1 * c2 + c1 * d2,
            b1 * c2 + d1 * d2,
            a1 * e2 + c1 * f2 + e1,
            b1 * e2 + d1 * f2 + f1,
        ]
    }
    fn walk(item: &Item, matrix: [f64; 6], out: &mut Vec<[f64; 6]>) {
        match item {
            Item::Transform {
                matrix: inner,
                item,
            } => walk(item, compose(matrix, *inner), out),
            Item::Glyphs(_) => out.push(matrix),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for positioned in &page.items {
        walk(&positioned.item, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], &mut out);
    }
    out
}

/// `child` in a group flipped by `flip` whose box and child space are both
/// the 200 x 100 pt box at (100 pt, 100 pt).
fn flipped_group(flip: &str, child: &str) -> String {
    format!(
        r#"<p:grpSp><p:nvGrpSpPr><p:cNvPr id="10" name="Group 10"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm {flip}><a:off x="1270000" y="1270000"/><a:ext cx="2540000" cy="1270000"/><a:chOff x="1270000" y="1270000"/><a:chExt cx="2540000" cy="1270000"/></a:xfrm></p:grpSpPr>{child}</p:grpSp>"#
    )
}

#[test]
fn text_in_flipped_groups_is_never_mirrored() {
    // The right triangle of flipped_shape_text_is_never_mirrored inside
    // groups over the same box, centre (200, 150). The whole transform
    // decides: when the shape's and its groups' flips together mirror (an
    // odd number of flips), the text is mirrored back about its box's
    // centre, so a horizontal mirror only moves it and a vertical one turns
    // it upside down; flips that cancel, or make a half turn, apply to the
    // text as they are, as PowerPoint draws them.
    let rect = outline("rtTriangle", 200.0, 100.0).text_rect;
    let centre = (
        100.0 + rect.x_pt + rect.w_pt / 2.0,
        100.0 + rect.y_pt + rect.h_pt / 2.0,
    );
    let mirrored = (400.0 - centre.0, 300.0 - centre.1);
    let (upright, half_turn) = ([1.0, 0.0, 0.0, 1.0], [-1.0, 0.0, 0.0, -1.0]);
    let shape = |flip: &str| {
        preset_sp(
            2,
            "rtTriangle",
            (1_270_000, 1_270_000, 2_540_000, 1_270_000),
            SOLID_AND_LINE,
            "",
            "Flipped",
        )
        .replace("<a:xfrm>", &format!("<a:xfrm {flip}>"))
    };
    let (flip_h, flip_v, both) = (r#"flipH="1""#, r#"flipV="1""#, r#"flipH="1" flipV="1""#);
    let cases = [
        (
            "flipH group, plain shape",
            flipped_group(flip_h, &shape("")),
            upright,
            (mirrored.0, centre.1),
        ),
        (
            "flipV group, plain shape",
            flipped_group(flip_v, &shape("")),
            half_turn,
            (centre.0, mirrored.1),
        ),
        (
            "flipH and flipV group, plain shape",
            flipped_group(both, &shape("")),
            half_turn,
            mirrored,
        ),
        (
            "flipH group, flipH shape",
            flipped_group(flip_h, &shape(flip_h)),
            upright,
            centre,
        ),
        (
            "flipV group, flipV shape",
            flipped_group(flip_v, &shape(flip_v)),
            upright,
            centre,
        ),
        (
            "flipH group, flipV shape",
            flipped_group(flip_h, &shape(flip_v)),
            half_turn,
            mirrored,
        ),
        (
            "flipV group in a flipH group, plain shape",
            flipped_group(flip_h, &flipped_group(flip_v, &shape(""))),
            half_turn,
            mirrored,
        ),
    ];
    for (label, shapes, text_turn, text_centre) in cases {
        let page = render(&one_shape_pptx(&shapes));
        let runs = glyph_matrices(&page);
        assert!(!runs.is_empty(), "{label}: the text is drawn");
        for [a, b, c, d, e, f] in runs {
            assert_eq!(
                [a, b, c, d].map(|value| value.round()),
                text_turn,
                "{label}: the text is not mirrored"
            );
            let moved = (
                a * centre.0 + c * centre.1 + e,
                b * centre.0 + d * centre.1 + f,
            );
            assert!(
                (moved.0 - text_centre.0).abs() < 1e-6 && (moved.1 - text_centre.1).abs() < 1e-6,
                "{label}: the text box lands at {moved:?}, not {text_centre:?}"
            );
        }
    }
}
