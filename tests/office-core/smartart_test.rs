//! SmartArt tests (DK-21). The seven layout families Office offers — list,
//! process, cycle, hierarchy, relationship, matrix and pyramid — are built
//! the way Office saves them: a `dsp:drawing` of `dsp:sp` shapes with
//! `dsp:style` theme references, Office's line and colour markup (`hueOff`,
//! `satOff`, `lumOff`, `alphaOff`, `scrgbClr`), text with `lnSpc`, `kern`
//! and `endParaRPr`, and `dsp:txXfrm` text boxes. The drawings are
//! squad-made and modelled on Office output; they were not saved by
//! Microsoft Office. Each converts in PowerPoint and in Word with the drawing
//! relationship on the host part and, separately, on the data part.

use office_core::fonts::FontDb;
use office_core::layout::{Item, Page, PathCommand, WordDoc, layout_docx};
use office_core::opc::Package;
use office_core::pptx::{PptxDoc, render_pptx};
use office_core::testkit::{
    SMARTART_EXTENT_EMU, SmartArtLink, smartart_drawing, smartart_header_docx, smartart_package,
    zip_package,
};
use office_core::{ConvertOptions, OfficeError, OfficeFormat, UnsupportedCode, convert, profile};

/// Where both formats place the SmartArt frame's top-left corner: the deck's
/// frame is at 1 in, 1 in, and the Word frame is the first thing in the body
/// of a Letter page with 1 in margins.
const ORIGIN: (f64, f64) = (72.0, 72.0);
const FORMATS: [OfficeFormat; 2] = [OfficeFormat::Pptx, OfficeFormat::Docx];
const LINKS: [SmartArtLink; 2] = [SmartArtLink::Host, SmartArtLink::Data];

const ACCENT1: (u8, u8, u8) = (0x44, 0x72, 0xC4);
const ACCENT2: (u8, u8, u8) = (0xED, 0x7D, 0x31);
const WHITE: (u8, u8, u8) = (0xFF, 0xFF, 0xFF);
const BLACK: (u8, u8, u8) = (0, 0, 0);
const ACCENT2_XML: &str = r#"<a:schemeClr val="accent2"/>"#;

/// The colour-variation offsets Office writes on every SmartArt colour.
const NO_SHIFT: &str =
    r#"<a:hueOff val="0"/><a:satOff val="0"/><a:lumOff val="0"/><a:alphaOff val="0"/>"#;

/// A box in EMU, relative to the SmartArt frame: x, y, width, height.
type Emu4 = (i64, i64, i64, i64);

fn pt(emu: i64) -> f64 {
    emu as f64 / 12_700.0
}

fn scheme(slot: &str, transforms: &str) -> String {
    format!(r#"<a:schemeClr val="{slot}">{transforms}</a:schemeClr>"#)
}

fn solid(color: &str) -> String {
    format!("<a:solidFill>{color}</a:solidFill>")
}

/// Office's SmartArt outline: 1 pt, flat caps, a miter join.
fn office_line(color: &str) -> String {
    format!(
        r#"<a:ln w="12700" cap="flat" cmpd="sng" algn="ctr">{}<a:prstDash val="solid"/><a:miter lim="800000"/></a:ln>"#,
        solid(color)
    )
}

/// `dsp:style` as Office writes it: references into the theme's format
/// scheme with black `scrgbClr` placeholders, and the minor font.
fn office_style(line: u32, fill: u32, effect: u32, font_color: &str) -> String {
    let black = r#"<a:scrgbClr r="0" g="0" b="0"/>"#;
    format!(
        r#"<dsp:style><a:lnRef idx="{line}">{black}</a:lnRef><a:fillRef idx="{fill}">{black}</a:fillRef><a:effectRef idx="{effect}">{black}</a:effectRef><a:fontRef idx="minor">{font_color}</a:fontRef></dsp:style>"#
    )
}

fn preset(name: &str, guides: &str) -> String {
    format!(r#"<a:prstGeom prst="{name}"><a:avLst>{guides}</a:avLst></a:prstGeom>"#)
}

/// One paragraph of Office SmartArt text: 90 % line spacing, 35 % space
/// after, no bullet, a default tab size.
fn paragraph(align: &str, content: &str) -> String {
    format!(
        r#"<a:p><a:pPr marL="0" lvl="0" indent="0" algn="{align}" defTabSz="800100"><a:lnSpc><a:spcPct val="90000"/></a:lnSpc><a:spcBef><a:spcPct val="0"/></a:spcBef><a:spcAft><a:spcPct val="35000"/></a:spcAft><a:buNone/></a:pPr>{content}</a:p>"#
    )
}

/// One expected line of text, and the run that writes it.
#[derive(Clone)]
struct Para {
    text: &'static str,
    /// Hundredths of a point, as `a:rPr/@sz`.
    size: u32,
    bold: bool,
    /// An explicit run colour (XML and expected RGB); otherwise the
    /// `dsp:style` font colour applies.
    color: Option<(&'static str, (u8, u8, u8))>,
    /// `a:pPr/@algn`: `ctr` or `l`.
    align: &'static str,
}

fn text(text: &'static str, size: u32) -> Para {
    Para {
        text,
        size,
        bold: false,
        color: None,
        align: "ctr",
    }
}

/// One saved `dsp:sp` and what the test expects of it.
#[derive(Clone)]
struct Sp {
    geometry: String,
    rect: Emu4,
    /// `a:xfrm/@rot`, in 60 000ths of a degree.
    rot: i64,
    fill: String,
    line: String,
    style: String,
    /// The colour the style's `a:fontRef` gives runs without their own.
    font_color: (u8, u8, u8),
    /// `a:bodyPr` insets on every side, EMU.
    inset: i64,
    /// `None`: no `dsp:txBody`. `Some(empty)`: one empty paragraph whose
    /// `a:endParaRPr` carries the size.
    paras: Option<Vec<Para>>,
    text_box: Option<Emu4>,
    /// Where the outline's points reach, frame-relative EMU (the box, unless
    /// a custom path draws less).
    outline: Emu4,
    /// The fill colour and opacity the test pins, if any.
    fill_rgb: Option<((u8, u8, u8), f32)>,
    stroked: bool,
}

impl Sp {
    fn xml(&self, index: usize) -> String {
        let rot = if self.rot != 0 {
            format!(r#" rot="{}""#, self.rot)
        } else {
            String::new()
        };
        let (x, y, cx, cy) = self.rect;
        let body = match &self.paras {
            None => String::new(),
            Some(paras) => {
                let paragraphs: String = if paras.is_empty() {
                    paragraph(
                        "ctr",
                        r#"<a:endParaRPr lang="en-US" sz="1300" kern="1200"/>"#,
                    )
                } else {
                    paras
                        .iter()
                        .map(|para| {
                            let bold = if para.bold { r#" b="1""# } else { "" };
                            let size = para.size;
                            let run_props = match para.color {
                                Some((color, _)) => format!(
                                    r#"<a:rPr lang="en-US" sz="{size}" kern="1200"{bold}>{}</a:rPr>"#,
                                    solid(color)
                                ),
                                None => {
                                    format!(r#"<a:rPr lang="en-US" sz="{size}" kern="1200"{bold}/>"#)
                                }
                            };
                            paragraph(
                                para.align,
                                &format!("<a:r>{run_props}<a:t>{}</a:t></a:r>", para.text),
                            )
                        })
                        .collect()
                };
                format!(
                    r#"<dsp:txBody><a:bodyPr spcFirstLastPara="0" vert="horz" wrap="square" lIns="{i}" tIns="{i}" rIns="{i}" bIns="{i}" numCol="1" spcCol="1270" anchor="ctr" anchorCtr="0"><a:noAutofit/></a:bodyPr><a:lstStyle/>{paragraphs}</dsp:txBody>"#,
                    i = self.inset
                )
            }
        };
        let text_box = self
            .text_box
            .map(|(x, y, cx, cy)| {
                format!(
                    r#"<dsp:txXfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></dsp:txXfrm>"#
                )
            })
            .unwrap_or_default();
        format!(
            r#"<dsp:sp modelId="{{6E1C3F20-8A4B-4D2E-9F10-{index:012}}}"><dsp:nvSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvSpPr/></dsp:nvSpPr><dsp:spPr><a:xfrm{rot}><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm>{}{}{}<a:effectLst/></dsp:spPr>{}{body}{text_box}</dsp:sp>"#,
            self.geometry, self.fill, self.line, self.style
        )
    }
}

/// A filled, outlined node with text, as Office's default colour style
/// draws it: accent 1, a white outline, white text.
fn node(geometry: String, rect: Emu4, rot: i64, paras: Vec<Para>, text_box: Emu4) -> Sp {
    Sp {
        geometry,
        rect,
        rot,
        fill: solid(&scheme("accent1", NO_SHIFT)),
        line: office_line(&scheme("lt1", NO_SHIFT)),
        style: office_style(2, 1, 0, &scheme("lt1", "")),
        font_color: WHITE,
        inset: 34_290,
        paras: Some(paras),
        text_box: Some(text_box),
        outline: rect,
        fill_rgb: Some((ACCENT1, 1.0)),
        stroked: true,
    }
}

/// An arrow between nodes: a lighter accent, no outline, an empty paragraph.
fn arrow(rect: Emu4, rot: i64) -> Sp {
    let (x, y, cx, cy) = rect;
    Sp {
        geometry: preset(
            "rightArrow",
            r#"<a:gd name="adj1" fmla="val 60000"/><a:gd name="adj2" fmla="val 50000"/>"#,
        ),
        rect,
        rot,
        fill: solid(&scheme(
            "accent1",
            &format!(r#"<a:tint val="60000"/>{NO_SHIFT}"#),
        )),
        line: "<a:ln><a:noFill/></a:ln>".to_string(),
        style: office_style(0, 1, 0, &scheme("lt1", "")),
        font_color: WHITE,
        inset: 0,
        paras: Some(Vec::new()),
        text_box: Some((x, y + cy / 5, cx * 7 / 10, cy * 3 / 5)),
        outline: rect,
        fill_rgb: Some((tint(ACCENT1, 0.6), 1.0)),
        stroked: false,
    }
}

/// An org-chart connector: an open custom path, stroked, unfilled, no text.
fn connector(rect: Emu4, points: &[(i64, i64)]) -> Sp {
    let (x, y, cx, cy) = rect;
    let mut path = String::new();
    for (index, (px, py)) in points.iter().enumerate() {
        let command = if index == 0 { "moveTo" } else { "lnTo" };
        path.push_str(&format!(
            r#"<a:{command}><a:pt x="{px}" y="{py}"/></a:{command}>"#
        ));
    }
    let min_x = points.iter().map(|point| point.0).min().unwrap();
    let max_x = points.iter().map(|point| point.0).max().unwrap();
    let min_y = points.iter().map(|point| point.1).min().unwrap();
    let max_y = points.iter().map(|point| point.1).max().unwrap();
    Sp {
        geometry: format!(
            r#"<a:custGeom><a:avLst/><a:gdLst/><a:ahLst/><a:cxnLst/><a:rect l="0" t="0" r="0" b="0"/><a:pathLst><a:path w="{cx}" h="{cy}">{path}</a:path></a:pathLst></a:custGeom>"#
        ),
        rect,
        rot: 0,
        fill: "<a:noFill/>".to_string(),
        line: office_line(&scheme(
            "accent1",
            &format!(r#"<a:shade val="60000"/>{NO_SHIFT}"#),
        )),
        style: office_style(2, 0, 0, ""),
        font_color: BLACK,
        inset: 0,
        paras: None,
        text_box: None,
        outline: (x + min_x, y + min_y, max_x - min_x, max_y - min_y),
        fill_rgb: None,
        stroked: true,
    }
}

/// Office's `a:tint`: each channel mixed toward white in linear light (the
/// visual check's ruling R34; it used to mix the sRGB bytes).
fn tint((r, g, b): (u8, u8, u8), amount: f64) -> (u8, u8, u8) {
    let channel = |c: u8| {
        let encoded = c as f64 / 255.0;
        let linear = if encoded <= 0.040_45 {
            encoded / 12.92
        } else {
            ((encoded + 0.055) / 1.055).powf(2.4)
        };
        let mixed = linear * amount + (1.0 - amount);
        let out = if mixed <= 0.003_130_8 {
            12.92 * mixed
        } else {
            1.055 * mixed.powf(1.0 / 2.4) - 0.055
        };
        (out * 255.0).round() as u8
    };
    (channel(r), channel(g), channel(b))
}

/// An independent HSL offset (`hueOff` in 60 000ths of a degree, `satOff`
/// and `lumOff` in 100 000ths), for pinning Office's colour variations.
fn shifted((r, g, b): (u8, u8, u8), hue: i64, sat: i64, lum: i64) -> (u8, u8, u8) {
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    let (mut h, mut s) = (0.0, 0.0);
    if d > 0.0 {
        s = if l > 0.5 {
            d / (2.0 - max - min)
        } else {
            d / (max + min)
        };
        h = if max == r {
            (g - b) / d + if g < b { 6.0 } else { 0.0 }
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        } / 6.0;
    }
    h = (h + hue as f64 / 60_000.0 / 360.0).rem_euclid(1.0);
    s = (s + sat as f64 / 100_000.0).clamp(0.0, 1.0);
    let l = (l + lum as f64 / 100_000.0).clamp(0.0, 1.0);
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let channel = |t: f64| {
        let t = t.rem_euclid(1.0);
        let v = if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        };
        (v * 255.0).round() as u8
    };
    (channel(h + 1.0 / 3.0), channel(h), channel(h - 1.0 / 3.0))
}

// --------------------------------------------------------------- the layouts

/// Basic Block List: three boxes in a row. The first is bold, the second
/// left-aligned, the third has a second, smaller, orange paragraph.
fn list() -> Vec<Sp> {
    let (w, h, gap) = (1_714_500, 1_028_700, 171_450);
    let y = (3_200_400 - h) / 2;
    (0..3)
        .map(|index| {
            let rect = (index * (w + gap), y, w, h);
            let paras = match index {
                0 => vec![Para {
                    bold: true,
                    ..text("Item 1", 2800)
                }],
                1 => vec![Para {
                    align: "l",
                    ..text("Item 2", 2800)
                }],
                _ => vec![
                    text("Item 3", 2800),
                    Para {
                        color: Some((ACCENT2_XML, ACCENT2)),
                        ..text("details", 2000)
                    },
                ],
            };
            node(preset("rect", ""), rect, 0, paras, rect)
        })
        .collect()
}

/// Basic Process: three rounded boxes joined by right arrows.
fn process() -> Vec<Sp> {
    let (w, h, step) = (1_371_600, 822_960, 2_057_400);
    let y = (3_200_400 - h) / 2;
    let mut shapes = Vec::new();
    for (index, label) in ["Plan", "Build", "Ship"].into_iter().enumerate() {
        let index = index as i64;
        let rect = (index * step, y, w, h);
        let inner = 24_105;
        shapes.push(node(
            preset("roundRect", r#"<a:gd name="adj" fmla="val 10000"/>"#),
            rect,
            0,
            vec![text(label, 2200)],
            (rect.0 + inner, y + inner, w - 2 * inner, h - 2 * inner),
        ));
        if index < 2 {
            let (aw, ah) = (290_779, 340_156);
            shapes.push(arrow(
                (
                    index * step + w + (step - w - aw) / 2,
                    y + (h - ah) / 2,
                    aw,
                    ah,
                ),
                0,
            ));
        }
    }
    shapes
}

/// Basic Cycle: three circles round a ring, with arrows turned along it.
fn cycle() -> Vec<Sp> {
    let (cx, cy, radius) = (2_743_200.0_f64, 1_600_200.0_f64, 1_100_000.0_f64);
    let at = |angle: f64| {
        let (sin, cos) = angle.to_radians().sin_cos();
        (
            (cx + radius * cos).round() as i64,
            (cy + radius * sin).round() as i64,
        )
    };
    let mut shapes = Vec::new();
    let d = 914_400;
    let inner = 133_911;
    for (label, angle) in [("Plan", -90.0), ("Do", 30.0), ("Act", 150.0)] {
        let (x, y) = at(angle);
        let (x, y) = (x - d / 2, y - d / 2);
        shapes.push(node(
            preset("ellipse", ""),
            (x, y, d, d),
            0,
            vec![text(label, 1800)],
            (x + inner, y + inner, d - 2 * inner, d - 2 * inner),
        ));
    }
    let (aw, ah) = (243_000, 308_000);
    for angle in [-30.0_f64, 90.0, 210.0] {
        let (x, y) = at(angle);
        let rot = ((angle + 90.0).rem_euclid(360.0) * 60_000.0).round() as i64;
        shapes.push(arrow((x - aw / 2, y - ah / 2, aw, ah), rot));
    }
    shapes
}

/// Organization Chart: a bold lead box over three boxes, with elbow
/// connectors.
fn hierarchy() -> Vec<Sp> {
    let (w, h) = (1_371_600, 685_800);
    let lead = (2_057_400, 228_600, w, h);
    let mut shapes = vec![node(
        preset("rect", ""),
        lead,
        0,
        vec![Para {
            bold: true,
            ..text("Lead", 1800)
        }],
        lead,
    )];
    for (index, label) in ["Sales", "Design", "Support"].into_iter().enumerate() {
        let rect = (228_600 + index as i64 * 1_828_800, 1_600_200, w, h);
        shapes.push(node(
            preset("rect", ""),
            rect,
            0,
            vec![text(label, 1800)],
            rect,
        ));
    }
    shapes.push(connector(
        (914_400, 914_400, 1_828_800, 685_800),
        &[
            (1_828_800, 0),
            (1_828_800, 342_900),
            (0, 342_900),
            (0, 685_800),
        ],
    ));
    shapes.push(connector(
        (2_697_480, 914_400, 91_440, 685_800),
        &[(45_720, 0), (45_720, 685_800)],
    ));
    shapes.push(connector(
        (2_743_200, 914_400, 1_828_800, 685_800),
        &[
            (0, 0),
            (0, 342_900),
            (1_828_800, 342_900),
            (1_828_800, 685_800),
        ],
    ));
    shapes
}

/// Basic Venn: three half-transparent circles; dark text placed in each
/// circle's own text box, one label in orange.
fn relationship() -> Vec<Sp> {
    let d = 1_500_000;
    [
        (
            (2_743_200, 950_000),
            (2_193_200, 400_000, 1_100_000, 500_000),
            text("Plan", 1800),
        ),
        (
            (2_293_200, 1_729_423),
            (1_643_200, 1_679_423, 900_000, 600_000),
            Para {
                color: Some((ACCENT2_XML, ACCENT2)),
                ..text("Build", 1800)
            },
        ),
        (
            (3_193_200, 1_729_423),
            (2_943_200, 1_679_423, 900_000, 600_000),
            text("Test", 1800),
        ),
    ]
    .into_iter()
    .map(|((cx, cy), text_box, para)| Sp {
        fill: solid(&scheme(
            "accent1",
            &format!(r#"<a:alpha val="50000"/>{NO_SHIFT}"#),
        )),
        style: office_style(2, 1, 0, &scheme("tx1", "")),
        font_color: BLACK,
        fill_rgb: Some((ACCENT1, 0.5)),
        ..node(
            preset("ellipse", ""),
            (cx - d / 2, cy - d / 2, d, d),
            0,
            vec![para],
            text_box,
        )
    })
    .collect()
}

/// The colour shifts of the matrix quadrants (hue, saturation, lightness),
/// as Office writes them for a colour range.
const MATRIX_SHIFTS: [(i64, i64, i64); 4] = [
    (0, 0, 0),
    (-2_205_290, -3_256, -6_627),
    (-4_410_581, -6_512, -13_255),
    (-6_615_871, -9_768, -19_882),
];

/// Basic Matrix: four quadrants with one rounded outer corner each, turned
/// to face out; their text boxes stay upright. Colours shift per quadrant.
fn matrix() -> Vec<Sp> {
    let (side, gap) = (1_554_480, 45_720);
    let (x0, y0) = (1_165_860, 22_860);
    let far = side + gap;
    [
        ((x0, y0), 16_200_000, text("Q1", 3200)),
        ((x0 + far, y0), 0, text("Q2", 3200)),
        ((x0, y0 + far), 10_800_000, text("Q3", 3200)),
        (
            (x0 + far, y0 + far),
            5_400_000,
            Para {
                bold: true,
                ..text("Q4", 3200)
            },
        ),
    ]
    .into_iter()
    .zip(MATRIX_SHIFTS)
    .map(|(((x, y), rot, para), (hue, sat, lum))| {
        let inner = 155_448;
        Sp {
            fill: solid(&scheme(
                "accent1",
                &format!(
                    r#"<a:hueOff val="{hue}"/><a:satOff val="{sat}"/><a:lumOff val="{lum}"/><a:alphaOff val="0"/>"#
                ),
            )),
            fill_rgb: Some((shifted(ACCENT1, hue, sat, lum), 1.0)),
            ..node(
                preset("round1Rect", r#"<a:gd name="adj" fmla="val 16670"/>"#),
                (x, y, side, side),
                rot,
                vec![para],
                (x + inner, y + inner, side - 2 * inner, side - 2 * inner),
            )
        }
    })
    .collect()
}

/// Basic Pyramid: three trapezoid levels whose sides line up.
fn pyramid() -> Vec<Sp> {
    [
        (
            (2_286_000, 91_440, 914_400, 1_005_840),
            50_000,
            (2_514_600, 594_360, 457_200, 502_920),
            text("Aim", 1400),
        ),
        (
            (1_828_800, 1_097_280, 1_828_800, 1_005_840),
            45_455,
            (2_148_840, 1_097_280, 1_188_720, 1_005_840),
            text("Strategy", 1800),
        ),
        (
            (1_371_600, 2_103_120, 2_743_200, 1_005_840),
            45_455,
            (1_691_640, 2_103_120, 2_103_120, 1_005_840),
            text("Tactics", 1800),
        ),
    ]
    .into_iter()
    .map(|(rect, adjust, text_box, para)| {
        node(
            preset(
                "trapezoid",
                &format!(r#"<a:gd name="adj" fmla="val {adjust}"/>"#),
            ),
            rect,
            0,
            vec![para],
            text_box,
        )
    })
    .collect()
}

fn drawing_of(shapes: &[Sp]) -> String {
    smartart_drawing(
        &shapes
            .iter()
            .enumerate()
            .map(|(index, shape)| shape.xml(index))
            .collect::<String>(),
    )
}

// ------------------------------------------------------- reading the drawing

/// An affine matrix `[a, b, c, d, e, f]`: `(x, y) -> (a·x + c·y + e, b·x + d·y + f)`.
#[derive(Debug, Clone, Copy)]
struct Affine([f64; 6]);

impl Affine {
    const IDENTITY: Affine = Affine([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    /// `self ∘ inner`: apply `inner` first.
    fn then(self, inner: [f64; 6]) -> Affine {
        let [a1, b1, c1, d1, e1, f1] = self.0;
        let [a2, b2, c2, d2, e2, f2] = inner;
        Affine([
            a1 * a2 + c1 * b2,
            b1 * a2 + d1 * b2,
            a1 * c2 + c1 * d2,
            b1 * c2 + d1 * d2,
            a1 * e2 + c1 * f2 + e1,
            b1 * e2 + d1 * f2 + f1,
        ])
    }

    fn apply(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }

    fn rotation_deg(&self) -> f64 {
        self.0[1].atan2(self.0[0]).to_degrees().rem_euclid(360.0)
    }
}

/// A painted path: its bounds before any transform (page points), the
/// transform it paints through, and its paint.
#[derive(Debug, Clone)]
struct PathRec {
    bounds: (f64, f64, f64, f64),
    transform: Affine,
    fill: Option<((u8, u8, u8), f32)>,
    stroked: bool,
}

impl PathRec {
    /// The painted bounds on the page.
    fn page_bounds(&self) -> (f64, f64, f64, f64) {
        let (x0, y0, x1, y1) = self.bounds;
        let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|p| self.transform.apply(p));
        (
            corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
            corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
            corners
                .iter()
                .map(|p| p.0)
                .fold(f64::NEG_INFINITY, f64::max),
            corners
                .iter()
                .map(|p| p.1)
                .fold(f64::NEG_INFINITY, f64::max),
        )
    }
}

/// A glyph run: its text, style, and extent before any transform.
#[derive(Debug, Clone)]
struct TextRec {
    text: String,
    size: f64,
    color: (u8, u8, u8),
    bold: bool,
    gids: Vec<u16>,
    x0: f64,
    x1: f64,
    baseline: f64,
    transform: Affine,
}

#[derive(Debug, Default)]
struct Scene {
    paths: Vec<PathRec>,
    texts: Vec<TextRec>,
    /// Drawn images: their box before any transform.
    images: Vec<(f64, f64, f64, f64)>,
}

fn scene(page: &Page, fonts: &FontDb) -> Scene {
    fn rgb(color: &office_core::oxml::Rgba) -> (u8, u8, u8) {
        (color.r, color.g, color.b)
    }
    fn walk(x: f64, y: f64, item: &Item, transform: Affine, fonts: &FontDb, out: &mut Scene) {
        match item {
            Item::Path { commands, paint } => {
                let mut points = Vec::new();
                for command in commands {
                    match *command {
                        PathCommand::MoveTo { x: px, y: py }
                        | PathCommand::LineTo { x: px, y: py } => points.push((px, py)),
                        PathCommand::CubicTo {
                            x1,
                            y1,
                            x2,
                            y2,
                            x: px,
                            y: py,
                        } => points.extend([(x1, y1), (x2, y2), (px, py)]),
                        PathCommand::Close => {}
                    }
                }
                if points.is_empty() {
                    return;
                }
                out.paths.push(PathRec {
                    bounds: (
                        x + points.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
                        y + points.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
                        x + points.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
                        y + points.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max),
                    ),
                    transform,
                    fill: paint.fill.as_ref().map(|color| (rgb(color), color.a)),
                    stroked: paint.stroke.is_some(),
                });
            }
            Item::Rect {
                w_pt,
                h_pt,
                fill,
                stroke,
            } => out.paths.push(PathRec {
                bounds: (x, y, x + w_pt, y + h_pt),
                transform,
                fill: fill.as_ref().map(|color| (rgb(color), color.a)),
                stroked: stroke.is_some(),
            }),
            Item::Clip { items, .. } => {
                for child in items {
                    walk(
                        x + child.x_pt,
                        y + child.y_pt,
                        &child.item,
                        transform,
                        fonts,
                        out,
                    );
                }
            }
            Item::Styled { style, items } => {
                // A child point q paints at pos + M(q - pos).
                let inner = match style.transform {
                    Some(matrix) => transform
                        .then([1.0, 0.0, 0.0, 1.0, x, y])
                        .then(matrix)
                        .then([1.0, 0.0, 0.0, 1.0, -x, -y]),
                    None => transform,
                };
                for child in items {
                    walk(
                        x + child.x_pt,
                        y + child.y_pt,
                        &child.item,
                        inner,
                        fonts,
                        out,
                    );
                }
            }
            Item::Transform { matrix, item } => {
                walk(x, y, item, transform.then(*matrix), fonts, out)
            }
            Item::Image { w_pt, h_pt, .. } => out.images.push((x, y, x + w_pt, y + h_pt)),
            Item::Glyphs(run) => {
                let advance: f64 = run.glyphs.iter().map(|glyph| glyph.advance_pt).sum();
                out.texts.push(TextRec {
                    text: run
                        .glyphs
                        .iter()
                        .map(|glyph| glyph.ch)
                        .filter(|ch| *ch != '\0')
                        .collect(),
                    size: run.size_pt,
                    color: rgb(&run.color),
                    bold: run.synthetic_bold
                        || fonts.face(run.face).is_some_and(|face| face.weight >= 600),
                    gids: run.glyphs.iter().map(|glyph| glyph.gid).collect(),
                    x0: x,
                    x1: x + advance,
                    baseline: y,
                    transform,
                });
            }
            _ => {}
        }
    }
    let mut out = Scene::default();
    for positioned in &page.items {
        walk(
            positioned.x_pt,
            positioned.y_pt,
            &positioned.item,
            Affine::IDENTITY,
            fonts,
            &mut out,
        );
    }
    out
}

fn render_scene(format: OfficeFormat, bytes: &[u8]) -> Scene {
    let opts = ConvertOptions::default();
    match format {
        OfficeFormat::Pptx => {
            let doc = PptxDoc::open(bytes, &opts).expect("open deck");
            let (laid, _) = render_pptx(&doc).expect("render deck");
            scene(&laid.pages[0], &doc.fonts)
        }
        OfficeFormat::Docx => {
            let doc = WordDoc::open(bytes, &opts).expect("open document");
            let laid = layout_docx(&doc).expect("lay out document").0;
            scene(&laid.pages[0], &doc.fonts)
        }
        OfficeFormat::Xlsx => unreachable!("Excel SmartArt is refused"),
    }
}

/// Asserts that `bytes` converts with `profile()` agreeing, the same
/// `effect_omitted` warnings from both, and the theme's minor font asked for.
fn converts(format: OfficeFormat, bytes: &[u8], label: &str) -> Vec<String> {
    let prof = profile(bytes, format).unwrap_or_else(|error| panic!("{label}: {error}"));
    assert!(prof.supported, "{label} refused: {:?}", prof.reasons);
    assert!(
        prof.stats
            .fonts_used
            .iter()
            .any(|font| font.eq_ignore_ascii_case("Calibri")),
        "{label}: SmartArt text font not requested: {:?}",
        prof.stats.fonts_used
    );
    let out = convert(bytes, format, &ConvertOptions::default())
        .unwrap_or_else(|error| panic!("{label} did not convert: {error:?}"));
    let omitted = |warnings: &[office_core::profile::Warning]| {
        let mut details: Vec<String> = warnings
            .iter()
            .filter(|warning| warning.code == "effect_omitted")
            .map(|warning| warning.detail.clone())
            .collect();
        details.sort();
        details
    };
    assert_eq!(
        omitted(&prof.warnings),
        omitted(&out.warnings),
        "{label}: profile and convert warnings differ"
    );
    omitted(&prof.warnings)
}

/// Asserts that `bytes` is refused with `code` by `profile()` (first
/// reason) and by `convert()`, with the same detail; returns the detail.
fn refuses(format: OfficeFormat, bytes: &[u8], code: UnsupportedCode, label: &str) -> String {
    let prof = profile(bytes, format).unwrap_or_else(|error| panic!("{label}: {error}"));
    assert!(!prof.supported, "{label} converted");
    let reason = prof.reasons.first().expect("a reason");
    assert_eq!(reason.code, code, "{label}: {:?}", prof.reasons);
    match convert(bytes, format, &ConvertOptions::default()) {
        Err(OfficeError::Unsupported {
            code: converted,
            detail,
        }) => {
            assert_eq!(converted, code, "{label}");
            assert_eq!(detail, reason.detail, "{label}");
        }
        other => panic!("{label}: convert gave {other:?}"),
    }
    reason.detail.clone()
}

fn near(left: f64, right: f64, tolerance: f64) -> bool {
    (left - right).abs() <= tolerance
}

fn page_box((x, y, w, h): Emu4) -> (f64, f64, f64, f64) {
    let (ox, oy) = ORIGIN;
    (ox + pt(x), oy + pt(y), ox + pt(x + w), oy + pt(y + h))
}

/// Every `dsp:sp` is drawn: a painted path covers its outline, turned by its
/// rotation about its centre, with the pinned fill and the outline.
fn check_shapes(label: &str, scene: &Scene, shapes: &[Sp]) {
    for (index, shape) in shapes.iter().enumerate() {
        let (x0, y0, x1, y1) = page_box(shape.outline);
        let (bx0, by0, bx1, by1) = page_box(shape.rect);
        let centre = ((bx0 + bx1) / 2.0, (by0 + by1) / 2.0);
        let rotation = (shape.rot as f64 / 60_000.0).rem_euclid(360.0);
        let matching: Vec<&PathRec> = scene
            .paths
            .iter()
            .filter(|path| {
                let (px0, py0, px1, py1) = path.bounds;
                let turned = path.transform.apply(centre);
                near(px0, x0, 0.25)
                    && near(py0, y0, 0.25)
                    && near(px1, x1, 0.25)
                    && near(py1, y1, 0.25)
                    && (near(path.transform.rotation_deg(), rotation, 0.01)
                        || near(
                            (path.transform.rotation_deg() - rotation).abs(),
                            360.0,
                            0.01,
                        ))
                    && near(turned.0, centre.0, 0.01)
                    && near(turned.1, centre.1, 0.01)
            })
            .collect();
        assert!(
            !matching.is_empty(),
            "{label}: shape {index} at {:?} (rotated {rotation}°) is not drawn; paths: {:#?}",
            (x0, y0, x1, y1),
            scene.paths
        );
        if let Some((rgb, alpha)) = shape.fill_rgb {
            assert!(
                matching
                    .iter()
                    .any(|path| path.fill.is_some_and(|(color, a)| {
                        near(color.0 as f64, rgb.0 as f64, 1.0)
                            && near(color.1 as f64, rgb.1 as f64, 1.0)
                            && near(color.2 as f64, rgb.2 as f64, 1.0)
                            && near(a as f64, alpha as f64, 0.01)
                    })),
                "{label}: shape {index} fill is not {rgb:?} at {alpha}: {matching:#?}"
            );
        } else {
            assert!(
                matching.iter().all(|path| path.fill.is_none()),
                "{label}: shape {index} is filled: {matching:#?}"
            );
        }
        assert_eq!(
            matching.iter().any(|path| path.stroked),
            shape.stroked,
            "{label}: shape {index} outline: {matching:#?}"
        );
    }
}

/// Text keeps its lines, size, bold, colour, alignment and position: each
/// paragraph is one line inside the shape's `dsp:txXfrm` box, upright,
/// centred (or at the left inset), and the lines sit round the box's middle.
fn check_text(label: &str, scene: &Scene, shapes: &[Sp]) {
    let mut claimed = 0;
    for (index, shape) in shapes.iter().enumerate() {
        let Some(paras) = shape.paras.as_ref().filter(|paras| !paras.is_empty()) else {
            continue;
        };
        let text_box = shape.text_box.expect("text box");
        let (x0, y0, x1, y1) = page_box(text_box);
        let inset = pt(shape.inset);
        let mut runs: Vec<&TextRec> = scene
            .texts
            .iter()
            .filter(|run| {
                !run.text.trim().is_empty()
                    && run.x0 >= x0 - 0.5
                    && run.x1 <= x1 + 0.5
                    && run.baseline > y0
                    && run.baseline < y1
            })
            .collect();
        runs.sort_by(|left, right| {
            left.baseline
                .total_cmp(&right.baseline)
                .then(left.x0.total_cmp(&right.x0))
        });
        let mut lines: Vec<Vec<&TextRec>> = Vec::new();
        for run in runs {
            match lines.last_mut() {
                Some(line) if near(line[0].baseline, run.baseline, 0.01) => line.push(run),
                _ => lines.push(vec![run]),
            }
        }
        assert_eq!(
            lines.len(),
            paras.len(),
            "{label}: shape {index} text lines {lines:#?}"
        );
        claimed += lines.len();
        for (para, line) in paras.iter().zip(&lines) {
            let joined: String = line.iter().map(|run| run.text.as_str()).collect();
            assert_eq!(joined.trim(), para.text, "{label}: shape {index}");
            let color = para.color.map_or(shape.font_color, |(_, rgb)| rgb);
            for run in line {
                assert!(
                    near(run.size, para.size as f64 / 100.0, 0.001),
                    "{label}: shape {index} {:?} size {}",
                    para.text,
                    run.size
                );
                assert_eq!(
                    run.color, color,
                    "{label}: shape {index} {:?} colour",
                    para.text
                );
                assert_eq!(
                    run.bold, para.bold,
                    "{label}: shape {index} {:?} bold",
                    para.text
                );
                assert!(
                    near(run.transform.rotation_deg(), 0.0, 0.001)
                        || near(run.transform.rotation_deg(), 360.0, 0.001),
                    "{label}: shape {index} {:?} text is turned",
                    para.text
                );
            }
            let left = line[0].x0;
            let right = line[line.len() - 1].x1;
            match para.align {
                "l" => assert!(
                    near(left, x0 + inset, 0.5),
                    "{label}: shape {index} {:?} starts at {left}, not {}",
                    para.text,
                    x0 + inset
                ),
                _ => assert!(
                    near((left + right) / 2.0, (x0 + x1) / 2.0, 0.5),
                    "{label}: shape {index} {:?} is not centred in {x0}..{x1}: {left}..{right}",
                    para.text
                ),
            }
        }
        // Middle anchoring: the block (first ascender to last descender,
        // roughly) sits round the box's middle.
        let first = lines[0][0];
        let last = lines[lines.len() - 1][0];
        let top = first.baseline - 0.8 * first.size;
        let bottom = last.baseline + 0.2 * last.size;
        assert!(
            near(
                (top + bottom) / 2.0,
                (y0 + y1) / 2.0,
                0.25 * first.size.max(last.size)
            ),
            "{label}: shape {index} text block {top}..{bottom} is not centred in {y0}..{y1}"
        );
    }
    let painted = scene
        .texts
        .iter()
        .filter(|run| !run.text.trim().is_empty())
        .count();
    assert!(
        painted >= claimed,
        "{label}: {painted} text runs for {claimed} lines"
    );
}

fn check_layout(name: &str, shapes: Vec<Sp>) {
    let drawing = drawing_of(&shapes);
    for format in FORMATS {
        for link in LINKS {
            let label = format!("{name} {format:?} {link:?}");
            let bytes = smartart_package(format, &drawing, link);
            converts(format, &bytes, &label);
            let scene = render_scene(format, &bytes);
            check_shapes(&label, &scene, &shapes);
            check_text(&label, &scene, &shapes);
        }
    }
}

// ------------------------------------------------------------------- tests

#[test]
fn list_converts_in_word_and_powerpoint() {
    check_layout("list", list());
}

#[test]
fn process_converts_in_word_and_powerpoint() {
    check_layout("process", process());
}

#[test]
fn cycle_converts_in_word_and_powerpoint() {
    check_layout("cycle", cycle());
}

#[test]
fn hierarchy_converts_in_word_and_powerpoint() {
    check_layout("hierarchy", hierarchy());
}

#[test]
fn relationship_converts_in_word_and_powerpoint() {
    check_layout("relationship", relationship());
}

#[test]
fn matrix_converts_in_word_and_powerpoint() {
    check_layout("matrix", matrix());
}

#[test]
fn pyramid_converts_in_word_and_powerpoint() {
    check_layout("pyramid", pyramid());
}

/// The same saved drawing gives the same shapes and text, at the same places
/// relative to the frame, in Word and in PowerPoint.
#[test]
fn word_and_powerpoint_match() {
    for (name, shapes) in [
        ("list", list()),
        ("process", process()),
        ("cycle", cycle()),
        ("hierarchy", hierarchy()),
        ("relationship", relationship()),
        ("matrix", matrix()),
        ("pyramid", pyramid()),
    ] {
        let drawing = drawing_of(&shapes);
        let slide = render_scene(
            OfficeFormat::Pptx,
            &smartart_package(OfficeFormat::Pptx, &drawing, SmartArtLink::Host),
        );
        let page = render_scene(
            OfficeFormat::Docx,
            &smartart_package(OfficeFormat::Docx, &drawing, SmartArtLink::Host),
        );
        assert_eq!(slide.paths.len(), page.paths.len(), "{name}: path count");
        assert_eq!(slide.texts.len(), page.texts.len(), "{name}: text count");
        // One translation (the frame's position) maps the slide onto the page.
        let (sx, sy, _, _) = slide.paths[0].page_bounds();
        let (wx, wy, _, _) = page.paths[0].page_bounds();
        let (dx, dy) = (wx - sx, wy - sy);
        for (index, (left, right)) in slide.paths.iter().zip(&page.paths).enumerate() {
            let (a0, b0, a1, b1) = left.page_bounds();
            let (c0, d0, c1, d1) = right.page_bounds();
            assert!(
                near(a0 + dx, c0, 0.01)
                    && near(b0 + dy, d0, 0.01)
                    && near(a1 + dx, c1, 0.01)
                    && near(b1 + dy, d1, 0.01),
                "{name}: path {index} differs: {left:?} / {right:?}"
            );
            assert_eq!(left.fill, right.fill, "{name}: path {index} fill");
            assert_eq!(left.stroked, right.stroked, "{name}: path {index} outline");
        }
        for (index, (left, right)) in slide.texts.iter().zip(&page.texts).enumerate() {
            assert_eq!(left.text, right.text, "{name}: text {index}");
            assert_eq!(left.gids, right.gids, "{name}: text {index} glyphs");
            assert_eq!(left.size, right.size, "{name}: text {index} size");
            assert_eq!(left.color, right.color, "{name}: text {index} colour");
            assert_eq!(left.bold, right.bold, "{name}: text {index} bold");
            let (lx, ly) = left.transform.apply((left.x0, left.baseline));
            let (rx, ry) = right.transform.apply((right.x0, right.baseline));
            assert!(
                near(lx + dx, rx, 0.01) && near(ly + dy, ry, 0.01),
                "{name}: text {index} {:?} moves: {lx},{ly} / {rx},{ry}",
                left.text
            );
        }
    }
}

/// SmartArt without a saved drawing is refused with `smart_art` in both
/// formats (Q35: the engine does not lay SmartArt out).
#[test]
fn no_drawing_refused() {
    let drawing = drawing_of(&list());
    for format in FORMATS {
        let bytes = smartart_package(format, &drawing, SmartArtLink::None);
        let detail = refuses(
            format,
            &bytes,
            UnsupportedCode::SmartArt,
            &format!("{format:?}"),
        );
        assert!(detail.contains("saved drawing"), "{format:?}: {detail}");
    }
}

/// SmartArt on an Excel sheet stays refused with `anchored_drawing` (Q36).
#[test]
fn excel_smartart_refused() {
    let drawing = drawing_of(&list());
    for link in LINKS {
        let bytes = smartart_package(OfficeFormat::Xlsx, &drawing, link);
        refuses(
            OfficeFormat::Xlsx,
            &bytes,
            UnsupportedCode::AnchoredDrawing,
            &format!("Excel {link:?}"),
        );
    }
}

/// A Word header is a host part too: its own relationships hold the link.
#[test]
fn word_header_smartart_converts() {
    let shapes = process();
    let drawing = drawing_of(&shapes);
    for link in LINKS {
        let label = format!("header {link:?}");
        let bytes = smartart_header_docx(&drawing, link);
        converts(OfficeFormat::Docx, &bytes, &label);
        let scene = render_scene(OfficeFormat::Docx, &bytes);
        let filled = scene
            .paths
            .iter()
            .filter(|path| path.fill.is_some())
            .count();
        assert!(filled >= shapes.len(), "{label}: {filled} filled paths");
        let words: String = scene.texts.iter().map(|run| run.text.as_str()).collect();
        for label_text in ["Plan", "Build", "Ship", "Body"] {
            assert!(words.contains(label_text), "{label}: {words:?}");
        }
    }
}

/// Rebuilds `bytes` with `edit` applied to its parts (names as the package
/// lists them, lower case).
fn edited(bytes: &[u8], edit: impl Fn(&mut Vec<(String, Vec<u8>)>)) -> Vec<u8> {
    let package = Package::open(bytes).expect("open package");
    let mut entries: Vec<(String, Vec<u8>)> = package
        .part_names()
        .map(|name| (name.to_string(), package.part(name).unwrap().to_vec()))
        .collect();
    edit(&mut entries);
    let refs: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
        .collect();
    zip_package(&refs)
}

fn replace_in(entries: &mut [(String, Vec<u8>)], part: &str, from: &str, to: &str) {
    let entry = entries
        .iter_mut()
        .find(|(name, _)| name == part)
        .unwrap_or_else(|| panic!("no part {part}"));
    let text = String::from_utf8(entry.1.clone()).unwrap();
    assert!(text.contains(from), "{part} has no {from:?}");
    entry.1 = text.replace(from, to).into_bytes();
}

/// A one-rectangle drawing in an unmistakable red.
fn red_drawing() -> String {
    smartart_drawing(
        r#"<dsp:sp modelId="{00000000-0000-0000-0000-00000000000A}"><dsp:nvSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvSpPr/></dsp:nvSpPr><dsp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="914400"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></dsp:spPr></dsp:sp>"#,
    )
}

fn has_fill(scene: &Scene, rgb: (u8, u8, u8)) -> bool {
    scene
        .paths
        .iter()
        .any(|path| path.fill.is_some_and(|(color, _)| color == rgb))
}

/// Decision 8: the host part's relationships are read first; a host
/// relationship with the id that is not a saved drawing is passed over for
/// the data part's.
#[test]
fn host_relationships_are_read_before_the_data_part() {
    let drawing = drawing_of(&list());
    for format in FORMATS {
        let (folder, host_rels) = match format {
            OfficeFormat::Pptx => ("ppt", "ppt/slides/_rels/slide1.xml.rels"),
            _ => ("word", "word/_rels/document.xml.rels"),
        };
        let data_rels = format!("{folder}/diagrams/_rels/data1.xml.rels");
        let override_part = format!(
            r#"<Override PartName="/{folder}/diagrams/drawing2.xml" ContentType="application/vnd.ms-office.drawingml.diagramDrawing+xml"/></Types>"#
        );
        let data_link = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId6" Type="http://schemas.microsoft.com/office/2007/relationships/diagramDrawing" Target="drawing2.xml"/></Relationships>"#;
        // Both parts link a drawing: the host's (the list) wins.
        let both = edited(
            &smartart_package(format, &drawing, SmartArtLink::Host),
            |entries| {
                replace_in(entries, "[content_types].xml", "</Types>", &override_part);
                entries.push((data_rels.clone(), data_link.as_bytes().to_vec()));
                entries.push((
                    format!("{folder}/diagrams/drawing2.xml"),
                    red_drawing().into_bytes(),
                ));
            },
        );
        let label = format!("{format:?} host and data");
        converts(format, &both, &label);
        let scene = render_scene(format, &both);
        assert!(has_fill(&scene, ACCENT1), "{label}: host drawing not drawn");
        assert!(
            !has_fill(&scene, (255, 0, 0)),
            "{label}: data drawing drawn"
        );

        // The host's rId6 is a hyperlink, not a drawing: the data part's
        // link wins.
        let unrelated = edited(
            &smartart_package(format, &drawing, SmartArtLink::Data),
            |entries| {
                replace_in(
                    entries,
                    host_rels,
                    "</Relationships>",
                    r#"<Relationship Id="rId6" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/" TargetMode="External"/></Relationships>"#,
                );
            },
        );
        let label = format!("{format:?} unrelated host id");
        converts(format, &unrelated, &label);
        assert!(
            has_fill(&render_scene(format, &unrelated), ACCENT1),
            "{label}: data drawing not drawn"
        );
    }
}

/// A drawing link that neither part holds, and a drawing with an element
/// outside the saved-drawing schema, are refused with `smart_art`.
#[test]
fn unresolved_or_unknown_drawings_refused() {
    let drawing = drawing_of(&list());
    for format in FORMATS {
        let host_rels = match format {
            OfficeFormat::Pptx => "ppt/slides/_rels/slide1.xml.rels",
            _ => "word/_rels/document.xml.rels",
        };
        let missing = edited(
            &smartart_package(format, &drawing, SmartArtLink::Host),
            |entries| {
                let entry = entries
                    .iter_mut()
                    .find(|(name, _)| name == host_rels)
                    .unwrap();
                let text = String::from_utf8(entry.1.clone()).unwrap();
                let start = text.find(r#"<Relationship Id="rId6""#).unwrap();
                let end = start + text[start..].find("/>").unwrap() + 2;
                entry.1 = format!("{}{}", &text[..start], &text[end..]).into_bytes();
            },
        );
        let detail = refuses(
            format,
            &missing,
            UnsupportedCode::SmartArt,
            &format!("{format:?} missing link"),
        );
        assert!(detail.contains("rId6"), "{format:?}: {detail}");

        let unknown = smartart_drawing(r#"<dsp:unknownShape/>"#);
        refuses(
            format,
            &smartart_package(format, &unknown, SmartArtLink::Host),
            UnsupportedCode::SmartArt,
            &format!("{format:?} unknown element"),
        );
    }
}

/// A `dsp:style` reference the theme does not have refuses with
/// `unknown_element`, naming `dsp:style`, in both formats.
#[test]
fn missing_theme_styles_refused() {
    let mut shapes = list();
    shapes[0].style = office_style(9, 1, 0, &scheme("lt1", ""));
    let drawing = drawing_of(&shapes);
    for format in FORMATS {
        let detail = refuses(
            format,
            &smartart_package(format, &drawing, SmartArtLink::Host),
            UnsupportedCode::UnknownElement,
            &format!("{format:?}"),
        );
        assert_eq!(
            detail, "dsp:style/a:lnRef idx 9 has no theme line style",
            "{format:?}"
        );
    }
}

/// A saved drawing's picture fill draws in both formats; a missing or
/// broken picture refuses with `profile()` agreeing, and a cropped one
/// refuses with `image_crop`.
#[test]
fn picture_fills_draw_or_refuse() {
    let png = {
        let deck = smartart_package(OfficeFormat::Pptx, &drawing_of(&list()), SmartArtLink::Host);
        Package::open(&deck)
            .expect("open deck")
            .part("ppt/media/image1.png")
            .expect("deck picture")
            .to_vec()
    };
    let shapes = list();
    let picture = |crop: &str| {
        let mut shapes = shapes.clone();
        shapes[0].fill = format!(
            r#"<a:blipFill><a:blip r:embed="rIdPic"/>{crop}<a:stretch><a:fillRect/></a:stretch></a:blipFill>"#
        );
        drawing_of(&shapes)
    };
    for format in FORMATS {
        let folder = match format {
            OfficeFormat::Pptx => "ppt",
            _ => "word",
        };
        let package = |drawing: &str, picture: Option<&[u8]>| {
            edited(
                &smartart_package(format, drawing, SmartArtLink::Host),
                |entries| {
                    entries.push((
                        format!("{folder}/diagrams/_rels/drawing1.xml.rels"),
                        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdPic" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/pic1.png"/></Relationships>"#
                            .to_vec(),
                    ));
                    if let Some(bytes) = picture {
                        entries.push((format!("{folder}/media/pic1.png"), bytes.to_vec()));
                        replace_in(
                            entries,
                            "[content_types].xml",
                            "</Types>",
                            &format!(
                                r#"<Override PartName="/{folder}/media/pic1.png" ContentType="image/png"/></Types>"#
                            ),
                        );
                    }
                },
            )
        };
        let label = format!("{format:?}");
        // Drawn: the picture fills the first box.
        let bytes = package(&picture(""), Some(&png));
        converts(format, &bytes, &label);
        let (left, top, right, bottom) = page_box(shapes[0].rect);
        let scene = render_scene(format, &bytes);
        assert!(
            scene.images.iter().any(|&(x0, y0, x1, y1)| {
                near(x0, left, 0.25)
                    && near(y0, top, 0.25)
                    && near(x1, right, 0.25)
                    && near(y1, bottom, 0.25)
            }),
            "{label}: picture not drawn in the box: {:?}",
            scene.images
        );
        // The picture part is missing.
        refuses(
            format,
            &package(&picture(""), None),
            UnsupportedCode::MissingRelationshipTarget,
            &label,
        );
        // The picture's bytes are broken.
        refuses(
            format,
            &package(&picture(""), Some(b"not a picture")),
            UnsupportedCode::ImageDecodeFailure,
            &label,
        );
        // A cropped picture fill.
        refuses(
            format,
            &package(&picture(r#"<a:srcRect l="10000"/>"#), Some(&png)),
            UnsupportedCode::ImageCrop,
            &label,
        );
    }
}

/// A shape link and a text link in a saved drawing become PDF links over
/// the shape and the text, in both formats.
#[test]
fn links_become_pdf_links() {
    let shapes = list();
    let drawing = drawing_of(&shapes)
        .replacen(
            r#"<dsp:nvSpPr><dsp:cNvPr id="0" name=""/>"#,
            r#"<dsp:nvSpPr><dsp:cNvPr id="0" name=""><a:hlinkClick r:id="rIdShape"/></dsp:cNvPr>"#,
            1,
        )
        .replacen(
            r#"<a:rPr lang="en-US" sz="2800" kern="1200"/><a:t>Item 2</a:t>"#,
            r#"<a:rPr lang="en-US" sz="2800" kern="1200"><a:hlinkClick r:id="rIdText"/></a:rPr><a:t>Item 2</a:t>"#,
            1,
        );
    assert!(drawing.contains("rIdText"), "the text link was not added");
    for format in FORMATS {
        let folder = match format {
            OfficeFormat::Pptx => "ppt",
            _ => "word",
        };
        let bytes = edited(
            &smartart_package(format, &drawing, SmartArtLink::Host),
            |entries| {
                entries.push((
                    format!("{folder}/diagrams/_rels/drawing1.xml.rels"),
                    br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdShape" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/shape" TargetMode="External"/><Relationship Id="rIdText" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/text" TargetMode="External"/></Relationships>"#
                        .to_vec(),
                ));
            },
        );
        let label = format!("{format:?}");
        converts(format, &bytes, &label);
        let out = convert(&bytes, format, &ConvertOptions::default()).expect("convert");
        let pdf = String::from_utf8_lossy(&out.pdf);
        for url in ["https://example.com/shape", "https://example.com/text"] {
            assert!(pdf.contains(url), "{label}: no PDF link to {url}");
        }
    }
}

/// A text box with its own rotation turns the text by it, about the box's
/// centre, whatever the shape's rotation (the box is placed in the drawing,
/// not in the shape).
#[test]
fn text_box_rotation_turns_the_text() {
    let mut shape = node(
        preset("rect", ""),
        (914_400, 914_400, 1_828_800, 914_400),
        5_400_000,
        vec![text("Turned", 2000)],
        (914_400, 914_400, 1_828_800, 914_400),
    );
    let upright = drawing_of(std::slice::from_ref(&shape));
    shape.text_box = None;
    let unboxed = drawing_of(std::slice::from_ref(&shape));
    let turned = smartart_drawing(&shape.xml(0).replace(
        "</dsp:sp>",
        r#"<dsp:txXfrm rot="5400000"><a:off x="914400" y="914400"/><a:ext cx="1828800" cy="914400"/></dsp:txXfrm></dsp:sp>"#,
    ));
    for format in FORMATS {
        let rotation = |drawing: &str| {
            let bytes = smartart_package(format, drawing, SmartArtLink::Host);
            converts(format, &bytes, &format!("{format:?}"));
            let scene = render_scene(format, &bytes);
            let run = scene
                .texts
                .iter()
                .find(|run| run.text.contains("Turned"))
                .expect("text drawn");
            run.transform.rotation_deg()
        };
        // An upright text box keeps the text upright on a turned shape.
        assert!(near(rotation(&upright), 0.0, 0.001), "{format:?} upright");
        // Its own rotation turns the text.
        assert!(near(rotation(&turned), 90.0, 0.001), "{format:?} turned");
        // With no text box the text turns with the shape, as in any shape.
        assert!(near(rotation(&unboxed), 90.0, 0.001), "{format:?} unboxed");
    }
}

/// Line spacing (`a:lnSpc`, which Office writes on SmartArt text) sets the
/// line pitch: a percentage scales the natural line box, points set it.
#[test]
fn line_spacing_sets_the_line_pitch() {
    let box_emu = (914_400, 457_200, 2_743_200, 1_828_800);
    let shape = node(
        preset("rect", ""),
        box_emu,
        0,
        vec![text("One", 2000), text("Two", 2000)],
        box_emu,
    );
    let xml = shape.xml(0).replace(
        r#"<a:spcAft><a:spcPct val="35000"/></a:spcAft>"#,
        r#"<a:spcAft><a:spcPct val="0"/></a:spcAft>"#,
    );
    let spaced = |spacing: &str| {
        smartart_drawing(&xml.replace(
            r#"<a:lnSpc><a:spcPct val="90000"/></a:lnSpc>"#,
            &format!("<a:lnSpc>{spacing}</a:lnSpc>"),
        ))
    };
    for format in FORMATS {
        let pitch = |drawing: String| {
            let bytes = smartart_package(format, &drawing, SmartArtLink::Host);
            converts(format, &bytes, &format!("{format:?}"));
            let scene = render_scene(format, &bytes);
            let baseline = |word: &str| {
                scene
                    .texts
                    .iter()
                    .find(|run| run.text.contains(word))
                    .expect("text drawn")
                    .baseline
            };
            baseline("Two") - baseline("One")
        };
        let single = pitch(spaced(r#"<a:spcPct val="100000"/>"#));
        let tight = pitch(spaced(r#"<a:spcPct val="90000"/>"#));
        let double = pitch(spaced(r#"<a:spcPct val="200000"/>"#));
        let exact = pitch(spaced(r#"<a:spcPts val="3000"/>"#));
        assert!(single > 20.0, "{format:?}: single pitch {single}");
        assert!(
            near(tight, single * 0.9, 0.01),
            "{format:?}: {tight} vs {single}"
        );
        assert!(
            near(double, single * 2.0, 0.01),
            "{format:?}: {double} vs {single}"
        );
        assert!(near(exact, 30.0, 0.01), "{format:?}: exact pitch {exact}");
    }
}

/// A run's `kern` (Office writes `kern="1200"`) is the smallest size the
/// run is kerned at; without it, text is kerned at every size.
#[test]
fn kerning_starts_at_the_run_kern_size() {
    let box_emu = (914_400, 457_200, 2_743_200, 914_400);
    let shape = node(
        preset("rect", ""),
        box_emu,
        0,
        vec![text("AVAVAV", 1000)],
        box_emu,
    );
    let xml = shape.xml(0);
    for format in FORMATS {
        let width = |kern: &str| {
            let drawing = smartart_drawing(&xml.replace(r#" kern="1200""#, kern));
            let bytes = smartart_package(format, &drawing, SmartArtLink::Host);
            converts(format, &bytes, &format!("{format:?}"));
            let scene = render_scene(format, &bytes);
            let run = scene
                .texts
                .iter()
                .find(|run| run.text.contains("AVAV"))
                .expect("text drawn");
            run.x1 - run.x0
        };
        // 10 pt text is below `kern="1200"` (12 pt): not kerned.
        let unkerned = width(r#" kern="1200""#);
        let kerned = width(r#" kern="0""#);
        let default = width("");
        assert!(
            kerned < unkerned - 0.1,
            "{format:?}: {kerned} vs {unkerned}"
        );
        assert!(
            near(default, kerned, 0.001),
            "{format:?}: {default} vs {kerned}"
        );
    }
}

/// A theme effect style's shadow is left out with `effect_omitted`, in
/// both formats, with `profile()` and `convert()` agreeing.
#[test]
fn style_effects_are_left_out_with_a_warning() {
    let mut shapes = list();
    for shape in &mut shapes {
        shape.style = office_style(2, 1, 3, &scheme("lt1", ""));
        shape.fill = solid(&scheme("accent1", NO_SHIFT));
    }
    // The theme's effect style 3 is an outer shadow; `a:effectLst` in the
    // shape would replace it, so these shapes carry none.
    let drawing = drawing_of(&shapes).replace("<a:effectLst/>", "");
    for format in FORMATS {
        let warnings = converts(
            format,
            &smartart_package(format, &drawing, SmartArtLink::Host),
            &format!("{format:?}"),
        );
        assert!(
            warnings.iter().any(|detail| detail.contains("a:outerShdw")),
            "{format:?}: {warnings:?}"
        );
    }
}

/// SmartArt text taller than its box overflows as a slide shape's text does:
/// centred text equally above and below, bottom-anchored text upward,
/// top-anchored text downward. The box is 36 pt tall; the six 18 pt words
/// wrap to one per line and fit the 180 pt box.
#[test]
fn overflowing_text_keeps_its_anchor() {
    let (x, y, w) = (914_400, 914_400, 914_400);
    let (short, tall) = (457_200, 2_286_000);
    let inset = pt(34_290);
    let top = ORIGIN.1 + pt(y);
    for format in FORMATS {
        let first_baseline = |anchor: &str, h: i64| {
            let shape = node(
                preset("rect", ""),
                (x, y, w, h),
                0,
                vec![text("one two three four five six", 1800)],
                (x, y, w, h),
            );
            let drawing = smartart_drawing(
                &shape
                    .xml(0)
                    .replace(r#"anchor="ctr""#, &format!(r#"anchor="{anchor}""#)),
            );
            let bytes = smartart_package(format, &drawing, SmartArtLink::Host);
            converts(format, &bytes, &format!("{format:?} {anchor}"));
            render_scene(format, &bytes)
                .texts
                .iter()
                .map(|run| run.baseline)
                .fold(f64::INFINITY, f64::min)
        };
        // The first line's offset below the block top, and the block's
        // height, from the tall box.
        let lead = first_baseline("t", tall) - (top + inset);
        let block = (top + pt(tall) - inset) - (first_baseline("b", tall) - lead);
        assert!(
            block > pt(short),
            "{format:?}: the words must overflow the short box: {block}"
        );
        let inside = pt(short) - 2.0 * inset;
        let t = first_baseline("t", short);
        assert!(
            near(t, top + inset + lead, 0.01),
            "{format:?}: top-anchored text starts at the top inset: {t}"
        );
        let ctr = first_baseline("ctr", short);
        assert!(
            near(ctr, top + inset + (inside - block) / 2.0 + lead, 0.01),
            "{format:?}: centred text overflows equally: {ctr}"
        );
        let b = first_baseline("b", short);
        assert!(
            near(b, top + pt(short) - inset - block + lead, 0.01),
            "{format:?}: bottom-anchored text overflows upward: {b}"
        );
    }
}

/// The text rectangle of a `name` preset `w` × `h` pt, relative to its box.
fn preset_text_rect(name: &str, w: f64, h: f64) -> (f64, f64, f64, f64) {
    let props = office_core::oxml::pml::ShapeProps {
        preset: Some(office_core::oxml::pml::PresetGeometry {
            name: name.to_string(),
            adjustments: Vec::new(),
        }),
        ..office_core::oxml::pml::ShapeProps::default()
    };
    let xfrm = office_core::oxml::pml::Xfrm {
        w_pt: w,
        h_pt: h,
        present: true,
        ..office_core::oxml::pml::Xfrm::default()
    };
    let rect = office_core::pptx::geometry::evaluate_shape(&props, xfrm)
        .expect("preset evaluates")
        .text_rect;
    (rect.x_pt, rect.y_pt, rect.w_pt, rect.h_pt)
}

/// `children` in a saved-drawing group flipped by `flip` whose box and child
/// space are both `rect`.
fn flipped_dsp_group(flip: &str, (x, y, cx, cy): Emu4, children: &str) -> String {
    format!(
        r#"<dsp:grpSp><dsp:nvGrpSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvGrpSpPr/></dsp:nvGrpSpPr><dsp:grpSpPr><a:xfrm {flip}><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/><a:chOff x="{x}" y="{y}"/><a:chExt cx="{cx}" cy="{cy}"/></a:xfrm></dsp:grpSpPr>{children}</dsp:grpSp>"#
    )
}

/// Asserts, in Word and PowerPoint, that the text "Flipped" in `drawing` is
/// drawn with the linear part `turn` and that its transform takes `from`
/// (page points) to `to`.
fn check_flipped_text(
    label: &str,
    drawing: &str,
    turn: [f64; 4],
    from: (f64, f64),
    to: (f64, f64),
) {
    for format in FORMATS {
        let bytes = smartart_package(format, drawing, SmartArtLink::Host);
        check_flipped_runs(
            &format!("{format:?} {label}"),
            format,
            &bytes,
            turn,
            from,
            to,
        );
    }
}

/// Asserts that the `format` file `bytes` converts and draws the text
/// "Flipped" with the linear part `turn`, its transform taking `from` (page
/// points) to `to`.
fn check_flipped_runs(
    label: &str,
    format: OfficeFormat,
    bytes: &[u8],
    turn: [f64; 4],
    from: (f64, f64),
    to: (f64, f64),
) {
    converts(format, bytes, label);
    let scene = render_scene(format, bytes);
    let runs: Vec<&TextRec> = scene
        .texts
        .iter()
        .filter(|run| run.text.contains("Flipped"))
        .collect();
    assert!(!runs.is_empty(), "{label}: the text is drawn");
    for run in runs {
        let [a, b, c, d, _, _] = run.transform.0;
        assert_eq!(
            [a, b, c, d].map(|value| value.round()),
            turn,
            "{label}: the text is not mirrored"
        );
        let moved = run.transform.apply(from);
        assert!(
            near(moved.0, to.0, 1e-6) && near(moved.1, to.1, 1e-6),
            "{label}: the text box lands at {moved:?}, not {to:?}"
        );
    }
}

const UPRIGHT: [f64; 4] = [1.0, 0.0, 0.0, 1.0];
const HALF_TURN: [f64; 4] = [-1.0, 0.0, 0.0, -1.0];
/// A 200 x 100 pt box 72 pt into the frame: centre (244, 194) on the page.
const FLIP_BOX: Emu4 = (914_400, 914_400, 2_540_000, 1_270_000);
const FLIP_CENTRE: (f64, f64) = (244.0, 194.0);

/// A right triangle over [`FLIP_BOX`] saying "Flipped", flipped by `flip`,
/// with the text box `text_box` or, without one, the geometry's text
/// rectangle.
fn flipped_triangle(flip: &str, text_box: Option<Emu4>) -> String {
    let mut shape = node(
        preset("rtTriangle", ""),
        FLIP_BOX,
        0,
        vec![text("Flipped", 1800)],
        FLIP_BOX,
    );
    shape.text_box = text_box;
    shape
        .xml(0)
        .replace("<a:xfrm>", &format!("<a:xfrm {flip}>"))
}

/// Where a text box or text rectangle's centre goes when the box flips
/// about [`FLIP_CENTRE`].
fn mirrored_about_centre((x, y): (f64, f64), flip_h: bool, flip_v: bool) -> (f64, f64) {
    (
        if flip_h { 2.0 * FLIP_CENTRE.0 - x } else { x },
        if flip_v { 2.0 * FLIP_CENTRE.1 - y } else { y },
    )
}

#[test]
fn flipped_shapes_without_a_text_box_never_mirror_their_text() {
    // With no saved text box the text sits in the geometry's text rectangle
    // and moves with the shape, as on a slide, but the letters are never
    // mirrored: a horizontal flip only moves them, a vertical flip turns
    // them upside down, and both flips are a half turn of the whole shape.
    let (x, y, w, h) = preset_text_rect("rtTriangle", 200.0, 100.0);
    let centre = (ORIGIN.0 + 72.0 + x + w / 2.0, ORIGIN.1 + 72.0 + y + h / 2.0);
    for (flip, turn, flip_h, flip_v) in [
        (r#"flipH="1""#, UPRIGHT, true, false),
        (r#"flipV="1""#, HALF_TURN, false, true),
        (r#"flipH="1" flipV="1""#, HALF_TURN, true, true),
    ] {
        check_flipped_text(
            flip,
            &smartart_drawing(&flipped_triangle(flip, None)),
            turn,
            centre,
            mirrored_about_centre(centre, flip_h, flip_v),
        );
    }
}

#[test]
fn text_in_flipped_smartart_groups_is_never_mirrored() {
    // Groups over FLIP_BOX. The whole transform decides, as on a slide: when
    // the flips of the groups, and of a shape without a text box, together
    // mirror, the text is mirrored back about its box's centre; flips that
    // cancel or make a half turn apply to the text as they are. A saved text
    // box is placed in the drawing, so its shape's own flips never move it.
    let (flip_h, flip_v, both) = (r#"flipH="1""#, r#"flipV="1""#, r#"flipH="1" flipV="1""#);
    // The saved text box: the box's top-left quarter, centre (194, 169).
    let quarter = (914_400, 914_400, 1_270_000, 635_000);
    let box_centre = (194.0, 169.0);
    let (x, y, w, h) = preset_text_rect("rtTriangle", 200.0, 100.0);
    let rect_centre = (ORIGIN.0 + 72.0 + x + w / 2.0, ORIGIN.1 + 72.0 + y + h / 2.0);
    let cases = [
        // label, group flip, shape flip, text box, turn, mirrored (h, v)
        (
            "flipH group, text box",
            flip_h,
            "",
            Some(quarter),
            UPRIGHT,
            (true, false),
        ),
        (
            "flipV group, text box",
            flip_v,
            "",
            Some(quarter),
            HALF_TURN,
            (false, true),
        ),
        (
            "flipH and flipV group, text box",
            both,
            "",
            Some(quarter),
            HALF_TURN,
            (true, true),
        ),
        (
            "flipH group, flipH shape, text box",
            flip_h,
            flip_h,
            Some(quarter),
            UPRIGHT,
            (true, false),
        ),
        (
            "flipH group, plain shape",
            flip_h,
            "",
            None,
            UPRIGHT,
            (true, false),
        ),
        (
            "flipV group, plain shape",
            flip_v,
            "",
            None,
            HALF_TURN,
            (false, true),
        ),
        (
            "flipH group, flipH shape",
            flip_h,
            flip_h,
            None,
            UPRIGHT,
            (false, false),
        ),
        (
            "flipV group, flipV shape",
            flip_v,
            flip_v,
            None,
            UPRIGHT,
            (false, false),
        ),
        (
            "flipH group, flipV shape",
            flip_h,
            flip_v,
            None,
            HALF_TURN,
            (true, true),
        ),
    ];
    for (label, group_flip, shape_flip, text_box, turn, (flip_h, flip_v)) in cases {
        let from = if text_box.is_some() {
            box_centre
        } else {
            rect_centre
        };
        check_flipped_text(
            label,
            &smartart_drawing(&flipped_dsp_group(
                group_flip,
                FLIP_BOX,
                &flipped_triangle(shape_flip, text_box),
            )),
            turn,
            from,
            mirrored_about_centre(from, flip_h, flip_v),
        );
    }
    // Groups nest: a flipV group in a flipH group is a half turn.
    check_flipped_text(
        "flipV group in a flipH group, text box",
        &smartart_drawing(&flipped_dsp_group(
            flip_h,
            FLIP_BOX,
            &flipped_dsp_group(flip_v, FLIP_BOX, &flipped_triangle("", Some(quarter))),
        )),
        HALF_TURN,
        box_centre,
        mirrored_about_centre(box_centre, true, true),
    );
}

/// A deck whose SmartArt frame draws `drawing`, with `frame_flip` on the
/// frame's `p:xfrm` and, given `group_flip`, in a slide group flipped by it
/// whose box and child space are both the frame's.
fn flipped_frame_deck(drawing: &str, frame_flip: &str, group_flip: Option<&str>) -> Vec<u8> {
    let (cx, cy) = SMARTART_EXTENT_EMU;
    let slide = "ppt/slides/slide1.xml";
    let deck = smartart_package(OfficeFormat::Pptx, drawing, SmartArtLink::Host);
    edited(&deck, |entries| {
        if !frame_flip.is_empty() {
            replace_in(
                entries,
                slide,
                "<p:xfrm>",
                &format!("<p:xfrm {frame_flip}>"),
            );
        }
        if let Some(flip) = group_flip {
            let group = format!(
                r#"<p:grpSp><p:nvGrpSpPr><p:cNvPr id="10" name="Group 10"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm {flip}><a:off x="914400" y="914400"/><a:ext cx="{cx}" cy="{cy}"/><a:chOff x="914400" y="914400"/><a:chExt cx="{cx}" cy="{cy}"/></a:xfrm></p:grpSpPr><p:graphicFrame>"#
            );
            replace_in(entries, slide, "<p:graphicFrame>", &group);
            replace_in(
                entries,
                slide,
                "</p:graphicFrame>",
                "</p:graphicFrame></p:grpSp>",
            );
        }
    })
}

#[test]
fn text_in_flipped_frames_and_slide_groups_is_never_mirrored() {
    // On a slide the SmartArt frame's flips, and those of the groups around
    // it, turn everything the drawing draws. They count with the drawing's
    // own flips, so the text is still never mirrored: a horizontal mirror
    // only moves it, and a vertical one turns it half a turn. Word frames
    // have neither.
    let (flip_h, flip_v, both) = (r#"flipH="1""#, r#"flipV="1""#, r#"flipH="1" flipV="1""#);
    let (cx, cy) = SMARTART_EXTENT_EMU;
    // The frame's centre on the page; the group shares the frame's box.
    let frame_centre = (ORIGIN.0 + pt(cx) / 2.0, ORIGIN.1 + pt(cy) / 2.0);
    let about_frame = |(x, y): (f64, f64), (flip_h, flip_v): (bool, bool)| {
        (
            if flip_h { 2.0 * frame_centre.0 - x } else { x },
            if flip_v { 2.0 * frame_centre.1 - y } else { y },
        )
    };
    // The saved text box: the box's top-left quarter, centre (194, 169).
    let quarter = (914_400, 914_400, 1_270_000, 635_000);
    let box_centre = (194.0, 169.0);
    let (x, y, w, h) = preset_text_rect("rtTriangle", 200.0, 100.0);
    let rect_centre = (ORIGIN.0 + 72.0 + x + w / 2.0, ORIGIN.1 + 72.0 + y + h / 2.0);
    let placements = [
        // label, frame flip, slide group flip, what they flip together (h, v)
        ("flipH frame", flip_h, None, (true, false)),
        ("flipV frame", flip_v, None, (false, true)),
        ("flipH and flipV frame", both, None, (true, true)),
        ("frame in a flipH group", "", Some(flip_h), (true, false)),
        (
            "flipH frame in a flipH group",
            flip_h,
            Some(flip_h),
            (false, false),
        ),
    ];
    let shapes = [
        // label, shape flip, text box, the text's centre, the shape's flips
        // that move the text (h, v)
        ("flipH shape", flip_h, None, rect_centre, (true, false)),
        (
            "plain shape, text box",
            "",
            Some(quarter),
            box_centre,
            (false, false),
        ),
        ("plain shape", "", None, rect_centre, (false, false)),
    ];
    for (placement, frame_flip, group_flip, outer) in placements {
        for (shape, shape_flip, text_box, from, own) in shapes {
            // All the flips together turn the text half a turn exactly when
            // they include a vertical one.
            let turn = if own.1 != outer.1 { HALF_TURN } else { UPRIGHT };
            check_flipped_runs(
                &format!("{placement}, {shape}"),
                OfficeFormat::Pptx,
                &flipped_frame_deck(
                    &smartart_drawing(&flipped_triangle(shape_flip, text_box)),
                    frame_flip,
                    group_flip,
                ),
                turn,
                from,
                about_frame(mirrored_about_centre(from, own.0, own.1), outer),
            );
        }
    }
}
