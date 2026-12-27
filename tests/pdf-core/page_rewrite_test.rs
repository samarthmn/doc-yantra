//! Pages that are read into a list and written again with nothing removed must
//! look and read as before.

#![cfg(feature = "pdfium")]

use std::path::{Path, PathBuf};

use image::RgbImage;
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use pdf_core::raster::{RenderOptions, render_page};
use pdf_core::testkit::layouts::{LayoutFont, LayoutPage, PageFrame, TextLayout};
use pdf_core::testkit::{page_letters, rewrite_pages};

/// How far a letter may move, in points.
const PLACE_TOLERANCE: f64 = 0.02;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn liberation_sans() -> Vec<u8> {
    let path = repository().join("packages/doc-yantra-fonts/fonts/LiberationSans-Regular.ttf");
    std::fs::read(path).expect("read the test font")
}

fn render(pdf: &[u8], page: u32, scale: f64) -> Result<RgbImage, String> {
    let options = RenderOptions {
        scale,
        ..RenderOptions::default()
    };
    let png = render_page(pdf, page, &options).map_err(|error| error.to_string())?;
    let image = image::load_from_memory(&png).map_err(|error| error.to_string())?;
    // Over white, as a viewer shows it.
    let image = image.to_rgba8();
    Ok(RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let [r, g, b, a] = image.get_pixel(x, y).0;
        let over =
            |value: u8| (u32::from(value) * u32::from(a) / 255 + 255 - u32::from(a)).min(255) as u8;
        image::Rgb([over(r), over(g), over(b)])
    }))
}

/// Says how two pages differ when drawn, if they do.
///
/// Most pages come out the same but for faint shades. pdfium puts every letter
/// on a whole pixel, though, so a letter that moves by a thousandth of a point
/// can move by a pixel. Pages where that happens are drawn larger, and there a
/// pixel must have a shade that the other page has within one pixel of it: a
/// third of a point. Letters are also compared by their exact place.
fn drawn_difference(before: &[u8], after: &[u8], page: u32) -> Option<String> {
    let (first, second) = match drawn_pair(before, after, page, 1.5) {
        Ok(Some(pair)) => pair,
        Ok(None) => return None,
        Err(problem) => return Some(problem),
    };
    let allowed = |image: &RgbImage| (image.width() * image.height()) as usize / 20_000;
    if differing_pixels(&first, &second, 0).0 <= allowed(&first) {
        return None;
    }
    let (first, second) = match drawn_pair(before, after, page, 3.0) {
        Ok(pair) => pair?,
        Err(problem) => return Some(problem),
    };
    let missing = differing_pixels(&first, &second, 1);
    let added = differing_pixels(&second, &first, 1);
    (missing.0 + added.0 > allowed(&first)).then(|| {
        format!(
            "{} and {} pixels differ, first at {:?} and {:?}",
            missing.0, added.0, missing.1, added.1
        )
    })
}

/// Both pages drawn at `scale`; `None` when neither can be drawn.
fn drawn_pair(
    before: &[u8],
    after: &[u8],
    page: u32,
    scale: f64,
) -> Result<Option<(RgbImage, RgbImage)>, String> {
    match (render(before, page, scale), render(after, page, scale)) {
        (Ok(before), Ok(after)) if before.dimensions() == after.dimensions() => {
            Ok(Some((before, after)))
        }
        (Ok(_), Ok(_)) => Err("the page has another size".to_string()),
        (Err(_), Err(_)) => Ok(None),
        (before, after) => Err(format!(
            "drawn: {:?} and {:?}",
            before.is_ok(),
            after.is_ok()
        )),
    }
}

/// How many pixels of `image` have a shade that `other` does not have within
/// `reach` pixels, and the first of them.
fn differing_pixels(image: &RgbImage, other: &RgbImage, reach: u32) -> (usize, Option<(u32, u32)>) {
    let (width, height) = image.dimensions();
    let mut count = 0;
    let mut first = None;
    for (x, y, pixel) in image.enumerate_pixels() {
        let near = |a: [u8; 3]| pixel.0.iter().zip(a).all(|(a, b)| a.abs_diff(b) <= 24);
        if near(other.get_pixel(x, y).0) {
            continue;
        }
        let (mut low, mut high) = ([u8::MAX; 3], [0u8; 3]);
        for row in y.saturating_sub(reach)..(y + reach + 1).min(height) {
            for column in x.saturating_sub(reach)..(x + reach + 1).min(width) {
                let shade = other.get_pixel(column, row).0;
                for channel in 0..3 {
                    low[channel] = low[channel].min(shade[channel]);
                    high[channel] = high[channel].max(shade[channel]);
                }
            }
        }
        // Between the lightest and the darkest is what an edge can be.
        let between =
            std::array::from_fn(|channel| pixel.0[channel].clamp(low[channel], high[channel]));
        if !near(between) {
            count += 1;
            first.get_or_insert((x, y));
        }
    }
    (count, first)
}

/// Says how the letters of two pages differ, if they do: their order, their text
/// or their place.
fn letter_difference(before: &[u8], after: &[u8], page: u32) -> Option<String> {
    let (before, after) = match (page_letters(before, page), page_letters(after, page)) {
        (Ok(before), Ok(after)) => (before, after),
        // The page-text reader has limits of its own.
        (Err(_), _) => return None,
        (Ok(_), Err(error)) => return Some(format!("letters cannot be read: {error}")),
    };
    if before.len() != after.len() {
        return Some(format!("{} letters became {}", before.len(), after.len()));
    }
    let far = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1) > PLACE_TOLERANCE;
    before
        .iter()
        .zip(&after)
        .find(|(a, b)| a.text != b.text || far(a.origin, b.origin) || far(a.up, b.up))
        .map(|(a, b)| format!("{a:?} became {b:?}"))
}

/// The content of every page and of the forms it names, by object.
fn contents(pdf: &[u8]) -> Vec<(ObjectId, Vec<u8>)> {
    let document = Document::load_mem(pdf).expect("load the written file");
    let mut found = Vec::new();
    for page_id in document.get_pages().into_values() {
        let content = document.get_page_content(page_id).expect("page content");
        found.push((page_id, content));
        let page = document.get_dictionary(page_id).expect("page");
        let entry = |dict: &Dictionary, key: &[u8]| {
            let (_, object) = document.dereference(dict.get(key).ok()?).ok()?;
            object.as_dict().ok().cloned()
        };
        let forms = entry(page, b"Resources").and_then(|resources| entry(&resources, b"XObject"));
        for (_, form) in forms.iter().flat_map(Dictionary::iter) {
            let id = form.as_reference().expect("an indirect form");
            let stream = document.get_object(id).and_then(Object::as_stream);
            let stream = stream.expect("an XObject stream");
            let subtype = stream.dict.get(b"Subtype").and_then(Object::as_name);
            if subtype.is_ok_and(|subtype| subtype == b"Form") {
                let content = stream
                    .decompressed_content()
                    .unwrap_or_else(|_| stream.content.clone());
                found.push((id, content));
            }
        }
    }
    found
}

/// The first thing in `content` that the writer never writes.
fn grammar_error(content: &[u8]) -> Option<String> {
    let operations = Content::decode_strict(content)
        .map_err(|error| error.to_string())
        .ok()?
        .operations;
    let paints = |operator: &str| {
        matches!(
            operator,
            "TJ" | "S" | "s" | "f" | "f*" | "B" | "B*" | "b" | "b*" | "Do" | "BI" | "sh"
        )
    };
    let mut painted_since_open = vec![true];
    for (index, operation) in operations.iter().enumerate() {
        let operator = operation.operator.as_str();
        let next = operations
            .get(index + 1)
            .map_or("", |operation| operation.operator.as_str());
        let error = |what: &str| Some(format!("operation {index} ({operator}): {what}"));
        match operator {
            "Td" | "TD" | "T*" | "TL" | "Tc" | "Tw" | "Tz" | "Ts" | "'" | "\"" | "Tj" | "BMC"
            | "MP" | "DP" | "BX" | "EX" => return error("is never written"),
            "Tm" if next != "TJ" => return error("places nothing"),
            "TJ" => {
                let items = operation.operands[0].as_array().ok()?;
                let is_string =
                    |item: &Object| matches!(item, Object::String(text, _) if !text.is_empty());
                let ends = [items.first(), items.last()];
                if !ends.iter().all(|item| item.is_some_and(is_string)) {
                    return error("does not start and end with letters");
                }
                if items
                    .windows(2)
                    .any(|pair| is_string(&pair[0]) == is_string(&pair[1]))
                {
                    return error("has two numbers or two strings in a row");
                }
            }
            "cm" => {
                let offset = operation
                    .operands
                    .iter()
                    .skip(4)
                    .any(|value| value.as_float().is_ok_and(|value| value != 0.0));
                if offset && !matches!(next, "Do" | "BI" | "sh") {
                    return error("moves something that has its own place");
                }
            }
            "q" | "BT" | "BDC" => painted_since_open.push(false),
            "Q" | "ET" | "EMC" => {
                if painted_since_open.pop() != Some(true) {
                    return error("closes something empty");
                }
                if let Some(last) = painted_since_open.last_mut() {
                    *last = true;
                }
            }
            _ if paints(operator) => {}
            _ => {}
        }
        if paints(operator)
            && let Some(last) = painted_since_open.last_mut()
        {
            *last = true;
        }
    }
    (painted_since_open.len() != 1).then(|| "something stays open".to_string())
}

/// Reads and writes `pdf` with nothing removed and says what went wrong.
fn check_rewrite(pdf: &[u8], rewrite_forms: bool) -> Result<Vec<String>, String> {
    let written = rewrite_pages(pdf, rewrite_forms).map_err(|error| error.to_string())?;
    let mut problems = Vec::new();
    let pages = Document::load_mem(pdf).expect("load").get_pages().len() as u32;
    for page in 0..pages {
        for difference in [
            drawn_difference(pdf, &written, page),
            letter_difference(pdf, &written, page),
        ] {
            problems.extend(difference.map(|text| format!("page {page}: {text}")));
        }
    }
    let kept: Vec<Vec<u8>> = contents(pdf).into_iter().map(|(_, bytes)| bytes).collect();
    for (id, content) in contents(&written) {
        if !kept.contains(&content) {
            problems.extend(grammar_error(&content).map(|text| format!("{id:?}: {text}")));
        }
    }
    if rewrite_pages(pdf, rewrite_forms).ok().as_ref() != Some(&written) {
        problems.push("the same file is written differently".to_string());
    }
    match rewrite_pages(&written, rewrite_forms) {
        Ok(again) if again == written => {}
        Ok(_) => problems.push("writing the written file changes it".to_string()),
        Err(error) => problems.push(format!("the written file is refused: {error}")),
    }
    Ok(problems)
}

fn layout_failures<'a>(pages: impl Iterator<Item = LayoutPage<'a>>) -> Vec<String> {
    let mut failures = Vec::new();
    for page in pages {
        let pdf = page.pdf();
        for rewrite_forms in [false, true] {
            let problems = check_rewrite(&pdf, rewrite_forms).unwrap_or_else(|error| vec![error]);
            failures.extend(problems.into_iter().map(|problem| {
                format!(
                    "{:?} {:?} forms {rewrite_forms}: {problem}",
                    page.layout, page.frame
                )
            }));
        }
    }
    failures
}

fn horizontal() -> impl Iterator<Item = TextLayout> {
    TextLayout::ALL
        .into_iter()
        .filter(|layout| *layout != TextLayout::Vertical)
}

#[test]
fn every_layout_keeps_its_look_and_letters() {
    let failures = layout_failures(horizontal().map(|layout| LayoutPage::new(layout, "Ann (Lee)")));
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn every_page_frame_keeps_its_look_and_letters() {
    let layouts = [
        TextLayout::Array,
        TextLayout::GroupPerLetter,
        TextLayout::ClipPerLetter,
        TextLayout::ClippedForm,
        TextLayout::Mirrored,
        TextLayout::Turned30,
    ];
    let pages = PageFrame::ALL.into_iter().flat_map(|frame| {
        layouts.map(|layout| LayoutPage {
            frame,
            ..LayoutPage::new(layout, "Ann Lee")
        })
    });
    let failures = layout_failures(pages);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn every_kind_of_font_keeps_its_look_and_letters() {
    let program = liberation_sans();
    let fonts = [
        LayoutFont::SimpleTrueType(&program),
        LayoutFont::CidTrueType(&program),
        LayoutFont::Type3,
    ];
    let pages = fonts.into_iter().flat_map(|font| {
        TextLayout::ALL
            .into_iter()
            .filter(move |layout| {
                *layout != TextLayout::Vertical || matches!(font, LayoutFont::CidTrueType(_))
            })
            .map(move |layout| LayoutPage {
                font,
                ..LayoutPage::new(layout, "Ann Lee")
            })
    });
    let failures = layout_failures(pages);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn pdf_files(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).expect("read the fixtures folder") {
        let path = entry.expect("folder entry").path();
        if path.is_dir() {
            pdf_files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "pdf") {
            found.push(path);
        }
    }
}

/// The fixtures that cannot be written again, and why.
const REFUSED: [(&str, &str); 5] = [
    ("hostile/forms.pdf", "too much to read"),
    ("reasons/damaged.pdf", "truncated"),
    ("reasons/too_complex.pdf", "complexity limits"),
    ("reasons/unsupported.pdf", "filter chain"),
    ("review-comments/9-crash-with-20-kb.pdf", "too much to read"),
];

/// Every PDF under `tests/fixtures` keeps its look and letters, but for those
/// in [`REFUSED`].
#[test]
fn fixture_files_keep_their_look_and_letters() {
    let fixtures = repository().join("tests/fixtures");
    let mut files = Vec::new();
    pdf_files(&fixtures, &mut files);
    files.sort();
    assert!(files.len() > 40, "the fixtures are missing");
    let mut failures = Vec::new();
    for path in &files {
        let name = path.strip_prefix(&fixtures).expect("a fixture");
        let pdf = std::fs::read(path).expect("read a fixture");
        let expected = REFUSED.iter().find(|(file, _)| name.ends_with(file));
        // These claim pictures of absurd sizes, and pdfium would try to draw
        // them. Here they only have to be read within the limits.
        let hostile = path.components().any(|part| part.as_os_str() == "hostile");
        for rewrite_forms in [false, true] {
            let result = if hostile {
                rewrite_pages(&pdf, rewrite_forms)
                    .map(|_| Vec::new())
                    .map_err(|error| error.to_string())
            } else {
                check_rewrite(&pdf, rewrite_forms)
            };
            let problems = match (result, expected) {
                (Ok(problems), None) => problems,
                (Err(error), Some((_, reason))) if error.contains(reason) => Vec::new(),
                (Ok(_), Some(_)) => vec!["is no longer refused".to_string()],
                (Err(error), _) => vec![error],
            };
            failures.extend(
                problems
                    .into_iter()
                    .map(|problem| format!("{} forms {rewrite_forms}: {problem}", name.display())),
            );
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Eight levels of forms that each draw the next one ten times. The page is
/// refused, quickly and in little memory.
#[test]
fn forms_that_multiply_are_refused() {
    let path = repository().join("tests/fixtures/pdf-core/page-reading/hostile/forms.pdf");
    let pdf = std::fs::read(path).expect("read a fixture");
    let started = std::time::Instant::now();
    for rewrite_forms in [false, true] {
        let error = check_rewrite(&pdf, rewrite_forms).expect_err("the page is refused");
        assert!(error.to_string().contains("too much to read"), "{error}");
    }
    assert!(started.elapsed().as_secs() < 20);
}

/// A page of 600 by 800 points with `content`, and `add` for its resources.
fn page_with(content: &str, add: impl FnOnce(&mut Document) -> Dictionary) -> Vec<u8> {
    let mut document = Document::with_version("1.7");
    let resources = add(&mut document);
    let content = Stream::new(Dictionary::new(), content.as_bytes().to_vec());
    let content = document.add_object(content);
    let pages = document.new_object_id();
    let page = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
        "Contents" => content,
        "Resources" => resources,
    });
    let tree = dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 };
    document.set_object(pages, tree);
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    document.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).expect("save the page");
    bytes
}

fn numbers(values: &[f64]) -> Vec<Object> {
    values.iter().map(|value| Object::from(*value)).collect()
}

fn helvetica() -> Dictionary {
    dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" }
}

/// Adds a form as large as the page.
fn add_form(document: &mut Document, content: &str, extra: Dictionary) -> ObjectId {
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "BBox" => numbers(&[0.0, 0.0, 600.0, 800.0]),
    };
    dict.extend(&extra);
    document.add_object(Stream::new(dict, content.as_bytes().to_vec()))
}

/// Paths, lines, colours, pictures, shadings and forms in one place each.
fn drawing() -> Vec<u8> {
    let content = "\
        0.2 0.5 0.9 rg 50 700 80 40 re f\n\
        q 0.866 0.5 -0.5 0.866 200 700 cm 1 0 0 RG 3 w 0 0 60 30 re S Q\n\
        q 4 0 0 0.5 300 700 cm 2 w 0 0 1 RG 0 0 m 10 60 l 20 0 l s Q\n\
        q 2 w [6 3] 2 d 1 J 1 j 420 700 m 440 760 480 760 500 700 c S Q\n\
        0 0.6 0.3 rg 50 600 m 90 660 130 600 v 170 540 210 600 y h B\n\
        q 250 600 m 330 600 l 290 660 l h 270 610 40 20 re W* n\n\
        1 0.5 0 rg 240 590 100 80 re f Q\n\
        /Wide gs 400 620 m 500 620 l S\n\
        /Spot cs 0.8 scn 50 500 60 40 re f\n\
        /Spot CS 0.4 SCN 5 w 130 500 60 40 re S 1 w 0 G 0 g\n\
        q 80 0 0 40 250 500 cm BI /W 2 /H 2 /CS /RGB /BPC 8 ID \
        abcdefghijkl EI Q\n\
        q 1 0 1 rg 40 20 -20 40 400 500 cm BI /W 8 /H 2 /IM true /BPC 1 ID zz EI Q\n\
        q 100 0 0 60 50 400 cm /Picture Do Q\n\
        q 200 400 100 60 re W n 1 0 0 1 200 400 cm /Fade sh Q\n\
        q /Soft gs 0.5 0 0 0.5 330 350 cm 1 0 0 rg /Group Do Q\n\
        q /Soft gs 480 400 60 60 re f 510 430 60 60 re f Q\n\
        BT /Text 18 Tf 50 300 Td (plain) Tj 0 1 0 rg 1 0 0.3 1 150 300 Tm (slanted) Tj\n\
        2 Tr 0.5 w 1 0 0 RG 1 0 0 1 300 300 Tm (both) Tj ET\n\
        0 0 0 RG 0.0004 0 0 0.0004 50 200 cm 100000 w 0 0 m 1000000 0 l S\n";
    page_with(content, |document| {
        let sample = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 2, "Height" => 1,
                "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            },
            vec![200, 30, 30, 30, 30, 200],
        ));
        let function = |from: &[f64], to: &[f64]| {
            dictionary! {
                "FunctionType" => 2, "Domain" => numbers(&[0.0, 1.0]),
                "C0" => numbers(from), "C1" => numbers(to), "N" => 1,
            }
        };
        let spot = Object::Array(vec![
            "Separation".into(),
            "Spot".into(),
            "DeviceRGB".into(),
            function(&[1.0, 1.0, 1.0], &[0.6, 0.0, 0.4]).into(),
        ]);
        let fade = dictionary! {
            "ShadingType" => 2, "ColorSpace" => "DeviceRGB",
            "Coords" => numbers(&[0.0, 0.0, 100.0, 0.0]),
            "Function" => function(&[1.0, 1.0, 0.0], &[0.0, 0.3, 0.6]),
        };
        // It paints with the colour of the page and draws another form.
        let inner = add_form(
            document,
            "60 60 40 40 re f 0 1 0 rg 80 0 40 40 re f",
            dictionary! {},
        );
        let group = dictionary! {
            "Group" => dictionary! { "S" => "Transparency", "I" => true },
            "Matrix" => numbers(&[1.0, 0.1, 0.0, 1.0, 10.0, 0.0]),
            "Resources" => dictionary! { "XObject" => dictionary! { "Inner" => inner } },
        };
        let group = add_form(
            document,
            "0 0 60 60 re f q 0 0 1 rg 30 30 60 60 re f Q /Inner Do",
            group,
        );
        dictionary! {
            "Font" => dictionary! { "Text" => helvetica() },
            "ColorSpace" => dictionary! { "Spot" => spot },
            "Shading" => dictionary! { "Fade" => fade },
            "XObject" => dictionary! { "Picture" => sample, "Group" => group },
            "ExtGState" => dictionary! {
                "Wide" => dictionary! { "LW" => 6, "LC" => 1, "D" => vec![numbers(&[10.0]).into(), 0.into()] },
                "Soft" => dictionary! { "ca" => 0.5, "BM" => "Multiply" },
            },
        }
    })
}

#[test]
fn drawings_keep_their_look() {
    for rewrite_forms in [false, true] {
        let problems = check_rewrite(&drawing(), rewrite_forms).expect("rewrite the drawing");
        assert!(
            problems.is_empty(),
            "{rewrite_forms}: {}",
            problems.join("\n")
        );
    }
}

/// How the source came to a place does not show in what is written.
#[test]
fn the_same_letters_in_the_same_places_are_written_alike() {
    let written = |layout| {
        let pdf = LayoutPage::new(layout, "Ann Lee").pdf();
        let written = rewrite_pages(&pdf, true).expect("rewrite the page");
        contents(&written).remove(0).1
    };
    let expected = written(TextLayout::OneString);
    for layout in [
        TextLayout::MovePerLetter,
        TextLayout::MatrixPerLetter,
        TextLayout::NextLinePerLetter,
        TextLayout::QuotePerLetter,
        TextLayout::DoubleQuotePerLetter,
        TextLayout::BlockPerLetter,
        TextLayout::GroupPerLetter,
        TextLayout::ShiftInsideWord,
        TextLayout::MarkedPerLetter,
    ] {
        assert_eq!(
            String::from_utf8_lossy(&written(layout)),
            String::from_utf8_lossy(&expected),
            "{layout:?}"
        );
    }
}

/// Readers join the letters of a word only when nothing but its letters is
/// written between them.
#[test]
fn replacement_texts_stand_inside_the_clip_of_their_line() {
    let resources = |document: &mut Document| {
        let layer = document.add_object(dictionary! { "Type" => "OCG", "Name" => "x" });
        dictionary! {
            "Font" => dictionary! { "F" => helvetica() },
            "Properties" => dictionary! { "L" => layer },
            "ExtGState" => dictionary! { "G" => dictionary! { "ca" => 0.5, "CA" => 0.5 } },
        }
    };
    let written = |content: &str| {
        let pdf = page_with(content, resources);
        assert_eq!(check_rewrite(&pdf, true), Ok(Vec::new()), "{content}");
        let written = rewrite_pages(&pdf, true).expect("rewrite the page");
        String::from_utf8(contents(&written).remove(0).1).expect("plain text")
    };
    let letters = "BT /F 12 Tf 100 600 Td /Span <</ActualText (a)>> BDC (x) Tj EMC \
                   /Span <</ActualText (b)>> BDC (y) Tj EMC ET";
    let count = |text: &str, part: &str| text.lines().filter(|line| line.ends_with(part)).count();
    let one_clip = written(&format!("q 90 590 100 30 re W n /G gs {letters} Q"));
    assert_eq!(count(&one_clip, "W"), 1, "{one_clip}");
    assert_eq!(count(&one_clip, "gs"), 1, "{one_clip}");
    assert_eq!(count(&one_clip, "BDC"), 2, "{one_clip}");
    // A layer still holds what it held.
    let layer = written(&format!(
        "/OC /L BDC q 90 590 100 30 re W n {letters} Q EMC"
    ));
    assert!(layer.starts_with("/OC"), "{layer}");
    assert_eq!(count(&layer, "W"), 1, "{layer}");

    // A text that stands for things in several clips is written once.
    let two_clips = written(
        "/Span <</ActualText (ab)>> BDC q 90 590 20 30 re W n BT /F 12 Tf 100 600 Td (x) Tj ET Q \
         q 110 590 20 30 re W n BT /F 12 Tf 115 600 Td (y) Tj ET Q EMC",
    );
    assert_eq!(count(&two_clips, "BDC"), 1, "{two_clips}");
    assert_eq!(count(&two_clips, "W"), 2, "{two_clips}");
}

/// WebAssembly has a stack of one megabyte, and callers need some of it.
#[test]
fn deep_forms_fit_on_a_small_stack() {
    let pdf = page_with("/Next Do", |document| {
        let mut next = add_form(document, "0 0 9 9 re f", dictionary! {});
        for _ in 0..70 {
            let resources = dictionary! { "XObject" => dictionary! { "Next" => next } };
            next = add_form(
                document,
                "/Next Do",
                dictionary! { "Resources" => resources },
            );
        }
        dictionary! { "XObject" => dictionary! { "Next" => next } }
    });
    let run = move || {
        // Too deep to be read, and nothing depends on the page: they stay.
        assert_eq!(check_rewrite(&pdf, false), Ok(Vec::new()));
        rewrite_pages(&pdf, true).map(|_| ())
    };
    let thread = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(run);
    let result = thread.expect("start a thread").join().expect("no overflow");
    assert!(result.is_ok(), "{result:?}");
}

/// A few operators that ask for a lot are refused and do not fill the memory.
#[test]
fn pages_that_grow_are_refused() {
    let refusal = |pdf: &[u8]| rewrite_pages(pdf, true).expect_err("refused").to_string();

    // Every change of layer closes and opens a large clip.
    let mut content = String::from("0 0 m ");
    for index in 0..20_000 {
        content.push_str(&format!("{} {} l ", index % 600, index % 797));
    }
    content.push_str("W n ");
    content.push_str(&"/OC /A BDC 0 0 9 9 re f EMC /OC /B BDC 0 0 9 9 re f EMC ".repeat(2_000));
    let layers = page_with(&content, |document| {
        let mut layer = || document.add_object(dictionary! { "Type" => "OCG", "Name" => "x" });
        dictionary! { "Properties" => dictionary! { "A" => layer(), "B" => layer() } }
    });
    assert!(refusal(&layers).contains("too large to write"));

    // One long replacement text that many letters name.
    let content = format!("BT /F 9 Tf {}ET", "/Span /P BDC (a) Tj EMC ".repeat(20_000));
    let marks = page_with(&content, |document| {
        let text = document.add_object(dictionary! {
            "ActualText" => Object::string_literal(vec![b'a'; 1_000_000]),
        });
        dictionary! {
            "Font" => dictionary! { "F" => helvetica() },
            "Properties" => dictionary! { "P" => text },
        }
    });
    assert!(refusal(&marks).contains("too much to read"));

    // A drawn letter of 130 MB in 130 KB.
    let bomb = page_with("BT /F 9 Tf (a) Tj ET", |document| {
        let spaces = pdf_core::testkit::flate_stream(dictionary! {}, &vec![b' '; 135_000_000]);
        let letter = document.add_object(spaces);
        let font = dictionary! {
            "Type" => "Font", "Subtype" => "Type3",
            "FontBBox" => numbers(&[0.0, 0.0, 9.0, 9.0]),
            "FontMatrix" => numbers(&[0.1, 0.0, 0.0, 0.1, 0.0, 0.0]),
            "CharProcs" => dictionary! { "a" => letter },
            "Encoding" => dictionary! { "Differences" => vec![97.into(), "a".into()] },
            "FirstChar" => 97, "LastChar" => 97, "Widths" => numbers(&[9.0]),
        };
        dictionary! { "Font" => dictionary! { "F" => font } }
    });
    assert!(refusal(&bomb).contains("too much to read"));
}
