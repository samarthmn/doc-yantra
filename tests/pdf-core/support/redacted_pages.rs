//! Small pages to redact, and what is left on them.

#![allow(dead_code)]

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Stream, dictionary};
use pdf_core::page_find::PhraseQuery;
use pdf_core::page_text::{PageTextOptions, page_text};
use pdf_core::redact_pure::redact_pure;
use pdf_core::redact_types::{RedactArea, RedactOutput};
use pdf_core::testkit::page_letters;

pub const WIDTH: f64 = 600.0;
pub const HEIGHT: f64 = 800.0;

// ---------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------

/// A page of 600 by 800 points with `content` and what `add` puts into it.
pub fn page_with(content: &str, add: impl FnOnce(&mut Document, &mut Dictionary)) -> Vec<u8> {
    let mut document = Document::with_version("1.7");
    let content = Stream::new(Dictionary::new(), content.as_bytes().to_vec());
    let content = document.add_object(content);
    let pages = document.new_object_id();
    let mut page = dictionary! {
        "Type" => "Page",
        "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
        "Contents" => content,
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => helvetica() } },
    };
    add(&mut document, &mut page);
    let page = document.add_object(page);
    let tree = dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 };
    document.set_object(pages, tree);
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    document.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).expect("save the page");
    bytes
}

pub fn page(content: &str) -> Vec<u8> {
    page_with(content, |_, _| {})
}

pub fn helvetica() -> Dictionary {
    dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    }
}

/// The area for a box given by left, bottom, right and top.
pub fn area(left: f64, bottom: f64, right: f64, top: f64) -> RedactArea {
    RedactArea {
        page_index: 0,
        left: left / WIDTH * 100.0,
        top: (HEIGHT - top) / HEIGHT * 100.0,
        width: (right - left) / WIDTH * 100.0,
        height: (top - bottom) / HEIGHT * 100.0,
    }
}

/// The areas that page text gives for `phrase`.
pub fn strips(pdf: &[u8], phrase: &str) -> Vec<RedactArea> {
    let options = PageTextOptions {
        pages: Some(vec![0]),
        phrases: vec![PhraseQuery {
            page_index: 0,
            text: phrase.to_string(),
        }],
        ..PageTextOptions::default()
    };
    let text = page_text(pdf, &options).expect("read the page text");
    let areas: Vec<RedactArea> = text.phrases[0]
        .places
        .iter()
        .flat_map(|place| &place.lines)
        .map(|line| RedactArea {
            page_index: 0,
            left: line.redact_area.left,
            top: line.redact_area.top,
            width: line.redact_area.width,
            height: line.redact_area.height,
        })
        .collect();
    assert!(!areas.is_empty(), "{phrase:?} is not found");
    areas
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

pub fn redact(pdf: &[u8], areas: &[RedactArea]) -> RedactOutput {
    redact_pure(pdf, areas).expect("redact the page")
}

pub fn codes(output: &RedactOutput) -> Vec<&'static str> {
    let codes = output.warnings.iter().map(|warning| warning.code.as_str());
    codes.collect()
}

pub fn operations(pdf: &[u8]) -> Vec<Operation> {
    let document = Document::load_mem(pdf).expect("load the result");
    let page = document.get_pages()[&1];
    let content = document.get_page_content(page).expect("page content");
    Content::decode_strict(&content)
        .expect("decode the content")
        .operations
}

/// The corners of the black shapes that close the page.
pub fn bars(pdf: &[u8]) -> Vec<Vec<(f64, f64)>> {
    let operations = operations(pdf);
    let start = operations
        .iter()
        .rposition(|operation| operation.operator == "rg")
        .expect("the black group");
    let mut bars = Vec::new();
    let mut corners = Vec::new();
    for operation in &operations[start + 1..] {
        let values: Vec<f64> = operation
            .operands
            .iter()
            .map(|value| f64::from(value.as_float().expect("a number")))
            .collect();
        match operation.operator.as_str() {
            "re" => {
                let [x, y, width, height] = values[..] else {
                    panic!("re takes four numbers");
                };
                corners = vec![
                    (x, y),
                    (x + width, y),
                    (x + width, y + height),
                    (x, y + height),
                ];
            }
            "m" => corners = vec![(values[0], values[1])],
            "l" => corners.push((values[0], values[1])),
            "f" => bars.push(std::mem::take(&mut corners)),
            _ => {}
        }
    }
    bars
}

/// The only bar, as left, bottom, right and top.
pub fn single_bar(pdf: &[u8]) -> [f64; 4] {
    let bars = bars(pdf);
    assert_eq!(bars.len(), 1, "one bar: {bars:?}");
    let pick = |value: fn(&(f64, f64)) -> f64, better: fn(f64, f64) -> f64| {
        bars[0].iter().map(value).reduce(better).expect("corners")
    };
    [
        pick(|p| p.0, f64::min),
        pick(|p| p.1, f64::min),
        pick(|p| p.0, f64::max),
        pick(|p| p.1, f64::max),
    ]
}

#[track_caller]
pub fn assert_near(actual: [f64; 4], expected: [f64; 4]) {
    let near = actual
        .iter()
        .zip(expected)
        .all(|(a, b)| (a - b).abs() < 0.02);
    assert!(near, "{actual:?} is not {expected:?}");
}

/// All text left on the page, hidden letters included, in drawing order.
pub fn letters(pdf: &[u8]) -> String {
    page_letters(pdf, 0)
        .expect("read the letters")
        .into_iter()
        .filter_map(|letter| letter.text)
        .collect()
}
