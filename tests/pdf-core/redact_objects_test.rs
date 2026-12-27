//! What a redacted page still says about its paths, pictures, gradients, clips
//! and marked content, and what of them stays.

use std::fmt::Write as _;
use std::path::Path;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use pdf_core::redact_pure::redact_pure;
use pdf_core::redact_types::RedactArea;

#[path = "support/redacted_pages.rs"]
mod redacted_pages;
use redacted_pages::*;

// ---------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------

/// A page with pictures (`Im2` has a mask), a gradient `Sh1`, and settings for
/// half opacity and for a highlighter.
fn drawn_page(content: &str) -> Vec<u8> {
    page_with(content, |document, page| {
        let resources = resources(document);
        page.set("Resources", resources);
    })
}

fn picture(document: &mut Document, extra: Dictionary) -> ObjectId {
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => 2,
        "Height" => 1,
        "ColorSpace" => "DeviceGray",
        "BitsPerComponent" => 8,
    };
    dict.extend(&extra);
    document.add_object(Stream::new(dict, vec![20, 90]))
}

fn resources(document: &mut Document) -> Dictionary {
    // Opaque on the left, empty on the right.
    let mask = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 2,
            "Height" => 1,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        vec![255, 0],
    ));
    let plain = picture(document, dictionary! { "Marker" => "PICTURE-DATA" });
    let masked = picture(document, dictionary! { "SMask" => mask });
    let gradient = dictionary! {
        "ShadingType" => 2,
        "ColorSpace" => "DeviceGray",
        "Coords" => vec![0.into(), 0.into(), 600.into(), 0.into()],
        "Extend" => vec![true.into(), true.into()],
        "Function" => dictionary! {
            "FunctionType" => 2,
            "Domain" => vec![0.into(), 1.into()],
            "C0" => vec![0.into()],
            "C1" => vec![Object::Real(0.4)],
            "N" => 1,
        },
    };
    dictionary! {
        "Font" => dictionary! { "F1" => helvetica() },
        "XObject" => dictionary! {
            "Im1" => plain,
            "Im2" => masked,
            "Im3" => picture(document, Dictionary::new()),
            "Im4" => picture(document, Dictionary::new()),
        },
        "Shading" => dictionary! { "Sh1" => gradient },
        "ExtGState" => dictionary! {
            "Half" => dictionary! { "ca" => Object::Real(0.5), "CA" => Object::Real(0.5) },
            "Marker" => dictionary! { "BM" => "Multiply" },
        },
    }
}

fn liberation_sans() -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::read(root.join("../packages/doc-yantra-fonts/fonts/LiberationSans-Regular.ttf"))
        .expect("read the font")
}

/// The letters of a word as paths, `size` points large, from `x`, `y` on.
fn outlines(word: &str, size: f64, x: f64, y: f64) -> Vec<String> {
    struct Path {
        text: String,
        scale: f64,
        at: (f64, f64),
        current: (f64, f64),
    }
    impl Path {
        fn place(&self, x: f32, y: f32) -> (f64, f64) {
            (
                self.at.0 + f64::from(x) * self.scale,
                self.at.1 + f64::from(y) * self.scale,
            )
        }
    }
    impl ttf_parser::OutlineBuilder for Path {
        fn move_to(&mut self, x: f32, y: f32) {
            self.current = self.place(x, y);
            let _ = write!(self.text, "{:.3} {:.3} m ", self.current.0, self.current.1);
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.current = self.place(x, y);
            let _ = write!(self.text, "{:.3} {:.3} l ", self.current.0, self.current.1);
        }
        fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
            let (middle, end) = (self.place(x1, y1), self.place(x, y));
            let near = |a: f64, b: f64| a + (b - a) * 2.0 / 3.0;
            let _ = write!(
                self.text,
                "{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c ",
                near(self.current.0, middle.0),
                near(self.current.1, middle.1),
                near(end.0, middle.0),
                near(end.1, middle.1),
                end.0,
                end.1
            );
            self.current = end;
        }
        fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {
            unreachable!("TrueType outlines have no cubic curves");
        }
        fn close(&mut self) {
            self.text.push_str("h ");
        }
    }

    let program = liberation_sans();
    let face = ttf_parser::Face::parse(&program, 0).expect("parse the font");
    let scale = size / f64::from(face.units_per_em());
    let mut pen = x;
    let mut letters = Vec::new();
    for letter in word.chars() {
        let glyph = face.glyph_index(letter).expect("a glyph");
        let mut path = Path {
            text: String::new(),
            scale,
            at: (pen, y),
            current: (0.0, 0.0),
        };
        if face.outline_glyph(glyph, &mut path).is_some() {
            letters.push(path.text);
        }
        pen += f64::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * scale;
    }
    letters
}

fn operators(pdf: &[u8]) -> Vec<String> {
    let operations = operations(pdf).into_iter();
    operations.map(|operation| operation.operator).collect()
}

/// The operators before the black shapes.
fn content_operators(pdf: &[u8]) -> Vec<String> {
    let mut found = operators(pdf);
    let start = found.iter().rposition(|operator| operator == "rg");
    // `q` and `rg` open the black group.
    found.truncate(start.map_or(0, |start| start - 1));
    found
}

/// Everything in the file that can be read as text: its objects, and what its
/// streams hold.
fn holds(pdf: &[u8], text: &str) -> bool {
    let document = Document::load_mem(pdf).expect("load");
    let hexadecimal: String = text.bytes().map(|byte| format!("{byte:02X}")).collect();
    document.objects.values().any(|object| {
        let mut written = format!("{object:?}");
        if let Ok(stream) = object.as_stream() {
            let data = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            written.push_str(&String::from_utf8_lossy(&data));
        }
        written.contains(text) || written.contains(&hexadecimal)
    })
}

fn boxes(pdf: &[u8]) -> Vec<[f64; 4]> {
    let operations = operations(pdf).into_iter();
    operations
        .filter(|operation| operation.operator == "re")
        .map(|operation| {
            let at =
                |index: usize| f64::from(operation.operands[index].as_float().expect("a number"));
            [at(0), at(1), at(0) + at(2), at(1) + at(3)]
        })
        .collect()
}

fn is_near(a: &[f64; 4], b: [f64; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.02)
}

fn has_box_around(pdf: &[u8], place: [f64; 4]) -> bool {
    boxes(pdf).iter().any(|[left, bottom, right, top]| {
        *left <= place[0] && *bottom <= place[1] && *right >= place[2] && *top >= place[3]
    })
}

#[track_caller]
fn assert_same_file(first: &str, second: &str, areas: &[RedactArea]) -> Vec<u8> {
    let [first, second] = [first, second].map(|content| redact(&drawn_page(content), areas));
    assert_eq!(codes(&first), codes(&second));
    assert!(
        first.pdf == second.pdf,
        "the pages differ:\n{:?}\n{:?}",
        operations(&first.pdf),
        operations(&second.pdf)
    );
    first.pdf
}

/// The gray at a point of the drawn page, from 0 to 255.
#[cfg(feature = "pdfium")]
fn gray_at(pdf: &[u8], points: &[(f64, f64)]) -> Vec<u8> {
    let image = draw(pdf);
    points
        .iter()
        .map(|(x, y)| {
            image
                .get_pixel((x * 2.0) as u32, ((HEIGHT - y) * 2.0) as u32)
                .0[0]
        })
        .collect()
}

#[cfg(feature = "pdfium")]
fn draw(pdf: &[u8]) -> image::GrayImage {
    let options = pdf_core::raster::RenderOptions {
        scale: 2.0,
        ..Default::default()
    };
    let png = pdf_core::raster::render_page(pdf, 0, &options).expect("draw the page");
    image::load_from_memory(&png)
        .expect("read the picture")
        .to_luma8()
}

// ---------------------------------------------------------------------------
// Words that are drawn and not written
// ---------------------------------------------------------------------------

/// Words with letters that are plain boxes, and with dots and dashes.
const DRAWN: [&str; 4] = ["Priya Sharma", "Ill-lit", "l.i.I-", "Zoe Quix"];

const WORD_BOX: [f64; 4] = [95.0, 590.0, 290.0, 625.0];

fn word_area() -> RedactArea {
    let [left, bottom, right, top] = WORD_BOX;
    area(left, bottom, right, top)
}

#[test]
fn a_word_drawn_as_paths_leaves_nothing() {
    let nothing = redact(&drawn_page(""), &[word_area()]).pdf;
    for word in DRAWN {
        let letters = outlines(word, 24.0, 100.0, 600.0);
        let ways = [
            letters
                .iter()
                .map(|letter| format!("{letter} f\n"))
                .collect(),
            format!("{} f\n", letters.concat()),
            format!("{} f*\n", letters.concat()),
            format!("0.5 w {} S\n", letters.concat()),
            letters
                .iter()
                .map(|letter| format!("q 0.2 0.3 0.8 rg {letter} B Q\n"))
                .collect::<String>(),
        ];
        for content in ways {
            let output = redact(&drawn_page(&content), &[word_area()]);
            assert_eq!(content_operators(&output.pdf), Vec::<String>::new());
            assert_eq!(
                bars(&output.pdf).len(),
                1,
                "only the box that was asked for"
            );
            assert!(output.pdf == nothing, "{word}: the word shows in the file");
        }
    }
}

#[test]
fn a_box_across_a_drawn_word_leaves_none_of_its_letters() {
    // The lower half of the letters.
    let area = area(95.0, 595.0, 290.0, 606.0);
    let letters = outlines("Ill lit Hill", 24.0, 100.0, 600.0);
    let content: String = letters
        .iter()
        .map(|letter| format!("{letter} f\n"))
        .collect();
    let output = redact(&drawn_page(&content), &[area]);
    // Only the dots of the letters i, which lie above the box.
    let left = operations(&output.pdf);
    let heights = left
        .iter()
        .filter(|operation| matches!(operation.operator.as_str(), "m" | "l"))
        .map(|operation| operation.operands[1].as_float().expect("a number"));
    assert!(heights.clone().count() > 0);
    assert!(heights.into_iter().all(|y| y > 615.0), "{left:?}");
}

#[test]
fn a_clip_in_the_shape_of_letters_goes_with_what_is_under_it() {
    let nothing = redact(&drawn_page(""), &[word_area()]).pdf;
    let fills = [
        "/Sh1 sh",
        "q 300 0 0 100 50 550 cm /Im1 Do Q",
        "0.2 0.3 0.8 rg 0 0 600 800 re f",
        "0 0 600 800 re B",
        "BT /F1 60 Tf 90 595 Td (HHHHHH) Tj ET",
    ];
    for word in DRAWN {
        let letters = outlines(word, 24.0, 100.0, 600.0);
        for fill in fills {
            let whole = format!("q {} W n {fill} Q", letters.concat());
            let each: String = letters
                .iter()
                .map(|letter| format!("q {letter} W* n {fill} Q\n"))
                .collect();
            for content in [whole, each] {
                let output = redact(&drawn_page(&content), &[word_area()]);
                let left = content_operators(&output.pdf);
                assert_eq!(left, Vec::<String>::new(), "{word} {fill}");
                if !fill.starts_with("BT") {
                    assert!(output.pdf == nothing, "{word} {fill}");
                }
            }
        }
    }
}

#[test]
fn letters_used_as_a_clip_stay_with_what_they_show() {
    let content = "q BT 7 Tr /F1 12 Tf 100 700 Td (Heading) Tj ET /Sh1 sh Q";
    let pdf = drawn_page(content);
    for clear in [word_area(), area(150.0, 690.0, 300.0, 720.0)] {
        let output = redact(&pdf, &[clear]);
        assert_eq!(letters(&output.pdf), "Heading");
        assert!(operators(&output.pdf).contains(&"sh".to_string()));
    }
    assert!(redact_pure(&pdf, &[area(95.0, 698.0, 110.0, 712.0)]).is_err());
}

#[test]
fn a_form_cut_out_by_letters_goes_as_a_whole() {
    let word = outlines("Priya", 24.0, 100.0, 600.0).concat();
    let pdf = page_with(
        &format!("q {word} W n /X1 Do Q BT /F1 12 Tf 100 400 Td (stays) Tj ET"),
        |document, page| {
            let mut own = resources(document);
            let form = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                    "Resources" => own.clone(),
                },
                b"0.5 g 0 0 600 800 re f BT /F1 9 Tf 100 602 Td (inside) Tj ET".to_vec(),
            ));
            own.set("XObject", dictionary! { "X1" => form });
            page.set("Resources", own);
        },
    );
    let output = redact(&pdf, &[word_area()]);
    assert_eq!(letters(&output.pdf), "stays");
    assert!(!operators(&output.pdf).contains(&"Do".to_string()));
    assert!(!operators(&output.pdf).contains(&"W".to_string()));
}

#[test]
fn a_clip_that_is_nearly_a_box_becomes_one() {
    // Rounded corners of 4 points.
    let rounded = "104 590 m 296 590 l 298.2 590 300 591.8 300 594 c 300 626 l \
                   300 628.2 298.2 630 296 630 c 104 630 l 101.8 630 100 628.2 100 626 c \
                   100 594 l 100 591.8 101.8 590 104 590 c h";
    let text = "BT /F1 12 Tf 110 605 Td (Buyer Priya Sharma) Tj ET";
    let pdf = drawn_page(&format!(
        "q {rounded} W n 0.9 g 0 0 600 800 re f 0 g {text} Q"
    ));
    let output = redact(&pdf, &[area(145.0, 600.0, 310.0, 620.0)]);
    assert_eq!(letters(&output.pdf), "Buyer ");
    assert!(
        boxes(&output.pdf)
            .iter()
            .any(|found| is_near(found, [100.0, 590.0, 300.0, 630.0]))
    );
    // Clear of the areas, a clip stays as it is.
    let output = redact(&pdf, &[area(145.0, 600.0, 250.0, 620.0)]);
    assert!(operators(&output.pdf).contains(&"c".to_string()));
}

// ---------------------------------------------------------------------------
// Marked content
// ---------------------------------------------------------------------------

#[test]
fn the_description_of_a_removed_object_goes_with_it() {
    let secret = "Signature of Priya";
    let path = outlines("Priya", 24.0, 100.0, 600.0).concat();
    let objects = [
        "q 150 0 0 25 100 598 cm /Im1 Do Q".to_string(),
        format!("{path} f"),
        "q 100 598 150 25 re W n /Sh1 sh Q".to_string(),
        "q 150 0 0 25 100 598 cm BI /W 1 /H 1 /CS /RGB /BPC 8 ID abc EI Q".to_string(),
        "q 1 0 0 1 100 598 cm /X1 Do Q".to_string(),
        "BT /F1 12 Tf 100 600 Td (Priya) Tj ET".to_string(),
        // A background that stays, but was described by the same words.
        "0.9 g 50 550 400 100 re f BT /F1 12 Tf 100 600 Td (Priya) Tj ET".to_string(),
    ];
    for object in objects {
        for mark in [
            format!("/Figure <</Alt ({secret}) /MCID 0>> BDC {object} EMC"),
            format!("/Span <</ActualText ({secret})>> BDC {object} EMC"),
            format!("/Span <</E ({secret}) /Title ({secret})>> BDC {object} EMC"),
            format!("/Span <</ActualText ({secret})>> BDC /P <</MCID 1>> BDC {object} EMC EMC"),
            format!("/Span /Words BDC {object} EMC"),
            format!("/Span <</ActualText ({secret})>> DP {object}"),
        ] {
            let pdf = page_with(&mark, |document, page| {
                let mut own = resources(document);
                let form = document.add_object(Stream::new(
                    dictionary! {
                        "Type" => "XObject",
                        "Subtype" => "Form",
                        "BBox" => vec![0.into(), 0.into(), 150.into(), 25.into()],
                    },
                    b"5 5 m 20 20 l 30 5 l f".to_vec(),
                ));
                own.set(
                    "XObject",
                    dictionary! {
                        "X1" => form,
                        "Im1" => picture(document, Dictionary::new()),
                    },
                );
                let words = dictionary! {
                    "ActualText" => Object::string_literal(secret),
                    "Alt" => Object::string_literal(secret),
                };
                let words = document.add_object(words);
                own.set("Properties", dictionary! { "Words" => words });
                page.set("Resources", own);
            });
            assert!(holds(&pdf, secret));
            let output = redact(&pdf, &[word_area()]);
            assert!(!holds(&output.pdf, secret), "{mark}");
        }
    }
}

// ---------------------------------------------------------------------------
// Underlines, highlights and clips along words
// ---------------------------------------------------------------------------

/// Two names of the same width with the space in another place, each word with
/// something of its own from `x` to `x` plus its width.
fn per_word(each: &dyn Fn(f64, f64) -> String, over: bool) -> [String; 2] {
    // Widths in Helvetica at 12 points.
    let priya = 12.0 * (0.667 + 0.333 + 0.222 + 0.5 + 0.556);
    let sharma = 12.0 * (0.667 + 0.556 + 0.556 + 0.333 + 0.833 + 0.556);
    let space = 12.0 * 0.278;
    let start = 100.0 + 12.0 * (0.667 + 0.556 + 0.5 + 0.278);
    [
        ("Priya Sharma", priya, sharma),
        ("Sharma Priya", sharma, priya),
    ]
    .map(|(name, first, second)| {
        let marks = format!(
            "{}{}",
            each(start, first),
            each(start + first + space, second)
        );
        let text = format!("0 g BT /F1 12 Tf 100 600 Td (Pay {name} now) Tj ET\n");
        if over {
            format!("{text}{marks}")
        } else {
            format!("{marks}{text}")
        }
    })
}

#[test]
fn marks_that_are_cut_at_each_word_do_not_show_the_words() {
    type Mark = Box<dyn Fn(f64, f64) -> String>;
    let marks: Vec<(&str, bool, Mark)> = vec![
        (
            "underline",
            true,
            Box::new(|x, width| format!("{x} 598.4 {width} 0.6 re f\n")),
        ),
        (
            "underline as a line",
            true,
            Box::new(|x, width| format!("0.6 w {x} 598.7 m {} 598.7 l S\n", x + width)),
        ),
        (
            "broad underline with round ends",
            true,
            Box::new(|x, width| format!("1.4 w 1 J [2 1] 0 d {x} 599 m {} 599 l S\n", x + width)),
        ),
        (
            "underline as a turned line",
            true,
            Box::new(|x, width| {
                format!(
                    "q 0 1 -1 0 0 0 cm 0.6 w 598.7 -{x} m 598.7 -{} l S Q\n",
                    x + width
                )
            }),
        ),
        (
            "strike-through",
            true,
            Box::new(|x, width| format!("1 0 0 rg {x} 603 {width} 0.8 re f\n")),
        ),
        (
            "highlight",
            false,
            Box::new(|x, width| format!("1 1 0 rg {x} 597 {width} 13 re f\n")),
        ),
        (
            "black behind white text",
            false,
            Box::new(|x, width| format!("{x} 597 {width} 13 re f\n")),
        ),
        (
            "highlighter",
            true,
            Box::new(|x, width| format!("q /Marker gs 1 1 0 rg {x} 597 {width} 13 re f Q\n")),
        ),
        (
            "round highlight",
            false,
            Box::new(|x, width| {
                let end = x + width;
                format!(
                    "1 1 0 rg {x} 597 m {end} 597 l {} 601 {} 606 {end} 610 c {x} 610 l h f\n",
                    end + 2.0,
                    end + 2.0
                )
            }),
        ),
        (
            "frame",
            true,
            Box::new(|x, width| format!("0.5 w {x} 597 {width} 13 re S\n")),
        ),
        (
            "gradient",
            false,
            Box::new(|x, width| format!("q {x} 597 {width} 13 re W n /Sh1 sh Q\n")),
        ),
        (
            "picture",
            false,
            Box::new(|x, width| format!("q {width} 0 0 13 {x} 597 cm /Im1 Do Q\n")),
        ),
    ];
    let page = drawn_page(&per_word(&|_, _| String::new(), true)[0]);
    // As page text gives it, and by hand below the text.
    for areas in [
        strips(&page, "Priya Sharma"),
        vec![area(122.0, 600.0, 194.0, 612.0)],
    ] {
        for (name, over, mark) in &marks {
            let [first, second] = per_word(mark, *over);
            let pdf = assert_same_file(&first, &second, &areas);
            assert_eq!(letters(&pdf).replace(' ', ""), "Paynow", "{name}");
        }
    }
    // One path for all.
    let path = |x: f64, width: f64| format!("{x} 598.4 {width} 0.6 re ");
    let [first, second] = per_word(&path, true).map(|content| format!("{content} f"));
    assert_same_file(&first, &second, &strips(&page, "Priya Sharma"));
}

/// How wide text is at 12 points.
fn width_in_underline(text: &str) -> f64 {
    let widths = text.chars().map(|letter| match letter {
        'C' | 'H' => 0.722,
        'c' | 'y' => 0.5,
        ' ' => 0.278,
        'r' => 0.333,
        _ => 0.556,
    });
    12.0 * widths.sum::<f64>()
}

/// Browsers leave gaps in an underline where a letter crosses it: the page
/// without a small box is the clip of the line.
#[test]
fn gaps_in_an_underline_do_not_show_the_letters_that_crossed_it() {
    let width = width_in_underline;
    let page = |name: &str, whole_page: &str, rule: &str, one_clip: bool, thickness: f64| {
        let text = format!("Copy {name} to any");
        let gaps: Vec<String> = text
            .char_indices()
            .filter(|(_, letter)| "gjpqyQ".contains(*letter))
            .map(|(index, letter)| {
                let left = 100.0 + width(&text[..index]) - 0.4;
                let right = left + width(&letter.to_string()) + 0.8;
                let (low, high) = (597.6 - thickness, 599.0);
                format!(
                    "{left:.3} {high} m {left:.3} {low} l {right:.3} {low} l {right:.3} {high} l h "
                )
            })
            .collect();
        let gaps = if one_clip {
            format!("{whole_page} {} {rule} n", gaps.concat())
        } else {
            let gaps = gaps.iter();
            gaps.map(|gap| format!("{whole_page} {gap} {rule} n\n"))
                .collect()
        };
        format!(
            "q 20 20 560 760 re W n BT /F1 12 Tf 100 600 Td ({text}) Tj ET \
             {gaps} 0 0 1 rg 100 598.4 {:.3} -{thickness} re f Q",
            width(&text)
        )
    };
    let nonzero = ("20 20 m 20 780 l 580 780 l 580 20 l h", "W");
    let even_odd = ("20 780 m 20 20 l 580 20 l 580 780 l 20 780 l h", "W*");
    for (whole_page, rule) in [nonzero, even_odd] {
        for one_clip in [true, false] {
            for thickness in [0.6, 1.8] {
                let [first, second, third] = ["Happy Hanna", "Hanna Happy", "Hannc Hanna"]
                    .map(|name| page(name, whole_page, rule, one_clip, thickness));
                let pdf = drawn_page(&first);
                for areas in [
                    strips(&pdf, "Happy Hanna"),
                    vec![area(133.0, 599.2, 203.0, 611.0)],
                    vec![area(133.0, 594.0, 203.0, 611.0)],
                ] {
                    let output = assert_same_file(&first, &second, &areas);
                    assert!(output == assert_same_file(&first, &third, &areas));
                    // The gaps of the kept letters are still there.
                    let expected = if one_clip { 1 } else { 3 } + usize::from(rule == "W");
                    let clips = operators(&output);
                    let clips = clips.iter().filter(|operator| *operator == rule);
                    assert_eq!(clips.count(), expected);
                }
            }
        }
    }
}

/// Other programs write the same clip as the strips between the gaps, in any
/// order.
#[test]
fn strips_between_gaps_do_not_show_the_letters_that_crossed_the_underline() {
    let width = width_in_underline;
    let page = |name: &str, [before, after]: [&str; 2], [turned, thick]: [bool; 2]| {
        let text = format!("{before}{name}{after}");
        let mut strips = Vec::new();
        let mut from = 99.0;
        for (index, letter) in text.char_indices() {
            if "gjpqyQ".contains(letter) {
                let left = 100.0 + width(&text[..index]);
                strips.push((from, left - 0.4));
                from = left + width(&letter.to_string()) + 0.4;
            }
        }
        let end = 100.0 + width(&text);
        if from < end {
            strips.push((from, end.ceil() + 1.0));
        }
        // A thick line has a part above and one below the gaps.
        let (low, high) = if thick {
            (191.25, 192.75)
        } else {
            (191.0, 193.0)
        };
        let whole = [(99.0, end.ceil() + 1.0)];
        let more = if thick { &whole[..] } else { &[] };
        let more = more
            .iter()
            .flat_map(|strip| [(strip, 191.0, 191.25), (strip, 192.75, 193.0)]);
        let half = strips.len() / 2;
        strips.rotate_left(half);
        let clip: String = strips
            .iter()
            .map(|strip| (strip, low, high))
            .chain(more)
            .map(|((a, b), low, high)| {
                format!("{a:.3} {low} m {b:.3} {low} l {b:.3} {high} l {a:.3} {high} l h ")
            })
            .collect();
        // There is no clip where no letter crosses the line.
        let clip = if text.contains(['g', 'p', 'q', 'y']) {
            format!("{clip} 99 191 m W n")
        } else {
            String::new()
        };
        let place = if turned {
            "0 1 1 0 0 0 cm"
        } else {
            "1 0 0 -1 0 792 cm"
        };
        format!(
            "{place} q {clip} 0 0 1 rg 100 191.5 {:.3} 1 re f Q \
             BT 12 0 0 -12 100 190 Tm /F1 1 Tf ({text}) Tj ET",
            width(&text)
        )
    };
    for [turned, thick] in [[false, false], [true, false], [false, true], [true, true]] {
        for around in [
            ["Copy ", " to any"],
            ["", " to any"],
            ["Copy ", ""],
            ["Hand ", " to an"],
        ] {
            let names = ["Happy Hanna", "Hanna Happy", "Hannc Hanna", "Hgpqc Hgppg"];
            let [first, others @ ..] = names
                .each_ref()
                .map(|name| page(name, around, [turned, thick]));
            let (left, right) = (width(around[0]), width(around[0]) + width("Happy Hanna"));
            let (left, right) = (100.5 + left, 99.5 + right);
            let mut areas = vec![strips(&drawn_page(&first), "Happy Hanna")];
            // Above the underline, over a part of it and over all of it.
            for low in [189.5, 192.0, 194.0] {
                areas.push(vec![if turned {
                    area(181.0, left, low, right)
                } else {
                    area(left, 792.0 - low, right, 792.0 - 181.0)
                }]);
            }
            for areas in areas {
                for other in &others {
                    let output = assert_same_file(&first, other, &areas);
                    // The underline and the gaps of the kept letters are still there.
                    let operators = operators(&output);
                    let count = |wanted| operators.iter().filter(|o| *o == wanted).count();
                    let kept = around.concat().matches(['p', 'y']).count();
                    assert!(count("rg") > 1, "{around:?}");
                    assert!(count("re") > kept, "{around:?}");
                }
            }
        }
    }
}

#[test]
fn an_underline_under_text_that_stays_ends_at_the_bar() {
    // "Pay Priya" and "Sharma now" have a line each.
    let text = "BT /F1 12 Tf 100 600 Td (Pay Priya Sharma now) Tj ET";
    let marks = "100 598.4 51.35 0.6 re f 154.7 598.4 66.68 0.6 re f";
    let pdf = drawn_page(&format!("{text} {marks}"));
    let output = redact(&pdf, &strips(&pdf, "Priya Sharma"));
    let bar = single_bar(&output.pdf);
    let boxes = boxes(&output.pdf);
    assert!(
        boxes
            .iter()
            .any(|found| is_near(found, [100.0, 598.4, bar[0], 599.0])),
        "{boxes:?}"
    );
    assert!(
        boxes
            .iter()
            .any(|found| is_near(found, [bar[2], 598.4, 221.38, 599.0])),
        "{boxes:?}"
    );
    assert_eq!(boxes.len(), 3, "{boxes:?}");
    // One line under everything stays whole, and so does that of the next line.
    let whole = "100 598.4 121.38 0.6 re f 100 612 60 0.6 re f 100 584 60 0.6 re f";
    let pdf = drawn_page(&format!("{text} {whole}"));
    let output = redact(&pdf, &strips(&pdf, "Priya Sharma"));
    let boxes = self::boxes(&output.pdf);
    assert_eq!(boxes.len(), 4, "{boxes:?}");
    assert!(is_near(&boxes[0], [100.0, 598.4, 221.38, 599.0]));
}

#[test]
fn a_clip_around_removed_text_does_not_say_where_it_ended() {
    // Nothing follows the names, so only the rounded end of the bar shows.
    let page = |name: &str, width: f64| {
        format!(
            "q 98 595 {} 16 re W n BT /F1 12 Tf 100 600 Td (Pay {name}) Tj ET Q",
            2.0 + 24.01 + width
        )
    };
    let wide = page("Priya Sharma", 72.71);
    let narrow = page("Priya Sharna", 69.38);
    let pdf = assert_same_file(&wide, &narrow, &[area(124.5, 598.0, 200.0, 610.0)]);
    assert_eq!(letters(&pdf), "Pay ");
}

#[test]
fn high_marks_and_far_lines_do_not_show_the_words() {
    type Mark = Box<dyn Fn(f64, f64) -> String>;
    let marks: Vec<(&str, bool, Mark)> = vec![
        (
            "highlight with space above and below",
            false,
            Box::new(|x, width| format!("1 1 0 rg {} 588 {} 32 re f\n", x - 1.5, width + 3.0)),
        ),
        (
            "high frame",
            true,
            Box::new(|x, width| format!("0.5 w {x} 588 {width} 32 re S\n")),
        ),
        (
            "label with round ends",
            false,
            Box::new(|x, width| {
                let end = x + width;
                format!(
                    "0.8 g {x} 590 m {end} 590 l {} 596 {} 612 {end} 618 c {x} 618 l h f\n",
                    end + 2.0,
                    end + 2.0
                )
            }),
        ),
        (
            "high picture",
            false,
            Box::new(|x, width| format!("q {width} 0 0 32 {x} 588 cm /Im1 Do Q\n")),
        ),
        (
            "low underline",
            true,
            Box::new(|x, width| format!("1 w {x} 592.8 m {} 592.8 l S\n", x + width)),
        ),
        (
            "lower underline",
            true,
            Box::new(|x, width| format!("{x} 589.5 {width} 2 re f\n")),
        ),
        (
            "line above",
            true,
            Box::new(|x, width| format!("{x} 612 {width} 0.8 re f\n")),
        ),
    ];
    let page = drawn_page(&per_word(&|_, _| String::new(), true)[0]);
    for areas in [
        strips(&page, "Priya Sharma"),
        vec![area(122.0, 598.0, 200.0, 612.0)],
    ] {
        for (name, over, mark) in &marks {
            let [first, second] = per_word(mark, *over);
            let pdf = assert_same_file(&first, &second, &areas);
            assert_eq!(letters(&pdf).replace(' ', ""), "Paynow", "{name}");
        }
    }
}

/// Marks for emphasis stand over or under the middle of each letter.
#[test]
fn dots_over_letters_go_with_them() {
    let text = "BT /F1 12 Tf 100 600 Td (Pay Priya Sharma now) Tj ET";
    let widths = [
        0.667, 0.333, 0.222, 0.5, 0.556, 0.278, 0.667, 0.556, 0.556, 0.333, 0.833, 0.556,
    ];
    let mut middles = Vec::new();
    let mut end = 100.0 + 24.01;
    for width in widths {
        middles.push(end + 6.0 * width);
        end += 12.0 * width;
    }
    middles.remove(5);
    // Over one kept letter and over eight or ten of the name.
    let places = |count: usize| -> Vec<f64> {
        let name = middles.iter().take(5 + count).copied();
        [104.0].into_iter().chain(name).collect()
    };
    type Mark = Box<dyn Fn(f64) -> String>;
    let letter = |height: f64| -> Mark {
        Box::new(move |x| format!("BT /F1 6 Tf {:.2} {height} Td (*) Tj ET\n", x - 1.17))
    };
    let dot = |height: f64| -> Mark {
        Box::new(move |x| {
            let (x, right, top) = (x - 0.8, x + 0.8, height + 1.6);
            format!(
                "{x:.2} {height} m {right:.2} {height} l {right:.2} {top} l {x:.2} {top} l h f\n"
            )
        })
    };
    // A line close above it is as near to the marks as the name.
    let above = "BT /F1 12 Tf 100 613.5 Td (See the terms and the parties) Tj ET";
    let beside: Mark = Box::new(move |x| dot(609.5)(x - 1.3));
    for (name, mark, other) in [
        ("letters over it", letter(612.0), ""),
        ("letters under it", letter(592.0), ""),
        ("dots over it", dot(618.0), ""),
        ("dots under it", dot(592.5), ""),
        ("dots under another line", dot(609.5), above),
        ("dots beside the middles", beside, above),
    ] {
        let page = |count: usize| {
            let marks: String = places(count).into_iter().map(&mark).collect();
            format!("{text}\n{other}\n{marks}")
        };
        let areas = strips(&drawn_page(text), "Priya Sharma");
        let output = assert_same_file(&page(3), &page(5), &areas);
        let kept = letters(&output).replace("Pay  now", "");
        let kept = kept.replace("See the terms and the parties", "");
        let paths = content_operators(&output);
        let paths = paths.iter().filter(|operator| *operator == "f").count();
        let expected = if name.starts_with("letters") {
            ("*", 0)
        } else {
            ("", 1)
        };
        assert_eq!((kept.as_str(), paths), expected, "{name}");
    }
    // Those of the line above stay, and so does a single small letter.
    let other = "BT /F1 12 Tf 100 614 Td (A line above the name) Tj ET";
    let content = format!(
        "{text} {other} {}{} BT /F1 6 Tf 150 590 Td (*) Tj ET",
        letter(618.0)(130.0),
        letter(618.0)(140.0)
    );
    let pdf = drawn_page(&content);
    let output = redact(&pdf, &strips(&pdf, "Priya Sharma"));
    assert_eq!(letters(&output.pdf).matches('*').count(), 3);
}

/// How many marks `mark` draws stay when they stand at `places` beside `text` and
/// `area` is redacted.
#[track_caller]
fn marks_left(text: &str, places: &[(f64, f64)], areas: &[RedactArea]) -> usize {
    let dot = |(x, y): &(f64, f64)| {
        let (left, right, bottom, top) = (x - 1.25, x + 1.25, y - 1.25, y + 1.25);
        format!(
            "{left:.2} {bottom:.2} m {right:.2} {bottom:.2} l {right:.2} {top:.2} l \
             {left:.2} {top:.2} l h f\n"
        )
    };
    let marks: String = places.iter().map(dot).collect();
    let output = redact(&drawn_page(&format!("{text}\n{marks}")), areas);
    // The black bars are no closed lines.
    let operators = content_operators(&output.pdf);
    let left = operators.iter().filter(|operator| *operator == "h").count();
    let removed = codes(&output).contains(&"over_redaction");
    assert_eq!(removed, left < places.len(), "{text}");
    left
}

/// A mark can be a third as large as the letter under it.
#[test]
fn marks_over_small_text_go_with_it() {
    let text = "BT /F1 7 Tf 100 600 Td (Pay Maria now) Tj ET";
    let widths = [0.833, 0.556, 0.333, 0.222, 0.556];
    let mut end = 100.0 + 7.0 * (0.667 + 0.556 + 0.5 + 0.278);
    let mut places = Vec::new();
    for width in widths {
        places.push((end + 3.5 * width, 608.0));
        end += 7.0 * width;
    }
    let areas = strips(&drawn_page(text), "Maria");
    assert_eq!(marks_left(text, &places, &areas), 0);
}

/// The next letter can start before the width of one ends, and a mark is then on
/// the middle of what is left.
#[test]
fn marks_on_letters_that_are_closer_together_go_with_them() {
    let text = "BT /F1 24 Tf 100 600 Td [(T) 200 (om)] TJ ET";
    let (first, second) = (24.0 * (0.611 - 0.2), 24.0 * 0.556);
    let places = [
        (100.0 + first / 2.0, 624.0),
        (100.0 + first + second / 2.0, 624.0),
        (100.0 + first + second + 12.0 * 0.833, 624.0),
    ];
    let areas = [area(98.0, 595.0, 150.0, 620.0)];
    assert_eq!(marks_left(text, &places, &areas), 0);
}

/// Upright letters below each other are a line each, and the marks are beside
/// them. The point in the middle has none.
#[test]
fn marks_beside_a_column_go_with_it() {
    let letters = "WWW.WWWW";
    let mut text = String::from("BT /F1 12 Tf 112 706 Td (W) Tj ET\n");
    let mut places = vec![(127.0, 710.0)];
    for (row, letter) in (1..).zip(letters.chars()) {
        let y = 700.0 - 12.0 * f64::from(row);
        text += &format!("BT /F1 12 Tf 112 {y} Td ({letter}) Tj ET\n");
        if letter == 'W' {
            places.push((127.0, y + 4.0));
        }
    }
    let areas = [area(110.0, 602.0, 123.0, 697.0)];
    assert_eq!(marks_left(&text, &places, &areas), 1);
    // On the other side too.
    let places: Vec<_> = places.iter().map(|(x, y)| (x - 22.0, *y)).collect();
    assert_eq!(marks_left(&text, &places, &areas), 1);
    // Those beside only two of the letters are no marks for emphasis.
    let places = [(130.0, 692.0), (130.0, 608.0)];
    assert_eq!(marks_left(&text, &places, &areas), 2);
}

/// Where the letters of two lines are in the same columns, the gaps say which
/// line the marks belong to.
#[test]
fn marks_between_two_lines_of_equal_letters_go_with_their_own() {
    let width = 12.0 * 0.944;
    let text = format!(
        "BT /F1 12 Tf 100 600 Td (WWW) Tj {} 0 Td (WWWW) Tj {} -14 Td (WWWWWWWW) Tj ET",
        4.0 * width,
        -4.0 * width
    );
    let own = |index: usize| width * (index as f64 + if index < 3 { 0.5 } else { 1.5 });
    let below = |index: usize| width * (index as f64 + 0.5);
    let areas = [area(98.0, 599.0, 195.0, 610.0)];
    let places = |of: &dyn Fn(usize) -> f64, count| -> Vec<_> {
        (0..count).map(|index| (100.0 + of(index), 592.5)).collect()
    };
    assert_eq!(marks_left(&text, &places(&own, 7), &areas), 0);
    assert_eq!(marks_left(&text, &places(&below, 8), &areas), 8);
}

/// The points and signs of small text are no marks, however near they are to a
/// large word.
#[test]
fn small_text_beside_a_large_word_keeps_its_signs() {
    let small = [
        "$1,204.50 (-3.5%)",
        "(+49) 30-123.45",
        "12.03.2027, 14:30",
        "****- 4.5/5",
        "- - - - - - - -",
        "............",
        "*****",
    ];
    for text in small {
        for (size, height) in [(11, 586), (13, 584), (9, 620), (12, 624)] {
            for left in [96, 100, 103] {
                let content = format!(
                    "BT /F1 24 Tf 100 600 Td (Maria) Tj ET \
                     BT /F1 {size} Tf {left} {height} Td ({}) Tj ET",
                    text.replace('(', "\\(").replace(')', "\\)")
                );
                let pdf = drawn_page(&content);
                let output = redact(&pdf, &strips(&pdf, "Maria"));
                assert_eq!(letters(&output.pdf), text, "{size} {height} {left}");
                assert_eq!(codes(&output), Vec::<&str>::new());
            }
        }
    }
}

#[test]
fn marks_of_other_text_stay_beside_a_redaction() {
    // The line above underlines a word right over the removed name, the line
    // below strikes one out, and cells hold the name and its neighbours.
    let text = "BT /F1 12 Tf 14 TL 100 614 Td (See the terms) Tj T* (Pay Priya Sharma now) Tj \
                T* (See old terms) Tj ET";
    let marks = [
        "126 612.4 20 0.6 re f",
        "126 590 20 0.6 re f",
        "0.9 g 98 580 130 46 re f 0 g",
        "0.5 w 98 580 130 46 re S",
        "0.5 w 198 580 m 198 626 l S",
    ];
    for mark in marks {
        let pdf = drawn_page(&format!("{mark} {text}"));
        let before = content_operators(&redact(&pdf, &[area(400.0, 100.0, 420.0, 110.0)]).pdf);
        let after = redact(&pdf, &strips(&pdf, "Priya Sharma"));
        let count = |all: &[String]| all.iter().filter(|o| "re l".contains(o.as_str())).count();
        assert_eq!(
            count(&before),
            count(&content_operators(&after.pdf)),
            "{mark}"
        );
        assert_eq!(codes(&after), Vec::<&str>::new(), "{mark}");
    }
}

// ---------------------------------------------------------------------------
// Ends in an area
// ---------------------------------------------------------------------------

/// Things that differ only in where they end in the area from 300 to 500.
#[test]
fn what_ends_in_an_area_ends_at_its_edge() {
    let label = "1 g BT /F1 10 Tf 155 504 Td (Quarter one) Tj ET 0 g";
    let dark_label = "BT /F1 10 Tf 155 504 Td (Quarter one) Tj ET";
    type Drawing<'a> = Box<dyn Fn(f64) -> String + 'a>;
    let drawings: Vec<(&str, &str, Drawing<'_>)> = vec![
        (
            "black",
            "f",
            Box::new(|end| format!("150 500 {} 16 re f", end - 150.0)),
        ),
        (
            "coloured with a label",
            "f",
            Box::new(|end| format!("0 0 1 rg 150 500 {} 16 re f {label}", end - 150.0)),
        ),
        (
            "with a line around it",
            "B",
            Box::new(|end| format!("0 0 1 rg 150 500 {} 16 re B {label}", end - 150.0)),
        ),
        (
            "with a rounded end",
            "f",
            Box::new(|end| {
                format!(
                    "0 0 1 rg 150 500 m {0} 500 l {end} 500 {end} 516 {0} 516 c 150 516 l h f \
                     {label}",
                    end - 4.0
                )
            }),
        ),
        (
            "gradient",
            "sh",
            Box::new(|end| format!("q 150 500 {} 16 re W n /Sh1 sh Q {label}", end - 150.0)),
        ),
        (
            "rows of boxes",
            "f",
            Box::new(|end| {
                format!(
                    "250 500 {} 6 re 250 506 {} 6 re 250 512 40 6 re f",
                    end - 250.0,
                    end - 240.0
                )
            }),
        ),
        (
            "clip",
            "W",
            Box::new(|end| format!("q 150 500 {} 16 re W n {dark_label} Q", end - 150.0)),
        ),
        (
            "clip with round corners",
            "W",
            Box::new(|end| {
                format!(
                    "q 150 500 m {0} 500 l {end} 500 {end} 516 {0} 516 c 150 516 l h W n \
                     {dark_label} Q",
                    end - 2.0
                )
            }),
        ),
        (
            "clip of two boxes",
            "W",
            Box::new(|end| {
                format!(
                    "q 150 500 {0} 16 re 150 470 {0} 16 re W n {dark_label} Q",
                    end - 150.0
                )
            }),
        ),
        (
            "form",
            "Do",
            Box::new(|end| format!("q 1 0 0 1 0 {end} cm 1 0 0 1 0 -{end} cm /X1 Do Q")),
        ),
    ];
    let whole = vec![area(300.0, 440.0, 500.0, 560.0)];
    let halves = vec![
        area(300.0, 440.0, 500.0, 509.0),
        area(290.0, 508.0, 500.0, 560.0),
    ];
    for areas in [whole, halves] {
        for (name, operator, drawing) in &drawings {
            let results = [380.0, 410.0].map(|end| {
                let pdf = page_with(&drawing(end), |document, page| {
                    let mut own = resources(document);
                    let form = Stream::new(
                        dictionary! {
                            "Type" => "XObject",
                            "Subtype" => "Form",
                            "BBox" => vec![150.into(), 480.into(), Object::Real(end as f32), 540.into()],
                            "Resources" => dictionary! {
                                "Font" => dictionary! { "F1" => helvetica() },
                            },
                        },
                        format!("{dark_label} BT /F1 10 Tf 310 504 Td (gone) Tj ET").into_bytes(),
                    );
                    let form = document.add_object(form);
                    own.set("XObject", dictionary! { "X1" => form });
                    page.set("Resources", own);
                });
                redact(&pdf, &areas)
            });
            let [first, second] = &results;
            assert!(first.pdf == second.pdf, "{name}: the files differ");
            assert_eq!(codes(first), codes(second), "{name}");
            // It is still there, and the area is black over its end.
            assert!(
                content_operators(&first.pdf).contains(&operator.to_string()),
                "{name}"
            );
            assert!(bars(&first.pdf).len() >= areas.len(), "{name}");
            for hidden in ["380", "410", "230", "260"] {
                assert!(!holds(&first.pdf, hidden), "{name}: {hidden}");
            }
        }
    }
}

#[test]
fn a_corner_in_an_area_that_can_be_seen_beside_it_stays() {
    // The box goes on below the area.
    let pdf = drawn_page("150 480 230 40 re f");
    let output = redact(&pdf, &[area(300.0, 500.0, 500.0, 560.0)]);
    assert!(is_near(
        &boxes(&output.pdf)[0],
        [150.0, 480.0, 380.0, 520.0]
    ));
}

// ---------------------------------------------------------------------------
// Backgrounds
// ---------------------------------------------------------------------------

/// White words on a dark header, drawn in several ways.
fn headers() -> Vec<(&'static str, String)> {
    let words = "1 g BT /F1 12 Tf 110 605 Td (Name Priya Total) Tj ET 0 g";
    [
        ("box", "0.1 0.2 0.5 rg 100 595 200 30 re f"),
        ("lines", "0.1 g 100 595 m 300 595 l 300 625 l 100 625 l h f"),
        ("gradient", "q 100 595 200 30 re W n /Sh1 sh Q"),
        ("picture", "q 200 0 0 30 100 595 cm /Im1 Do Q"),
        (
            "picture in strips",
            "q 200 0 0 10 100 595 cm /Im1 Do Q q 200 0 0 10 100 605 cm /Im3 Do Q \
             q 200 0 0 10 100 615 cm /Im4 Do Q",
        ),
    ]
    .into_iter()
    .map(|(name, header)| (name, format!("{header} {words}")))
    .collect()
}

#[cfg(feature = "pdfium")]
#[test]
#[serial_test::serial(pdfium)]
fn white_text_stays_readable_on_its_background() {
    for (name, content) in headers() {
        let pdf = drawn_page(&content);
        // In the header, and drawn by hand beyond its lower edge.
        for areas in [
            strips(&pdf, "Priya"),
            vec![area(144.0, 590.0, 175.0, 616.0)],
            vec![area(144.0, 590.0, 175.0, 630.0)],
        ] {
            let output = redact(&pdf, &areas);
            assert_eq!(letters(&output.pdf).replace(' ', ""), "NameTotal", "{name}");
            // Beside the words and between them.
            for gray in gray_at(
                &output.pdf,
                &[(105.0, 610.0), (106.0, 608.0), (220.0, 610.0)],
            ) {
                assert!(gray < 160, "{name}: white text on {gray}");
            }
            // Nothing is black beside the bar.
            assert!(name != "picture" || !holds(&output.pdf, "PICTURE-DATA"));
            let mut black = bars(&output.pdf).into_iter().flatten();
            assert!(black.all(|(x, _)| (141.0..177.0).contains(&x)), "{name}");
        }
    }
}

#[test]
fn small_pictures_that_may_be_letters_leave_nothing() {
    let letters_as_pictures = |word: &str| -> String {
        let mut x = 100.0;
        word.chars()
            .map(|letter| {
                let width = if "il".contains(letter) { 3.0 } else { 7.0 };
                x += width;
                format!("q {width} 0 0 12 {} 600 cm /Im1 Do Q\n", x - width)
            })
            .collect()
    };
    let text = "BT /F1 12 Tf 160 601 Td (stays) Tj ET";
    let [first, second] = ["priya", "yapir"].map(|word| letters_as_pictures(word) + text);
    let pdf = assert_same_file(&first, &second, &[area(98.0, 601.0, 135.0, 611.0)]);
    let left = content_operators(&pdf);
    assert!(
        !left.contains(&"Do".to_string()) && !left.contains(&"re".to_string()),
        "{left:?}"
    );
}

#[test]
fn tables_keep_their_lines_and_cells() {
    // All lines in one path, one path for each, and drawn lines.
    let text = "BT /F1 12 Tf 110 605 Td (Priya) Tj 100 0 Td (Paid) Tj ET";
    let tables = [
        "100 595 200 0.5 re 100 625 200 0.5 re 100 595 0.5 30 re 200 595 0.5 30 re f",
        "100 595 200 0.5 re f 100 625 200 0.5 re f 100 595 0.5 30 re f 200 595 0.5 30 re f",
        "0.5 w 100 595 m 300 595 l 100 625 m 300 625 l S",
        "0.5 w 100 595 200 30 re S",
        "0.9 g 100 595 100 30 re f 0.8 g 200 595 100 30 re f 0 g",
    ];
    for table in tables {
        let pdf = drawn_page(&format!("{table} {text}"));
        let before = content_operators(&redact(&pdf, &[area(400.0, 100.0, 420.0, 110.0)]).pdf);
        let output = redact(&pdf, &[area(105.0, 600.0, 150.0, 618.0)]);
        let after = content_operators(&output.pdf);
        let count = |all: &[String], one: &str| all.iter().filter(|found| *found == one).count();
        for operator in ["re", "l", "f", "S"] {
            assert_eq!(count(&before, operator), count(&after, operator), "{table}");
        }
        assert_eq!(codes(&output), Vec::<&str>::new(), "{table}");
        assert_eq!(letters(&output.pdf), "Paid");
    }
    // An area across the upper line takes nothing but the text.
    let pdf = drawn_page(&format!("{} {text}", tables[1]));
    let output = redact(&pdf, &[area(105.0, 600.0, 150.0, 640.0)]);
    assert_eq!(codes(&output), Vec::<&str>::new());
    assert_eq!(
        content_operators(&output.pdf)
            .iter()
            .filter(|o| *o == "re")
            .count(),
        4
    );
}

#[test]
fn a_path_or_picture_that_reaches_beyond_the_area_is_reported() {
    let cases = [
        "100 600 m 400 610 l 380 700 l f",
        "q 300 0 0 100 100 600 cm /Im1 Do Q",
        // A bar of a chart whose end is in the area.
        "0.5 g 100 600 200 20 re f",
    ];
    for content in cases {
        let output = redact(&drawn_page(content), &[area(290.0, 590.0, 320.0, 640.0)]);
        assert_eq!(
            content_operators(&output.pdf),
            Vec::<String>::new(),
            "{content}"
        );
        assert_eq!(codes(&output), ["over_redaction"], "{content}");
        assert_near(single_bar(&output.pdf), [290.0, 590.0, 320.0, 640.0]);
    }
}

// ---------------------------------------------------------------------------
// Things over text
// ---------------------------------------------------------------------------

const HIDDEN_LINE: &str = "BT /F1 12 Tf 100 600 Td (IBAN XX12 3456) Tj 0 -200 Td (stays) Tj ET";

#[test]
fn text_under_something_opaque_in_the_area_goes() {
    let covers = [
        // An old black box, and a white one: they stay.
        ("0 g 95 595 110 18 re f", true),
        ("1 g 95 595 110 18 re f", true),
        // A black box with round corners, and one drawn as many strips.
        (
            "0 g 97 595 m 203 595 l 206 598 206 610 203 613 c 97 613 l 94 610 94 598 97 595 c f",
            false,
        ),
        ("q 110 0 0 18 95 595 cm /Im1 Do Q", false),
        (
            "q 110 0 0 6 95 595 cm /Im1 Do Q q 110 0 0 6 95 601 cm /Im1 Do Q \
             q 110 0 0 6 95 607 cm /Im1 Do Q",
            false,
        ),
        ("q 95 595 110 18 re W n /Sh1 sh Q", true),
        // Struck out with a broad pen.
        ("0 G 18 w 95 604 m 205 604 l S", false),
        ("0 G 9 w 95 600 m 205 602 l 95 608 l S", false),
    ];
    for (cover, stays) in covers {
        let pdf = drawn_page(&format!("{HIDDEN_LINE} {cover}"));
        // Over the left end only.
        let output = redact(&pdf, &[area(90.0, 590.0, 99.0, 620.0)]);
        assert_eq!(letters(&output.pdf), "stays", "{cover}");
        assert!(codes(&output).contains(&"hidden_text_removed"), "{cover}");
        let left = content_operators(&output.pdf);
        assert_eq!(
            left.iter().any(|o| o == "f" || o == "sh"),
            stays,
            "{cover}: {left:?}"
        );
        assert_eq!(bars(&output.pdf).len(), 1, "hidden text gets no bar");
    }
}

#[test]
fn black_shows_where_text_may_have_been_seen() {
    // A layer that may be off, and a picture whose mask cannot be read.
    for cover in [
        "/OC /Layer BDC 0 g 95 595 110 18 re f EMC",
        "q 110 0 0 18 95 595 cm /Im5 Do Q",
    ] {
        let pdf = page_with(&format!("{HIDDEN_LINE} {cover}"), |document, page| {
            let mut own = resources(document);
            let mask = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
            };
            let mask = document.add_object(Stream::new(mask, vec![1, 2, 3]));
            let masked = picture(document, dictionary! { "SMask" => mask });
            own.set("XObject", dictionary! { "Im5" => masked });
            let layer = document.add_object(dictionary! {
                "Type" => "OCG",
                "Name" => Object::string_literal("One"),
            });
            own.set("Properties", dictionary! { "Layer" => layer });
            page.set("Resources", own);
        });
        let output = redact(&pdf, &[area(90.0, 590.0, 99.0, 620.0)]);
        assert_eq!(letters(&output.pdf), "stays", "{cover}");
        assert!(codes(&output).contains(&"over_redaction"), "{cover}");
        let widest = bars(&output.pdf).into_iter().flatten().map(|(x, _)| x);
        assert!(widest.fold(0.0, f64::max) > 185.0, "{cover}: no bar");
    }
}

#[test]
fn text_that_shows_through_stays() {
    let covers = [
        "q /Half gs 0 g 95 595 110 18 re f Q",
        "q /Marker gs 1 1 0 rg 95 595 110 18 re f Q",
        "0 G 95 595 110 18 re S",
        "q /Half gs 0 G 18 w 95 604 m 205 604 l S Q",
        // Around the text, open to the right.
        "0 G 4 w 230 580 m 93 580 l 93 625 l 230 625 l S",
        // The right side of this picture is empty.
        "q 300 0 0 18 -60 595 cm /Im2 Do Q",
        // Drawn over the place of the text, but clipped to somewhere else.
        "q 90 590 8 30 re W n 0 g 90 590 200 30 re f Q",
        "q 90 590 m 98 605 l 90 620 l h 300 590 m 310 590 l 300 600 l h W n 0 g 90 590 300 30 re f Q",
    ];
    for cover in covers {
        let pdf = drawn_page(&format!("{HIDDEN_LINE} {cover}"));
        let output = redact(&pdf, &[area(90.0, 590.0, 97.0, 620.0)]);
        assert_eq!(letters(&output.pdf), "IBAN XX12 3456stays", "{cover}");
        assert!(!codes(&output).contains(&"hidden_text_removed"), "{cover}");
    }
}

#[test]
fn the_text_of_a_scan_goes_with_its_picture() {
    let scan = "q 600 0 0 800 0 0 cm /Im1 Do Q";
    let text = "BT /F1 12 Tf 100 600 Td (Priya Sharma) Tj 0 -300 Td (far below) Tj ET";
    let invisible = text.replace("BT", "BT 3 Tr");
    for content in [
        format!("{text} {scan}"),
        format!("{invisible} {scan}"),
        format!("{scan} {invisible}"),
    ] {
        let output = redact(&drawn_page(&content), &[area(100.0, 598.0, 180.0, 612.0)]);
        assert_eq!(letters(&output.pdf), "", "{content}");
        assert!(codes(&output).contains(&"hidden_text_removed"));
        assert!(codes(&output).contains(&"over_redaction"));
        assert_near(single_bar(&output.pdf), [100.0, 598.0, 180.0, 612.0]);
    }
}

#[test]
fn things_under_a_removed_picture_do_not_show_up() {
    let word = outlines("Priya", 24.0, 220.0, 600.0).concat();
    for hidden in [
        format!("{word} f"),
        "q 40 0 0 20 220 600 cm /Im2 Do Q".to_string(),
    ] {
        let content = format!("{hidden} q 300 0 0 100 90 560 cm /Im1 Do Q");
        let output = redact(&drawn_page(&content), &[area(80.0, 590.0, 100.0, 620.0)]);
        assert_eq!(content_operators(&output.pdf), Vec::<String>::new());
    }
}

/// `HIDDEN_LINE` with a comment over it.
fn page_with_comment(comment: Dictionary, drawing: Option<&str>) -> Vec<u8> {
    page_with(HIDDEN_LINE, |document, page| {
        let mut comment = comment;
        comment.set("Type", "Annot");
        comment.set("Rect", vec![95.into(), 595.into(), 205.into(), 613.into()]);
        if let Some(drawing) = drawing {
            let drawing = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 55.into(), 9.into()],
                    "Resources" => resources(&mut Document::new()),
                },
                drawing.as_bytes().to_vec(),
            ));
            comment.set("AP", dictionary! { "N" => drawing });
        }
        let comment = document.add_object(comment);
        page.set("Annots", vec![comment.into()]);
    })
}

#[test]
fn text_under_an_opaque_comment_goes_with_it() {
    let left_end = [area(90.0, 590.0, 99.0, 620.0)];
    let square = dictionary! { "Subtype" => "Square" };
    let stamp = dictionary! { "Subtype" => "Stamp" };
    let ink = dictionary! { "Subtype" => "Ink" };
    let inside = dictionary! { "Subtype" => "Square", "IC" => vec![0.into()] };
    for (comment, drawing) in [
        (&square, Some("0 g 0 0 55 9 re f")),
        (&stamp, Some("q 0 0 55 9 re W n 0 g 0 0 55 9 re f Q")),
        (&ink, Some("9 w 0 4.5 m 55 4.5 l S")),
        // Nobody can tell what this one draws.
        (&stamp, Some("/Missing gs 0 g 0 0 55 9 re f")),
        (&inside, None),
    ] {
        let output = redact(&page_with_comment(comment.clone(), drawing), &left_end);
        assert_eq!(letters(&output.pdf), "stays", "{comment:?} {drawing:?}");
    }
    let marker = dictionary! { "Subtype" => "Highlight" };
    let hidden = dictionary! { "Subtype" => "Square", "F" => 2 };
    for (comment, drawing) in [
        (&marker, Some("1 1 0 rg 0 0 55 9 re f")),
        (&hidden, Some("0 g 0 0 55 9 re f")),
        (&square, Some("1 0 0 RG 1 1 53 7 re S")),
        (&square, Some("/Half gs 0 g 0 0 55 9 re f")),
        (&square, None),
    ] {
        let output = redact(&page_with_comment(comment.clone(), drawing), &left_end);
        assert_eq!(
            letters(&output.pdf),
            "IBAN XX12 3456stays",
            "{comment:?} {drawing:?}"
        );
    }
}

#[test]
fn hidden_parts_of_a_picture_under_an_area_go() {
    // The picture shows only on the right; its left part lies under the area.
    for clip in ["300 600 50 40 re W n", "0 0 10 10 re W n"] {
        let content = format!("q {clip} q 300 0 0 40 100 600 cm /Im1 Do Q Q {HIDDEN_LINE}");
        let output = redact(&drawn_page(&content), &[area(95.0, 625.0, 180.0, 635.0)]);
        assert!(!holds(&output.pdf, "PICTURE-DATA"), "{clip}");
        assert!(codes(&output).contains(&"over_redaction"), "{clip}");
        assert_eq!(bars(&output.pdf).len(), 1, "no black where it was");
    }
}

// ---------------------------------------------------------------------------
// A page that was redacted before
// ---------------------------------------------------------------------------

#[cfg(feature = "pdfium")]
#[test]
#[serial_test::serial(pdfium)]
fn redacting_a_page_again_opens_nothing() {
    let text = "BT /F1 12 Tf 14 TL 100 600 Td (Pay Priya Sharma of Pune now) Tj T* \
                (IBAN XX12 3456 on Friday) Tj ET";
    let source = drawn_page(text);
    // Redacted by this engine, and boxes that someone put over the text.
    let once = redact(&source, &strips(&source, "Sharma")).pdf;
    let boxed = drawn_page(&format!("{text} 0 g 150 594 48 18 re f 95 583 60 12 re f"));
    for page in [once, boxed] {
        let before = draw(&page);
        for step in 0..24 {
            let left = 96.0 + 6.0 * f64::from(step);
            for (width, bottom, top) in [(14.0, 601.0, 605.5), (40.0, 588.0, 612.0)] {
                let again = redact_pure(&page, &[area(left, bottom, left + width, top)])
                    .expect("redact it again");
                let after = draw(&again.pdf);
                let opened = before
                    .pixels()
                    .zip(after.pixels())
                    .filter(|(before, after)| before.0[0] == 0 && after.0[0] > 200)
                    .count();
                assert!(opened < 60, "{left} {width}: {opened} pixels opened");
                for hidden in ["Sharma", "IBAN"] {
                    let shown = letters(&page);
                    let left_now = letters(&again.pdf);
                    assert!(
                        !left_now.contains(hidden) || shown.contains(hidden),
                        "{hidden} came back"
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

#[test]
fn a_page_with_too_much_to_compare_is_refused() {
    // Many shapes in the area, each over all of many letters.
    let mut content = String::from("BT /F1 1 Tf 1 TL 100 700 Td\n");
    for _ in 0..200 {
        let _ = writeln!(content, "({}) Tj T*", "a".repeat(500));
    }
    content.push_str("ET\n");
    for index in 0..3_000 {
        let _ = writeln!(
            content,
            "0 g 90 480 m 400 {} l 420 760 l 90 740 l h f",
            480.0 + f64::from(index) * 0.01
        );
    }
    let result = redact_pure(&drawn_page(&content), &[area(90.0, 480.0, 95.0, 740.0)]);
    let error = result.expect_err("too much").to_string();
    assert!(
        error.contains("too much is drawn over each other"),
        "{error}"
    );
}

/// A picture that goes in one place stays in the file when all that the area
/// covered of it can still be seen in another, and only then.
#[test]
fn a_picture_in_two_places_goes_in_one_of_them() {
    let first = "q 200 0 0 100 100 600 cm /Im1 Do Q";
    let text = "BT /F1 12 Tf 110 610 Td (Pay Priya now) Tj ET";
    // The area is on the lower left quarter of the picture.
    let areas = strips(&drawn_page(text), "Priya");
    let second = "q 200 0 0 100 100 400 cm /Im1 Do Q";
    let shown = [
        second,
        "q 100 0 0 50 100 400 cm /Im1 Do Q",
        "q 100 400 100 50 re W n 200 0 0 100 100 400 cm /Im1 Do Q",
        "q 200 0 0 100 100 400 cm /Im1 Do Q 1 g BT /F1 12 Tf 110 410 Td (Other text) Tj ET",
        "q 200 0 0 100 100 400 cm /Im1 Do Q 0 g 220 460 20 20 re f",
        "q 200 0 0 100 100 400 cm /Im1 Do Q 0.5 w 100 412 m 250 412 l S",
        "/Fm1 Do",
    ];
    let hidden = [
        "q 200 400 100 100 re W n 200 0 0 100 100 400 cm /Im1 Do Q",
        "q 110 0 0 55 -100 400 cm /Im1 Do Q",
        "q 200 0 0 100 100 400 cm /Im1 Do Q 0 g 100 400 150 40 re f",
        "q 200 0 0 100 100 400 cm /Im1 Do Q 1 g 100 400 150 40 re f",
        "q 200 0 0 100 100 400 cm /Im1 Do Q 1 g 100 400 150 40 re f \
         BT 3 Tr /F1 12 Tf 110 405 Td (Other text) Tj ET",
        "q 200 0 0 100 100 400 cm /Im1 Do Q q 200 0 0 100 100 400 cm /Im4 Do Q",
        "q 2 0 0 1 100 400 cm /Im1 Do Q",
        "q /Faint gs 200 0 0 100 100 400 cm /Im1 Do Q",
        "q /Screen gs 200 0 0 100 100 400 cm /Im1 Do Q",
        "q 200 0 0 100 100 400 cm /Im1 Do Q 0 0 1 rg 100 400 150 40 re f \
         1 g BT /F1 12 Tf 110 405 Td (Other text) Tj ET",
        "q 200 0 0 100 100 400 cm /Im1 Do Q 30 w 100 412 m 250 412 l S",
        "q 200 0 0 100 100 400 cm /Im1 Do Q BT /Signs 20 Tf 105 405 Td (nnnnnnn) Tj ET",
        "/Fm2 Do",
    ];
    let page = |other: &str| {
        page_with(&format!("{first} {other} {text}"), |document, page| {
            let mut own = resources(document);
            let pictures = own.get_mut(b"XObject").and_then(Object::as_dict_mut);
            let pictures = pictures.expect("pictures");
            let picture = pictures.get(b"Im1").expect("a picture").clone();
            let form = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                "Resources" => dictionary! { "XObject" => dictionary! { "Im1" => picture } },
            };
            let mut form = Stream::new(form, second.as_bytes().to_vec());
            pictures.set("Fm1", document.add_object(form.clone()));
            let layer = dictionary! { "Type" => "OCG", "Name" => Object::string_literal("A") };
            form.dict.set("OC", document.add_object(layer));
            pictures.set("Fm2", document.add_object(form));
            let states = own.get_mut(b"ExtGState").and_then(Object::as_dict_mut);
            let states = states.expect("settings");
            states.set("Faint", dictionary! { "ca" => Object::Real(0.05) });
            states.set("Screen", dictionary! { "BM" => "Screen" });
            let fonts = own.get_mut(b"Font").and_then(Object::as_dict_mut);
            let signs = dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "ZapfDingbats",
            };
            fonts.expect("fonts").set("Signs", signs);
            page.set("Resources", own);
        })
    };
    for other in shown {
        let output = redact(&page(other), &areas);
        assert!(codes(&output).contains(&"possible_copy_kept"), "{other}");
        let text = letters(&output.pdf);
        assert!(
            text.contains("Pay") && !text.contains("Priya"),
            "{other}: {text}"
        );
    }
    for other in hidden {
        let error = redact_pure(&page(other), &areas)
            .expect_err(other)
            .to_string();
        assert!(error.contains("remains reachable"), "{other}: {error}");
    }
}

/// A picture of which entries say that a part may not show does not stay.
#[test]
fn a_picture_that_may_not_show_all_of_itself_goes_or_is_refused() {
    let twice = "q 200 0 0 100 100 600 cm /Im1 Do Q q 200 0 0 100 100 400 cm /Im1 Do Q";
    let text = "BT /F1 12 Tf 110 610 Td (Pay Priya now) Tj ET";
    let areas = strips(&drawn_page(text), "Priya");
    for key in ["OC", "SMask", "Mask"] {
        let pdf = page_with(&format!("{twice} {text}"), |document, page| {
            let value: Object = match key {
                "OC" => {
                    let name = Object::string_literal("A");
                    let layer = dictionary! { "Type" => "OCG", "Name" => name };
                    document.add_object(layer).into()
                }
                "SMask" => picture(document, Dictionary::new()).into(),
                _ => vec![20.into(), 20.into()].into(),
            };
            let mut own = resources(document);
            let pictures = own.get_mut(b"XObject").and_then(Object::as_dict_mut);
            let shown = picture(document, dictionary! { key => value });
            pictures.expect("pictures").set("Im1", shown);
            page.set("Resources", own);
        });
        let error = redact_pure(&pdf, &areas).expect_err(key).to_string();
        assert!(error.contains("remains reachable"), "{key}: {error}");
    }
}

/// The text recognised in a scan is what the scan itself shows, so the scan is
/// no background of it.
#[test]
fn a_scan_with_recognised_text_does_not_stay_in_another_place() {
    let scan = |y: u32| format!("q 200 0 0 100 100 {y} cm /Im1 Do Q");
    let text = |mode: u32| format!("BT {mode} Tr /F1 12 Tf 110 610 Td (Pay Priya now) Tj ET");
    let areas = strips(&drawn_page(&text(0)), "Priya");
    for first in [
        format!("{} {}", scan(600), text(3)),
        format!("{} {}", text(0), scan(600)),
    ] {
        let pdf = drawn_page(&format!("{first} {}", scan(400)));
        let error = redact_pure(&pdf, &areas).expect_err(&first).to_string();
        assert!(error.contains("remains reachable"), "{first}: {error}");
    }
}

/// A soft mask is copied for each place where it is used.
#[test]
fn a_large_mask_in_very_many_places_is_refused() {
    let page = |places: usize, size: usize, entries: usize| {
        let mut content = String::from("BT /F1 12 Tf 100 600 Td (Pay Priya now) Tj ET\n");
        for place in 0..places {
            let _ = writeln!(content, "q 1 0 0 1 {place} 0 cm /G1 gs 0 0 9 9 re f Q");
        }
        let pdf = page_with(&content, |document, page| {
            let form = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 9.into(), 9.into()],
                "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceGray" },
                "Resources" => dictionary! {},
            };
            let content = format!("1 g 0 0 9 9 re f %{}", "x".repeat(size));
            let form = document.add_object(Stream::new(form, content.into_bytes()));
            let mut settings = dictionary! {
                "SMask" => dictionary! { "Type" => "Mask", "S" => "Luminosity", "G" => form },
            };
            for entry in 0..entries {
                settings.set(format!("K{entry}"), 1);
            }
            let mut own = resources(document);
            own.set("ExtGState", dictionary! { "G1" => settings });
            page.set("Resources", own);
        });
        let areas = strips(
            &drawn_page("BT /F1 12 Tf 100 600 Td (Pay Priya now) Tj ET"),
            "Priya",
        );
        redact_pure(&pdf, &areas).map(|output| output.pdf)
    };
    let pdf = page(300, 2_000, 5).expect("ordinary masks");
    assert_eq!(
        content_operators(&pdf)
            .iter()
            .filter(|o| *o == "gs")
            .count(),
        300
    );
    for (places, size, entries) in [(200, 500_000, 0), (100, 0, 12_000)] {
        let error = page(places, size, entries).expect_err("too many copies");
        assert!(error.to_string().contains("too many places"), "{error}");
    }
}

#[test]
fn odd_shapes_do_not_stop_a_redaction() {
    for content in [
        "0 0 m f 100 600 m f 100 600 m 100 600 l S",
        "100 600 0 0 re f 100 600 50 0 re S 100 600 -50 -20 re f",
        "q 0 0 0 0 100 600 cm /Im1 Do Q",
        "q 100 600 0 0 re W n /Sh1 sh Q",
        "q 1 0 0 0 100 600 cm 0 0 10 10 re f Q",
        "100 600 50 20 re 300 600 l h f",
        "100 600 m 100000000 600 l 100000000 100000000 l f",
        "q 0.0000001 0 0 0.0000001 100 600 cm 0 0 100000000 100000000 re W n /Sh1 sh Q",
        "q 0.7 0.7 -0.7 0.7 150 600 cm 0 0 30 30 re W n 0 0 300 300 re f Q",
        "0 w 100 605 m 150 605 l S 10000000 w 100 605 m 150 605 l S",
    ] {
        let pdf = drawn_page(&format!("{content} {HIDDEN_LINE}"));
        match redact_pure(&pdf, &[area(95.0, 595.0, 160.0, 625.0)]) {
            Ok(output) => assert!(!letters(&output.pdf).contains("IBAN"), "{content}"),
            Err(error) => assert_eq!(
                error.stable_code(),
                "unsupported_feature",
                "{content}: {error}"
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Patterns and soft masks
// ---------------------------------------------------------------------------

fn stream(document: &mut Document, dict: Dictionary, content: &str) -> ObjectId {
    document.add_object(Stream::new(dict, content.as_bytes().to_vec()))
}

fn box_of(left: i64, bottom: i64, right: i64, top: i64) -> Vec<Object> {
    vec![left.into(), bottom.into(), right.into(), top.into()]
}

/// The resources of [`drawn_page`] and: the patterns `Blend` (a gradient),
/// `Fade` (one that lets things through), `Once` (a picture drawn once) and
/// `Often` (one drawn every ten points), and the soft masks `Thin` (a gradient),
/// `Blur` (a picture from 80, 580 to 320, 640, moved by 1000) and `Off`.
fn with_patterns(document: &mut Document) -> Dictionary {
    let mut resources = resources(document);
    let gradient = |from: f64, to: f64| {
        dictionary! {
            "Type" => "Pattern",
            "PatternType" => 2,
            "Shading" => dictionary! {
                "ShadingType" => 2,
                "ColorSpace" => "DeviceGray",
                "Coords" => vec![0.into(), 0.into(), 600.into(), 0.into()],
                "Extend" => vec![true.into(), true.into()],
                "Function" => dictionary! {
                    "FunctionType" => 2,
                    "Domain" => vec![0.into(), 1.into()],
                    "C0" => vec![from.into()],
                    "C1" => vec![to.into()],
                    "N" => 1,
                },
            },
        }
    };
    let blend = document.add_object(gradient(0.1, 0.4));
    let alpha = document.add_object(gradient(0.9, 0.6));
    let form = |bounds: Vec<Object>, resources: Dictionary| {
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => bounds,
            "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceGray" },
            "Resources" => resources,
        }
    };
    let own = dictionary! { "Pattern" => dictionary! { "P1" => alpha } };
    let thin = form(box_of(0, 0, 600, 800), own);
    let thin = stream(document, thin, "/Pattern cs /P1 scn 0 0 600 800 re f");
    let own =
        dictionary! { "XObject" => dictionary! { "Im1" => picture(document, Dictionary::new()) } };
    let blur = form(box_of(1080, 580, 1320, 640), own.clone());
    let blur = stream(document, blur, "q 240 0 0 60 1080 580 cm /Im1 Do Q");
    let settings = |form: ObjectId| {
        dictionary! {
            "SMask" => dictionary! { "Type" => "Mask", "S" => "Luminosity", "G" => form },
        }
    };
    let tile = |bounds: Vec<Object>, step: i64, resources: Dictionary| {
        dictionary! {
            "Type" => "Pattern",
            "PatternType" => 1,
            "PaintType" => 1,
            "TilingType" => 1,
            "BBox" => bounds,
            "XStep" => step,
            "YStep" => step,
            "Resources" => resources,
        }
    };
    let faded = dictionary! {
        "ExtGState" => dictionary! { "G1" => settings(thin) },
        "Pattern" => dictionary! { "P1" => blend },
    };
    let fade = tile(box_of(0, 0, 600, 800), 900, faded);
    let fade = stream(
        document,
        fade,
        "/G1 gs /Pattern cs /P1 scn 0 0 600 800 re f",
    );
    let once = tile(box_of(0, 0, 600, 800), 900, own.clone());
    let once = stream(document, once, "q 600 0 0 800 0 0 cm /Im1 Do Q");
    let often = tile(box_of(0, 0, 10, 10), 10, own);
    let often = stream(document, often, "q 6 0 0 6 0 0 cm /Im1 Do Q");
    resources.set(
        "Pattern",
        dictionary! { "Blend" => blend, "Fade" => fade, "Once" => once, "Often" => often },
    );
    let states = resources
        .get_mut(b"ExtGState")
        .and_then(Object::as_dict_mut);
    let states = states.expect("the settings");
    states.set("Thin", settings(thin));
    states.set("Blur", settings(blur));
    let letter = "1 g 128 600 2 12 re f 128 610 8 2 re f 128 605 7 2 re f";
    let letter = stream(
        document,
        form(box_of(80, 580, 320, 640), Dictionary::new()),
        letter,
    );
    states.set("Boxes", settings(letter));
    states.set("Off", dictionary! { "SMask" => "None" });
    resources
}

fn patterned_page(content: &str) -> Vec<u8> {
    page_with(content, |document, page| {
        let resources = with_patterns(document);
        page.set("Resources", resources);
    })
}

/// The same content in a form as large as the page.
fn patterned_form(content: &str) -> Vec<u8> {
    page_with("q 1 0 0 1 0 0 cm /X1 Do Q", |document, page| {
        let form = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => box_of(0, 0, 600, 800),
            "Resources" => with_patterns(document),
        };
        let form = stream(document, form, content);
        page.set(
            "Resources",
            dictionary! { "XObject" => dictionary! { "X1" => form } },
        );
    })
}

const HEADER: &str = "1 g BT /F1 12 Tf 100 600 Td (Pay Priya Sharma now) Tj ET \
                      0 g BT /F1 12 Tf 100 500 Td (The rest) Tj ET";

#[test]
fn a_background_with_a_gradient_stays_behind_its_text() {
    for background in [
        "/Pattern cs /Blend scn 80 580 240 60 re f",
        "/Pattern cs /Fade scn 80 580 240 60 re f",
        "/Pattern cs /Often scn 80 580 240 60 re f",
        "q /Thin gs 0.2 g 80 580 240 60 re f Q",
        "/Thin gs 0.2 g 80 580 240 60 re f /Off gs",
    ] {
        let content = format!("{background} {HEADER}");
        for pdf in [patterned_page(&content), patterned_form(&content)] {
            for areas in [
                strips(&pdf, "Priya Sharma"),
                vec![area(590.0, 5.0, 595.0, 9.0)],
            ] {
                let output = redact(&pdf, &areas);
                assert_eq!(codes(&output), Vec::<&str>::new(), "{background}");
                assert!(
                    letters(&output.pdf).ends_with(" nowThe rest"),
                    "{background}"
                );
                #[cfg(feature = "pdfium")]
                {
                    let places = [(85.0, 585.0), (240.0, 630.0), (310.0, 610.0), (90.0, 501.0)];
                    let (before, after) = (gray_at(&pdf, &places), gray_at(&output.pdf, &places));
                    let near = before.iter().zip(&after).all(|(a, b)| a.abs_diff(*b) < 4);
                    assert!(near, "{background}: {before:?} and {after:?}");
                }
            }
        }
    }
}

#[test]
fn a_pattern_that_shows_something_once_goes_like_a_picture() {
    let content = format!("/Pattern cs /Once scn 80 580 240 60 re f {HEADER}");
    for pdf in [patterned_page(&content), patterned_form(&content)] {
        let output = redact(&pdf, &strips(&pdf, "Priya Sharma"));
        assert_eq!(codes(&output), ["over_redaction"]);
        assert_eq!(letters(&output.pdf), "Pay  nowThe rest");
        assert!(!holds(&output.pdf, "PatternType"));
        #[cfg(feature = "pdfium")]
        assert!((100..160).contains(&gray_at(&output.pdf, &[(310.0, 630.0)])[0]));
    }
    // Dark text can be read without it.
    let content = "/Pattern cs /Once scn 80 580 240 60 re f \
                   0 g BT /F1 12 Tf 100 600 Td (Pay Priya Sharma now) Tj ET";
    let pdf = patterned_page(content);
    let output = redact(&pdf, &strips(&pdf, "Priya Sharma"));
    assert!(!content_operators(&output.pdf).contains(&"f".to_string()));
}

#[test]
fn a_blurred_shadow_goes_only_when_it_is_in_an_area() {
    // The mask was made for a place 1000 points to the right.
    let shadow = "q 1 0 0 1 -1000 0 cm /Blur gs 0 g 1080 580 240 60 re f /Off gs Q";
    let card = "1 g 90 590 220 40 re f";
    let content = format!("{shadow} {card} {}", HEADER.replacen("1 g", "0 g", 1));
    for pdf in [patterned_page(&content), patterned_form(&content)] {
        let output = redact(&pdf, &[area(100.0, 498.0, 120.0, 512.0)]);
        assert!(holds(&output.pdf, "Luminosity"));
        #[cfg(feature = "pdfium")]
        {
            let places = [
                (84.0, 584.0),
                (150.0, 635.0),
                (316.0, 610.0),
                (330.0, 610.0),
            ];
            let (before, after) = (gray_at(&pdf, &places), gray_at(&output.pdf, &places));
            let near = before.iter().zip(&after).all(|(a, b)| a.abs_diff(*b) < 4);
            assert!(near && before[0] < 250, "{before:?} and {after:?}");
        }
        let output = redact(&pdf, &strips(&pdf, "Priya Sharma"));
        assert!(!holds(&output.pdf, "Luminosity"));
        assert_eq!(codes(&output), ["over_redaction"]);
        assert_eq!(letters(&output.pdf), "Pay  nowThe rest");
        // Nothing but the card is there now.
        let fills = content_operators(&output.pdf);
        if !fills.contains(&"Do".to_string()) {
            assert_eq!(fills.iter().filter(|operator| *operator == "f").count(), 1);
        }
    }
    // Nobody knows whether it hid the text under it.
    let over = format!("{HEADER} {shadow}");
    let error = redact_pure(&patterned_page(&over), &[area(300.0, 620.0, 318.0, 636.0)])
        .expect_err("the shadow lies over text");
    assert!(error.to_string().contains("may hide text"), "{error}");
}

/// A soft mask can draw a letter with a few boxes.
#[test]
fn a_mask_with_the_shape_of_a_letter_goes_with_what_it_shows() {
    let content = format!("q /Boxes gs 0 g 80 580 240 60 re f Q {HEADER}");
    let pdf = patterned_page(&content.replacen("1 g", "0 g", 1));
    let output = redact(&pdf, &[area(127.0, 598.0, 140.0, 614.0)]);
    assert!(!holds(&output.pdf, "Luminosity"));
}

/// A shadow can be a form that a soft mask makes faint. It goes as a whole when
/// an area is on it, and the white text on it stays readable.
#[test]
fn a_shadow_in_a_form_under_a_mask_goes() {
    let text = "1 g BT /F1 12 Tf 100 600 Td (Pay Priya now) Tj ET";
    let page = |inside: &str| {
        let content = format!("0.1 g 80 560 300 80 re f q /Blur gs /Shadow Do Q {text}");
        page_with(&content, |document, page| {
            let own = dictionary! {
                "XObject" => dictionary! { "Im1" => picture(document, Dictionary::new()) },
            };
            let mask = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => box_of(90, 590, 290, 620),
                "Group" => dictionary! { "S" => "Transparency", "CS" => "DeviceGray" },
                "Resources" => own,
            };
            let mask = stream(document, mask, "q 200 0 0 30 90 590 cm /Im1 Do Q");
            let mask = dictionary! { "Type" => "Mask", "S" => "Luminosity", "G" => mask };
            let shadow = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => box_of(90, 590, 290, 620),
                "Group" => dictionary! { "S" => "Transparency" },
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => helvetica() } },
            };
            let shadow = stream(document, shadow, inside);
            let mut own = resources(document);
            own.set(
                "ExtGState",
                dictionary! { "Blur" => dictionary! { "SMask" => mask } },
            );
            own.set("XObject", dictionary! { "Shadow" => shadow });
            page.set("Resources", own);
        })
    };
    let output = redact(&page("0 g 90 590 200 30 re f"), &strips(&page(""), "Priya"));
    assert_eq!(letters(&output.pdf), "Pay  now");
    assert!(!holds(&output.pdf, "Luminosity"));
    assert!(has_box_around(&output.pdf, [92.0, 592.0, 288.0, 618.0]));
}

/// Text with a gradient is a box that shows in the shape of letters. Not one of
/// them can be taken out, and all of them must not go unasked.
#[test]
fn text_that_is_drawn_as_a_mask_is_refused() {
    let below = "BT /F1 12 Tf 100 500 Td (Pay Priya now) Tj ET";
    let content = format!("q /Letters gs 0.2 0.4 0.8 rg 90 590 300 40 re f Q {below}");
    let pdf = page_with(&content, |document, page| {
        let form = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => box_of(90, 590, 390, 630),
            "Group" => dictionary! { "S" => "Transparency" },
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => helvetica() } },
        };
        let text = "BT /F1 12 Tf 100 600 Td (Paid to Hannah) Tj ET";
        let form = stream(document, form, text);
        let mask = dictionary! { "Type" => "Mask", "S" => "Alpha", "G" => form };
        let mut own = resources(document);
        own.set(
            "ExtGState",
            dictionary! { "Letters" => dictionary! { "SMask" => mask } },
        );
        page.set("Resources", own);
    });
    let error = redact_pure(&pdf, &[area(101.0, 602.0, 110.0, 606.0)]);
    let error = error.expect_err("a part of the mask").to_string();
    assert!(error.contains("drawn as a mask"), "{error}");
    let output = redact(&pdf, &strips(&pdf, "Priya"));
    assert_eq!(letters(&output.pdf), "Pay  now");
    assert!(holds(&output.pdf, "Alpha"));
}

/// What cannot be read goes when it is small. A large part of the page does not.
#[test]
fn a_form_over_much_of_the_page_does_not_go_as_a_whole() {
    let unread = "BT /Missing 9 Tf (a) Tj ET";
    let content = format!("{HEADER} {unread}");
    let pdf = patterned_form(&content);
    for area in [
        area(100.0, 598.0, 120.0, 612.0),
        area(590.0, 5.0, 595.0, 9.0),
    ] {
        let error = redact_pure(&pdf, &[area]).expect_err("the form cannot be read");
        assert_eq!(error.stable_code(), "unsupported_feature");
        assert!(error.to_string().contains("much of the page"), "{error}");
    }
    // A small one leaves something behind white text.
    let page = |text: &str| {
        let content = format!("q /X1 Do Q {text} BT /F1 12 Tf 100 600 Td (Pay Priya now) Tj ET");
        page_with(&content, |document, page| {
            let form = dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => box_of(90, 590, 290, 620),
                "Resources" => Dictionary::new(),
            };
            let form = stream(document, form, &format!("0 g 90 590 200 30 re f {unread}"));
            let mut own = resources(document);
            own.set("XObject", dictionary! { "X1" => form });
            page.set("Resources", own);
        })
    };
    let pdf = page("1 g");
    let output = redact(&pdf, &[area(128.0, 600.0, 150.0, 608.0)]);
    assert_eq!(codes(&output), ["over_redaction"]);
    assert_eq!(letters(&output.pdf), "Pay  now");
    assert!(has_box_around(&output.pdf, [91.0, 591.0, 289.0, 619.0]));
}

#[test]
fn patterns_and_masks_that_say_nothing_are_refused() {
    let area = [area(100.0, 598.0, 120.0, 612.0)];
    for content in [
        "/Pattern cs 80 580 240 60 re f",
        "/Pattern cs 0.5 scn 80 580 240 60 re f",
        "/Pattern cs /Nothing scn 80 580 240 60 re f",
        "0.5 g /Once scn 80 580 240 60 re f",
    ] {
        let error = redact_pure(&patterned_page(content), &area).expect_err(content);
        assert_eq!(error.stable_code(), "unsupported_feature", "{content}");
    }
}

/// A picture that lets much through can be the background of white text too.
#[test]
fn text_on_a_picture_that_fades_out_stays_readable() {
    let content = "q 240 0 0 60 80 580 cm /Fading Do Q \
                   1 g BT /F1 12 Tf 100 600 Td (Pay Priya now) Tj ET";
    let pdf = page_with(content, |document, page| {
        let mask = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 2, "Height" => 1,
                "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            },
            vec![120, 90],
        ));
        let fading = picture(document, dictionary! { "SMask" => mask });
        let mut own = resources(document);
        own.set("XObject", dictionary! { "Fading" => fading });
        page.set("Resources", own);
    });
    let output = redact(&pdf, &strips(&pdf, "Priya"));
    assert!(has_box_around(&output.pdf, [81.0, 581.0, 319.0, 639.0]));
}
