//! Fill and line opacity in Office PDFs (DK-21, ruling R16). A DrawingML
//! colour's `a:alpha` reaches the PDF as an ExtGState: `/ca` for fills and
//! text, `/CA` for lines, one state per distinct value on a page, set inside
//! `q`/`Q` so it never reaches later content. Opaque content writes no
//! transparency state at all. Covered: PowerPoint slide shapes, lines and
//! text; SmartArt in PowerPoint and Word, where a see-through Venn circle
//! drawn over another circle's text keeps that text visible; chart fills and
//! lines in Word, PowerPoint and Excel; Excel drawing shapes. Gradient stops
//! stay opaque in one smooth shading.

use office_core::testkit::{
    PPTX_THEME, SmartArtLink, chart_package, one_shape_pptx, preset_sp, smartart_drawing,
    smartart_package, zip_package,
};
use office_core::{ConvertOptions, OfficeFormat, convert, profile};
use std::collections::BTreeMap;

const ACCENT1: (u8, u8, u8) = (0x44, 0x72, 0xC4);
const BLACK: (u8, u8, u8) = (0, 0, 0);
const WHITE: (u8, u8, u8) = (0xFF, 0xFF, 0xFF);
const RED: (u8, u8, u8) = (0xC0, 0, 0);

const C_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/chart";
const A_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const R_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

// ------------------------------------------------------------ reading PDFs

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|position| position + from)
}

/// Where indirect object `id` starts, just after its `N 0 obj` line.
fn object_start(pdf: &[u8], id: u32) -> usize {
    let head = format!("\n{id} 0 obj\n");
    find(pdf, head.as_bytes(), 0).unwrap_or_else(|| panic!("object {id} is missing")) + head.len()
}

/// The text of a dictionary object (`N 0 obj` … `endobj`).
fn object(pdf: &[u8], id: u32) -> String {
    let start = object_start(pdf, id);
    let end = find(pdf, b"endobj", start).expect("endobj");
    String::from_utf8_lossy(&pdf[start..end]).into_owned()
}

/// The decoded data of stream object `id`.
fn stream(pdf: &[u8], id: u32) -> Vec<u8> {
    const OPEN: &[u8] = b">>\nstream\n";
    let start = object_start(pdf, id);
    let dict_end = find(pdf, OPEN, start).expect("a stream object");
    let dict = String::from_utf8_lossy(&pdf[start..dict_end]).into_owned();
    let length: usize = first_word(&dict, "/Length ")
        .and_then(|word| word.parse().ok())
        .expect("stream /Length");
    let data = &pdf[dict_end + OPEN.len()..dict_end + OPEN.len() + length];
    if dict.contains("/FlateDecode") {
        miniz_oxide::inflate::decompress_to_vec_zlib(data).expect("the stream inflates")
    } else {
        data.to_vec()
    }
}

/// The word after `key` in `text`.
fn first_word<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.split_once(key)?.1.split_whitespace().next()
}

/// The PDF with every stream's data left out: its dictionaries and operators
/// only, so a search cannot hit compressed bytes.
fn dictionaries(pdf: &[u8]) -> String {
    let mut out = Vec::new();
    let mut cursor = 0;
    while let Some(start) = find(pdf, b"stream\n", cursor) {
        out.extend_from_slice(&pdf[cursor..start]);
        cursor = find(pdf, b"endstream", start).expect("endstream") + b"endstream".len();
    }
    out.extend_from_slice(&pdf[cursor..]);
    String::from_utf8_lossy(&out).into_owned()
}

/// The page objects, in order.
fn pages(pdf: &[u8]) -> Vec<u32> {
    let text = dictionaries(pdf);
    let kids = text
        .split_once("/Kids [")
        .and_then(|(_, rest)| rest.split_once(']'))
        .expect("a page tree")
        .0;
    kids.split_whitespace()
        .step_by(3)
        .map(|id| id.parse().expect("a page reference"))
        .collect()
}

/// An ExtGState a page names: its fill (`/ca`) and stroke (`/CA`)
/// opacity, and whether it installs a soft mask.
#[derive(Debug, Clone, Copy, PartialEq)]
struct State {
    ca: Option<f32>,
    stroke_ca: Option<f32>,
    soft_mask: bool,
}

/// The page's `/ExtGState` resources by name.
fn states(pdf: &[u8], page: u32) -> BTreeMap<String, State> {
    let dict = object(pdf, page);
    let Some((_, rest)) = dict.split_once("/ExtGState <<") else {
        return BTreeMap::new();
    };
    let block = rest.split_once(">>").expect("end of /ExtGState").0;
    let words: Vec<&str> = block.split_whitespace().collect();
    words
        .chunks(4)
        .map(|entry| {
            let name = entry[0].trim_start_matches('/').to_string();
            let text = object(pdf, entry[1].parse().expect("a state reference"));
            let number = |key: &str| {
                first_word(&text, &format!("/{key} ")).map(|value| value.parse().expect("a number"))
            };
            let state = State {
                ca: number("ca"),
                stroke_ca: number("CA"),
                soft_mask: text.contains("/SMask"),
            };
            (name, state)
        })
        .collect()
}

/// The page's states that set an opacity.
fn opacity_states(pdf: &[u8], page: u32) -> Vec<State> {
    states(pdf, page)
        .into_values()
        .filter(|state| state.ca.is_some() || state.stroke_ca.is_some())
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f32),
    Name(String),
    Operator(String),
    /// A string, an array bracket or a dictionary bracket.
    Other,
}

fn is_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || byte == 0
        || matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

fn tokens(content: &[u8]) -> Vec<Token> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < content.len() {
        let byte = content[i];
        if byte.is_ascii_whitespace() || byte == 0 {
            i += 1;
        } else if byte == b'%' {
            while i < content.len() && content[i] != b'\n' {
                i += 1;
            }
        } else if byte == b'(' {
            let mut depth = 0;
            while i < content.len() {
                match content[i] {
                    b'\\' => i += 1,
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            out.push(Token::Other);
        } else if content[i..].starts_with(b"<<") || content[i..].starts_with(b">>") {
            i += 2;
            out.push(Token::Other);
        } else if byte == b'<' {
            while i < content.len() && content[i] != b'>' {
                i += 1;
            }
            i += 1;
            out.push(Token::Other);
        } else if matches!(byte, b'[' | b']' | b'{' | b'}') {
            i += 1;
            out.push(Token::Other);
        } else {
            let name = byte == b'/';
            let start = if name { i + 1 } else { i };
            i = start;
            while i < content.len() && !is_delimiter(content[i]) {
                i += 1;
            }
            let word = String::from_utf8_lossy(&content[start..i]).into_owned();
            out.push(if name {
                Token::Name(word)
            } else {
                match word.parse() {
                    Ok(number) => Token::Number(number),
                    Err(_) => Token::Operator(word),
                }
            });
        }
    }
    out
}

/// One painting operation in a page's content stream, and the graphics
/// state it ran with.
#[derive(Debug, Clone)]
struct Paint {
    /// The operator: `f`, `f*`, `B`, `B*`, `S`, `Tj`, `TJ`, ….
    op: String,
    fill: (u8, u8, u8),
    stroke: (u8, u8, u8),
    /// The fill (`/ca`) and stroke (`/CA`) opacity in force.
    ca: f32,
    stroke_ca: f32,
    /// The painted path's bounds in PDF user space; a text run's origin.
    bounds: [f32; 4],
    /// Text rendering mode 3 (the invisible text layer).
    invisible: bool,
}

impl Paint {
    fn fills(&self) -> bool {
        matches!(self.op.as_str(), "f" | "F" | "f*" | "B" | "B*" | "b" | "b*")
    }

    fn strokes(&self) -> bool {
        matches!(self.op.as_str(), "S" | "s" | "B" | "B*" | "b" | "b*")
    }

    fn visible_text(&self) -> bool {
        matches!(self.op.as_str(), "Tj" | "TJ" | "'" | "\"") && !self.invisible
    }

    fn origin(&self) -> (f32, f32) {
        (self.bounds[0], self.bounds[1])
    }

    fn covers(&self, (x, y): (f32, f32)) -> bool {
        let [x0, y0, x1, y1] = self.bounds;
        (x0..=x1).contains(&x) && (y0..=y1).contains(&y)
    }
}

/// `(x, y)` through `[a, b, c, d, e, f]`.
fn apply(m: [f32; 6], x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// `first` then `then` (the PDF `cm` rule: CTM' = M × CTM).
fn concat(m: [f32; 6], ctm: [f32; 6]) -> [f32; 6] {
    [
        m[0] * ctm[0] + m[1] * ctm[2],
        m[0] * ctm[1] + m[1] * ctm[3],
        m[2] * ctm[0] + m[3] * ctm[2],
        m[2] * ctm[1] + m[3] * ctm[3],
        m[4] * ctm[0] + m[5] * ctm[2] + ctm[4],
        m[4] * ctm[1] + m[5] * ctm[3] + ctm[5],
    ]
}

/// Every painting operation on the first page, in order, with the opacity
/// the page's `gs` operators put in force. Panics on an unbalanced `Q`, a
/// `gs` naming no resource, `q` or `Q` inside a text object, or `q`, `Q` or
/// `gs` inside a path (PDF allows none of these).
fn trace(pdf: &[u8]) -> Vec<Paint> {
    #[derive(Clone, Copy)]
    struct Graphics {
        ctm: [f32; 6],
        fill: (u8, u8, u8),
        stroke: (u8, u8, u8),
        ca: f32,
        stroke_ca: f32,
        render: i32,
    }
    const IDENTITY: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let page = pages(pdf)[0];
    let states = states(pdf, page);
    let contents = first_word(&object(pdf, page), "/Contents ")
        .and_then(|id| id.parse().ok())
        .expect("page contents");
    let mut graphics = Graphics {
        ctm: IDENTITY,
        fill: BLACK,
        stroke: BLACK,
        ca: 1.0,
        stroke_ca: 1.0,
        render: 0,
    };
    let mut saved = Vec::new();
    let mut numbers: Vec<f32> = Vec::new();
    let mut name = String::new();
    let mut path: Option<[f32; 4]> = None;
    let mut text_matrix = IDENTITY;
    let mut in_text = false;
    let mut paints = Vec::new();
    let rgb = |numbers: &[f32]| {
        let channel = |value: f32| (value * 255.0).round() as u8;
        (
            channel(numbers[0]),
            channel(numbers[1]),
            channel(numbers[2]),
        )
    };
    for token in tokens(&stream(pdf, contents)) {
        let op = match token {
            Token::Number(number) => {
                numbers.push(number);
                continue;
            }
            Token::Name(word) => {
                name = word;
                continue;
            }
            Token::Other => continue,
            Token::Operator(op) => op,
        };
        if matches!(op.as_str(), "q" | "Q" | "gs") {
            assert!(path.is_none(), "{op} inside a path");
        }
        if matches!(op.as_str(), "q" | "Q") {
            assert!(!in_text, "{op} inside a text object");
        }
        let mut extend = |x: f32, y: f32| {
            let (x, y) = apply(graphics.ctm, x, y);
            path = Some(match path {
                None => [x, y, x, y],
                Some([x0, y0, x1, y1]) => [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
            });
        };
        match op.as_str() {
            "q" => saved.push(graphics),
            "Q" => graphics = saved.pop().expect("a Q without its q"),
            "cm" => {
                let m = [
                    numbers[0], numbers[1], numbers[2], numbers[3], numbers[4], numbers[5],
                ];
                graphics.ctm = concat(m, graphics.ctm);
            }
            "rg" => graphics.fill = rgb(&numbers),
            "RG" => graphics.stroke = rgb(&numbers),
            "g" => graphics.fill = rgb(&[numbers[0]; 3]),
            "G" => graphics.stroke = rgb(&[numbers[0]; 3]),
            "gs" => {
                let state = states
                    .get(&name)
                    .unwrap_or_else(|| panic!("gs names no resource /{name}"));
                if let Some(ca) = state.ca {
                    graphics.ca = ca;
                }
                if let Some(ca) = state.stroke_ca {
                    graphics.stroke_ca = ca;
                }
            }
            "m" | "l" | "c" | "v" | "y" => {
                for point in numbers.chunks(2) {
                    extend(point[0], point[1]);
                }
            }
            "re" => {
                let [x, y, w, h] = [numbers[0], numbers[1], numbers[2], numbers[3]];
                for (px, py) in [(x, y), (x + w, y), (x, y + h), (x + w, y + h)] {
                    extend(px, py);
                }
            }
            "n" => path = None,
            "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "S" | "s" => {
                paints.push(Paint {
                    op,
                    fill: graphics.fill,
                    stroke: graphics.stroke,
                    ca: graphics.ca,
                    stroke_ca: graphics.stroke_ca,
                    bounds: path.take().expect("a path to paint"),
                    invisible: false,
                });
            }
            "BT" => {
                in_text = true;
                text_matrix = IDENTITY;
            }
            "ET" => in_text = false,
            "Tm" => {
                text_matrix = [
                    numbers[0], numbers[1], numbers[2], numbers[3], numbers[4], numbers[5],
                ];
            }
            "Tr" => graphics.render = numbers[0] as i32,
            "Tj" | "TJ" | "'" | "\"" => {
                let (x, y) = apply(graphics.ctm, text_matrix[4], text_matrix[5]);
                paints.push(Paint {
                    op,
                    fill: graphics.fill,
                    stroke: graphics.stroke,
                    ca: graphics.ca,
                    stroke_ca: graphics.stroke_ca,
                    bounds: [x, y, x, y],
                    invisible: graphics.render == 3,
                });
            }
            _ => {}
        }
        numbers.clear();
    }
    assert!(saved.is_empty(), "a q without its Q");
    paints
}

// --------------------------------------------------------------- the files

/// Asserts that `bytes` converts with `profile()` agreeing; returns the PDF.
fn converted(format: OfficeFormat, bytes: &[u8], label: &str) -> Vec<u8> {
    let prof = profile(bytes, format).unwrap_or_else(|error| panic!("{label}: {error}"));
    assert!(prof.supported, "{label} refused: {:?}", prof.reasons);
    convert(bytes, format, &ConvertOptions::default())
        .unwrap_or_else(|error| panic!("{label} did not convert: {error:?}"))
        .pdf
}

fn srgb(hex: &str, alpha: Option<u32>) -> String {
    match alpha {
        Some(alpha) => format!(r#"<a:srgbClr val="{hex}"><a:alpha val="{alpha}"/></a:srgbClr>"#),
        None => format!(r#"<a:srgbClr val="{hex}"/>"#),
    }
}

/// A deck with a filled, outlined ellipse and an outlined rectangle with
/// no fill, at the given fill and outline opacities (100 000ths).
fn ellipse_and_frame(fill_alpha: Option<u32>, line_alpha: Option<u32>) -> Vec<u8> {
    let ellipse = preset_sp(
        2,
        "ellipse",
        (914_400, 914_400, 2_743_200, 1_828_800),
        &format!(
            r#"<a:solidFill>{}</a:solidFill><a:ln w="12700"><a:solidFill>{}</a:solidFill></a:ln>"#,
            srgb("4472C4", fill_alpha),
            srgb("1F3864", None)
        ),
        "",
        "",
    );
    let frame = preset_sp(
        3,
        "rect",
        (914_400, 3_200_400, 2_743_200, 1_371_600),
        &format!(
            r#"<a:noFill/><a:ln w="38100"><a:solidFill>{}</a:solidFill></a:ln>"#,
            srgb("C00000", line_alpha)
        ),
        "",
        "",
    );
    one_shape_pptx(&format!("{ellipse}{frame}"))
}

/// One saved SmartArt Venn circle (1.5 M EMU across, frame-relative
/// top-left corner `(x, y)`) as Office writes it: accent 1 at 50 %
/// opacity, a white outline, and one line of 10 pt text in `text_color`
/// laid out in `text_box`.
fn venn_circle(
    index: usize,
    (x, y): (i64, i64),
    text: &str,
    text_color: &str,
    (tx, ty, tw, th): (i64, i64, i64, i64),
) -> String {
    const SIZE: i64 = 1_500_000;
    const NO_SHIFT: &str =
        r#"<a:hueOff val="0"/><a:satOff val="0"/><a:lumOff val="0"/><a:alphaOff val="0"/>"#;
    let black = r#"<a:scrgbClr r="0" g="0" b="0"/>"#;
    format!(
        concat!(
            r#"<dsp:sp modelId="{{6E1C3F20-8A4B-4D2E-9F10-{index:012}}}"><dsp:nvSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvSpPr/></dsp:nvSpPr>"#,
            r#"<dsp:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{size}" cy="{size}"/></a:xfrm><a:prstGeom prst="ellipse"><a:avLst/></a:prstGeom>"#,
            r#"<a:solidFill><a:schemeClr val="accent1"><a:alpha val="50000"/>{shift}</a:schemeClr></a:solidFill>"#,
            r#"<a:ln w="12700" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="lt1">{shift}</a:schemeClr></a:solidFill><a:prstDash val="solid"/><a:miter lim="800000"/></a:ln><a:effectLst/></dsp:spPr>"#,
            r#"<dsp:style><a:lnRef idx="2">{black}</a:lnRef><a:fillRef idx="1">{black}</a:fillRef><a:effectRef idx="0">{black}</a:effectRef><a:fontRef idx="minor"><a:schemeClr val="lt1"/></a:fontRef></dsp:style>"#,
            r#"<dsp:txBody><a:bodyPr spcFirstLastPara="0" vert="horz" wrap="square" lIns="0" tIns="0" rIns="0" bIns="0" numCol="1" spcCol="1270" anchor="ctr" anchorCtr="0"><a:noAutofit/></a:bodyPr><a:lstStyle/>"#,
            r#"<a:p><a:pPr marL="0" lvl="0" indent="0" algn="ctr" defTabSz="444500"><a:lnSpc><a:spcPct val="90000"/></a:lnSpc><a:spcBef><a:spcPct val="0"/></a:spcBef><a:spcAft><a:spcPct val="35000"/></a:spcAft><a:buNone/></a:pPr>"#,
            r#"<a:r><a:rPr lang="en-US" sz="1000" kern="1200"><a:solidFill>{text_color}</a:solidFill></a:rPr><a:t>{text}</a:t></a:r></a:p></dsp:txBody>"#,
            r#"<dsp:txXfrm><a:off x="{tx}" y="{ty}"/><a:ext cx="{tw}" cy="{th}"/></dsp:txXfrm></dsp:sp>"#,
        ),
        index = index,
        x = x,
        y = y,
        size = SIZE,
        shift = NO_SHIFT,
        black = black,
        text_color = text_color,
        text = text,
        tx = tx,
        ty = ty,
        tw = tw,
        th = th,
    )
}

/// Office's Basic Venn: three see-through circles. The first circle's
/// label is black and sits in its overlap with the second circle, which is
/// drawn after it; the other labels are white, in the middle of their
/// circles.
fn venn() -> String {
    let white = r#"<a:schemeClr val="lt1"/>"#;
    let black = r#"<a:schemeClr val="tx1"/>"#;
    let centred = |(x, y): (i64, i64)| (x, y, 1_500_000, 1_500_000);
    smartart_drawing(
        &[
            // The lens of circles 1 and 2 is centred at (2 518 200, 1 339 711).
            venn_circle(
                0,
                (1_993_200, 200_000),
                "Plan",
                black,
                (2_318_200, 1_239_711, 400_000, 200_000),
            ),
            venn_circle(
                1,
                (1_543_200, 979_423),
                "Build",
                white,
                centred((1_543_200, 979_423)),
            ),
            venn_circle(
                2,
                (2_443_200, 979_423),
                "Test",
                white,
                centred((2_443_200, 979_423)),
            ),
        ]
        .concat(),
    )
}

/// A column chart whose bars are 50 % opaque accent 1 and whose gridlines
/// are 40 % opaque red.
fn see_through_chart() -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
            "\n",
            r#"<c:chartSpace xmlns:c="{c}" xmlns:a="{a}" xmlns:r="{r}"><c:chart><c:autoTitleDeleted val="1"/><c:plotArea><c:layout/>"#,
            r#"<c:barChart><c:barDir val="col"/><c:grouping val="clustered"/><c:varyColors val="0"/>"#,
            r#"<c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>North</c:v></c:tx><c:spPr><a:solidFill>{bar}</a:solidFill></c:spPr>"#,
            r#"<c:cat><c:strLit><c:ptCount val="2"/><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt></c:strLit></c:cat>"#,
            r#"<c:val><c:numLit><c:formatCode>General</c:formatCode><c:ptCount val="2"/><c:pt idx="0"><c:v>12</c:v></c:pt><c:pt idx="1"><c:v>15</c:v></c:pt></c:numLit></c:val></c:ser>"#,
            r#"<c:gapWidth val="150"/><c:axId val="111"/><c:axId val="222"/></c:barChart>"#,
            r#"<c:catAx><c:axId val="111"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="b"/><c:crossAx val="222"/></c:catAx>"#,
            r#"<c:valAx><c:axId val="222"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="l"/>"#,
            r#"<c:majorGridlines><c:spPr><a:ln w="9525"><a:solidFill>{grid}</a:solidFill></a:ln></c:spPr></c:majorGridlines><c:crossAx val="111"/></c:valAx>"#,
            r#"</c:plotArea><c:plotVisOnly val="1"/></c:chart></c:chartSpace>"#,
        ),
        c = C_NS,
        a = A_NS,
        r = R_NS,
        bar = srgb("4472C4", Some(50_000)),
        grid = srgb("C00000", Some(40_000)),
    )
}

/// A workbook whose sheet holds 1 in A1 and one drawing shape (`sp`, an
/// `xdr:sp` element) anchored absolutely.
fn workbook_with_shape(sp: &str) -> Vec<u8> {
    const SHEET_NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    let content_types = r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/><Override PartName="/xl/drawings/drawing1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawing+xml"/></Types>"#;
    let root_rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let workbook = format!(
        r#"<?xml version="1.0"?><workbook xmlns="{SHEET_NS}" xmlns:r="{R_NS}"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#
    );
    let workbook_rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/></Relationships>"#;
    let sheet = format!(
        r#"<?xml version="1.0"?><worksheet xmlns="{SHEET_NS}" xmlns:r="{R_NS}"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData><drawing r:id="rIdDraw"/></worksheet>"#
    );
    let sheet_rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdDraw" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing" Target="../drawings/drawing1.xml"/></Relationships>"#;
    let drawing = format!(
        r#"<?xml version="1.0"?><xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing" xmlns:a="{A_NS}"><xdr:absoluteAnchor><xdr:pos x="12700" y="254000"/><xdr:ext cx="1828800" cy="914400"/>{sp}<xdr:clientData/></xdr:absoluteAnchor></xdr:wsDr>"#
    );
    let drawing_rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"/>"#;
    zip_package(&[
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", root_rels.as_bytes()),
        ("xl/workbook.xml", workbook.as_bytes()),
        ("xl/_rels/workbook.xml.rels", workbook_rels.as_bytes()),
        ("xl/theme/theme1.xml", PPTX_THEME.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
        ("xl/worksheets/_rels/sheet1.xml.rels", sheet_rels.as_bytes()),
        ("xl/drawings/drawing1.xml", drawing.as_bytes()),
        (
            "xl/drawings/_rels/drawing1.xml.rels",
            drawing_rels.as_bytes(),
        ),
    ])
}

// ------------------------------------------------------------------ tests

#[test]
fn slide_shape_fill_and_line_opacity_reach_the_pdf() {
    let pdf = converted(
        OfficeFormat::Pptx,
        &ellipse_and_frame(Some(50_000), Some(40_000)),
        "see-through shapes",
    );
    let page = pages(&pdf)[0];
    let opacity = opacity_states(&pdf, page);
    assert!(
        opacity.iter().any(|state| state.ca == Some(0.5)),
        "no /ca 0.5 state: {opacity:?}"
    );
    assert!(
        opacity.iter().any(|state| state.stroke_ca == Some(0.4)),
        "no /CA 0.4 state: {opacity:?}"
    );

    let paints = trace(&pdf);
    let fills: Vec<&Paint> = paints
        .iter()
        .filter(|paint| paint.fills() && paint.fill == ACCENT1)
        .collect();
    assert_eq!(fills.len(), 1, "the ellipse is filled once: {paints:?}");
    assert_eq!(fills[0].ca, 0.5, "the ellipse fill: {:?}", fills[0]);
    let outline = paints
        .iter()
        .find(|paint| paint.strokes() && paint.stroke == (0x1F, 0x38, 0x64))
        .expect("the ellipse outline");
    assert_eq!(outline.stroke_ca, 1.0, "an opaque outline: {outline:?}");
    let frame = paints
        .iter()
        .find(|paint| paint.strokes() && paint.stroke == RED)
        .expect("the frame outline");
    assert_eq!(frame.stroke_ca, 0.4, "the frame outline: {frame:?}");
}

#[test]
fn opaque_content_writes_no_transparency_state() {
    let pdf = converted(
        OfficeFormat::Pptx,
        &ellipse_and_frame(None, None),
        "opaque shapes",
    );
    let text = dictionaries(&pdf);
    assert!(
        !text.contains("/ExtGState") && !text.contains("/ca ") && !text.contains("/CA "),
        "an opaque slide wrote a transparency state"
    );
    let page = pages(&pdf)[0];
    let contents = first_word(&object(&pdf, page), "/Contents ")
        .and_then(|id| id.parse().ok())
        .expect("page contents");
    let content = String::from_utf8_lossy(&stream(&pdf, contents)).into_owned();
    assert!(!content.contains(" gs\n"), "{content}");
    assert!(
        trace(&pdf)
            .iter()
            .all(|paint| paint.ca == 1.0 && paint.stroke_ca == 1.0)
    );
}

#[test]
fn each_distinct_opacity_is_one_state_and_never_reaches_later_content() {
    let square = |id: u32, x: i64, hex: &str, alpha: Option<u32>| {
        preset_sp(
            id,
            "rect",
            (x, 914_400, 914_400, 914_400),
            &format!("<a:solidFill>{}</a:solidFill>", srgb(hex, alpha)),
            "",
            "",
        )
    };
    let deck = one_shape_pptx(
        &[
            square(2, 914_400, "FF0000", Some(50_000)),
            square(3, 2_286_000, "00FF00", Some(50_000)),
            square(4, 3_657_600, "0000FF", Some(30_000)),
            square(5, 5_029_200, "000000", None),
        ]
        .concat(),
    );
    let pdf = converted(OfficeFormat::Pptx, &deck, "four squares");
    let opacity = opacity_states(&pdf, pages(&pdf)[0]);
    let mut fill_opacities: Vec<f32> = opacity.iter().filter_map(|state| state.ca).collect();
    fill_opacities.sort_by(f32::total_cmp);
    assert_eq!(fill_opacities, vec![0.3, 0.5], "{opacity:?}");

    let paints = trace(&pdf);
    let fill_of = |rgb: (u8, u8, u8)| {
        paints
            .iter()
            .find(|paint| paint.fills() && paint.fill == rgb)
            .unwrap_or_else(|| panic!("no fill in {rgb:?}"))
            .ca
    };
    assert_eq!(fill_of((0xFF, 0, 0)), 0.5);
    assert_eq!(fill_of((0, 0xFF, 0)), 0.5);
    assert_eq!(fill_of((0, 0, 0xFF)), 0.3);
    assert_eq!(fill_of(BLACK), 1.0, "opacity reached a later shape");
}

#[test]
fn slide_text_opacity_reaches_the_pdf() {
    let shape = format!(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="Text 2"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="914400" y="914400"/><a:ext cx="4572000" cy="914400"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US" sz="2400"><a:solidFill>{}</a:solidFill></a:rPr><a:t>Half seen</a:t></a:r></a:p></p:txBody></p:sp>"#,
        srgb("C00000", Some(50_000))
    );
    let pdf = converted(
        OfficeFormat::Pptx,
        &one_shape_pptx(&shape),
        "see-through text",
    );
    let paints = trace(&pdf);
    let text: Vec<&Paint> = paints.iter().filter(|paint| paint.visible_text()).collect();
    assert!(!text.is_empty(), "no visible text: {paints:?}");
    for run in text {
        assert_eq!((run.fill, run.ca), (RED, 0.5), "{run:?}");
    }
}

#[test]
fn smartart_venn_circles_are_see_through_in_word_and_powerpoint() {
    let drawing = venn();
    for format in [OfficeFormat::Pptx, OfficeFormat::Docx] {
        let label = format!("{format:?} Venn");
        let bytes = smartart_package(format, &drawing, SmartArtLink::Host);
        let pdf = converted(format, &bytes, &label);
        let opacity = opacity_states(&pdf, pages(&pdf)[0]);
        assert!(
            opacity.iter().any(|state| state.ca == Some(0.5)),
            "{label}: no /ca 0.5 state: {opacity:?}"
        );

        let paints = trace(&pdf);
        let circles: Vec<&Paint> = paints
            .iter()
            .filter(|paint| paint.fills() && paint.fill == ACCENT1)
            .collect();
        assert_eq!(circles.len(), 3, "{label}: {paints:?}");
        for circle in &circles {
            assert_eq!(circle.ca, 0.5, "{label}: circle fill {circle:?}");
            if circle.strokes() {
                assert_eq!(circle.stroke_ca, 1.0, "{label}: white outline {circle:?}");
            }
        }

        // The first circle's black label lies inside the second circle,
        // which is painted after it: that fill must let the label show.
        let labels: Vec<(usize, &Paint)> = paints
            .iter()
            .enumerate()
            .filter(|(_, paint)| paint.visible_text() && paint.fill == BLACK)
            .collect();
        assert!(!labels.is_empty(), "{label}: no black label: {paints:?}");
        for (index, text) in labels {
            let origin = text.origin();
            let covering: Vec<&Paint> = paints[index + 1..]
                .iter()
                .filter(|paint| paint.fills() && paint.covers(origin))
                .collect();
            assert!(
                !covering.is_empty(),
                "{label}: nothing is painted over the label at {origin:?}"
            );
            let second = covering[0];
            let [x0, y0, x1, y1] = second.bounds;
            let (cx, cy, radius) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0, (x1 - x0) / 2.0);
            assert!(
                (origin.0 - cx).hypot(origin.1 - cy) < radius,
                "{label}: the label at {origin:?} is not inside the second circle"
            );
            for paint in covering {
                assert!(
                    paint.ca < 1.0,
                    "{label}: a fill hides the label at {origin:?}: {paint:?}"
                );
            }
        }
        assert!(
            paints
                .iter()
                .filter(|paint| paint.visible_text() && paint.fill == WHITE)
                .all(|paint| paint.ca == 1.0),
            "{label}: the white labels are opaque"
        );
    }
}

#[test]
fn chart_fill_and_line_opacity_in_every_format() {
    let chart = see_through_chart();
    for format in [OfficeFormat::Docx, OfficeFormat::Pptx, OfficeFormat::Xlsx] {
        let label = format!("{format:?} chart");
        let pdf = converted(format, &chart_package(format, &chart), &label);
        let paints = trace(&pdf);
        let bars: Vec<&Paint> = paints
            .iter()
            .filter(|paint| paint.fills() && paint.fill == ACCENT1)
            .collect();
        assert_eq!(bars.len(), 2, "{label}: {paints:?}");
        for bar in bars {
            assert_eq!(bar.ca, 0.5, "{label}: bar {bar:?}");
        }
        let grid: Vec<&Paint> = paints
            .iter()
            .filter(|paint| paint.strokes() && paint.stroke == RED)
            .collect();
        assert!(!grid.is_empty(), "{label}: no gridlines: {paints:?}");
        for line in grid {
            assert_eq!(line.stroke_ca, 0.4, "{label}: gridline {line:?}");
        }
    }
}

#[test]
fn excel_shape_fill_and_line_opacity_reach_the_pdf() {
    let sp = format!(
        r#"<xdr:sp><xdr:nvSpPr/><xdr:spPr><a:prstGeom prst="ellipse"/><a:solidFill>{}</a:solidFill><a:ln w="12700"><a:solidFill>{}</a:solidFill></a:ln></xdr:spPr></xdr:sp>"#,
        srgb("4472C4", Some(50_000)),
        srgb("C00000", Some(25_000))
    );
    let pdf = converted(
        OfficeFormat::Xlsx,
        &workbook_with_shape(&sp),
        "see-through Excel shape",
    );
    // Opaque Excel shapes are painted as 1 pt strips and outline segments;
    // see-through ones are painted once each, as overlaps would show.
    let paints = trace(&pdf);
    let fills: Vec<&Paint> = paints
        .iter()
        .filter(|paint| paint.fills() && paint.fill == ACCENT1)
        .collect();
    assert_eq!(fills.len(), 1, "the shape fill: {fills:?}");
    assert_eq!(fills[0].ca, 0.5, "{:?}", fills[0]);
    let [x0, y0, x1, y1] = fills[0].bounds;
    assert!(
        (x1 - x0 - 144.0).abs() < 0.5 && (y1 - y0 - 72.0).abs() < 0.5,
        "the fill covers the 144 × 72 pt shape: {:?}",
        fills[0]
    );
    let outlines: Vec<&Paint> = paints
        .iter()
        .filter(|paint| paint.strokes() && paint.stroke == RED)
        .collect();
    assert_eq!(outlines.len(), 1, "the shape outline: {outlines:?}");
    assert_eq!(outlines[0].stroke_ca, 0.25, "{:?}", outlines[0]);
}

#[test]
fn gradient_stops_stay_opaque_in_one_smooth_shading() {
    // Stops at 20 % and 80 %, both 50 % opaque. The gradient is one smooth
    // axial shading clipped to the shape, opaque as before: its colours are
    // the stops' own, the end colours run on before 20 % and after 80 %, no
    // flat bands are painted and no transparency state is written.
    let fill = format!(
        r#"<a:gradFill><a:gsLst><a:gs pos="20000">{}</a:gs><a:gs pos="80000">{}</a:gs></a:gsLst><a:lin ang="0" scaled="0"/></a:gradFill>"#,
        srgb("4472C4", Some(50_000)),
        srgb("ED7D31", Some(50_000))
    );
    let deck = one_shape_pptx(&preset_sp(
        2,
        "rect",
        (914_400, 914_400, 2_743_200, 1_828_800),
        &fill,
        "",
        "",
    ));
    let pdf = converted(OfficeFormat::Pptx, &deck, "gradient");
    let page = pages(&pdf)[0];
    assert!(opacity_states(&pdf, page).is_empty());
    let bands: Vec<Paint> = trace(&pdf).into_iter().filter(Paint::fills).collect();
    assert!(bands.is_empty(), "no flat bands: {bands:?}");
    let shadings = shadings(&pdf, page);
    assert_eq!(shadings.len(), 1, "{shadings:?}");
    let (name, shading) = &shadings[0];
    assert!(
        shading.contains("/ShadingType 2") && shading.contains("/Extend [true true]"),
        "{shading}"
    );
    let content = String::from_utf8_lossy(&stream(&pdf, page_content(&pdf, page))).into_owned();
    assert!(content.contains(&format!("/{name} sh")), "{content}");
    let function = first_word(shading, "/Function ")
        .and_then(|id| id.parse().ok())
        .expect("a shading function");
    const A: (u8, u8, u8) = ACCENT1;
    const B: (u8, u8, u8) = (0xED, 0x7D, 0x31);
    assert_eq!(
        function_segments(&pdf, function),
        (vec![(A, A), (A, B), (B, B)], vec![0.2, 0.8])
    );
}

/// The page's `/Shading` resources: each name and its shading dictionary.
fn shadings(pdf: &[u8], page: u32) -> Vec<(String, String)> {
    let dict = object(pdf, page);
    let Some((_, rest)) = dict.split_once("/Shading <<") else {
        return Vec::new();
    };
    let block = rest.split_once(">>").expect("end of /Shading").0;
    let words: Vec<&str> = block.split_whitespace().collect();
    words
        .chunks(4)
        .map(|entry| {
            let name = entry[0].trim_start_matches('/').to_string();
            (
                name,
                object(pdf, entry[1].parse().expect("a shading reference")),
            )
        })
        .collect()
}

/// The page's content stream object.
fn page_content(pdf: &[u8], page: u32) -> u32 {
    first_word(&object(pdf, page), "/Contents ")
        .and_then(|id| id.parse().ok())
        .expect("a content stream")
}

/// The numbers in `text`'s array after `key`.
fn numbers_after(text: &str, key: &str) -> Vec<f32> {
    let rest = text.split_once(key).expect(key).1;
    let array = rest
        .split_once('[')
        .expect("an array")
        .1
        .split_once(']')
        .expect("]")
        .0;
    array
        .split_whitespace()
        .map(|word| word.parse().expect("a number"))
        .collect()
}

/// A shading function segment's start and end colour, as bytes.
type Segment = ((u8, u8, u8), (u8, u8, u8));

/// A shading function's segments and the bounds between them.
fn function_segments(pdf: &[u8], id: u32) -> (Vec<Segment>, Vec<f32>) {
    let text = object(pdf, id);
    let colour = |key: &str| {
        let channels: Vec<u8> = numbers_after(&text, key)
            .iter()
            .map(|value| (value * 255.0).round() as u8)
            .collect();
        (channels[0], channels[1], channels[2])
    };
    if text.contains("/FunctionType 2") {
        return (vec![(colour("/C0"), colour("/C1"))], Vec::new());
    }
    assert!(text.contains("/FunctionType 3"), "{text}");
    let parts = text
        .split_once("/Functions [")
        .expect("/Functions")
        .1
        .split_once(']')
        .expect("]")
        .0
        .split_whitespace()
        .step_by(3)
        .map(|id| function_segments(pdf, id.parse().expect("a function reference")).0[0])
        .collect();
    (parts, numbers_after(&text, "/Bounds"))
}
