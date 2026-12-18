//! DK-23: page-number and Bates stamps on rotated pages and in non-Latin text.

use std::path::PathBuf;

use lopdf::content::Content;
use lopdf::{Document, Object, StringFormat};
use pdf_core::embed_font::register_font;
use pdf_core::meta;
use pdf_core::testkit::sample_pdf;
use pdf_core::watermark::{StampPosition, stamp_bates, stamp_page_numbers};
use serial_test::serial;

const LETTER: (f64, f64) = (612.0, 792.0);

fn rotated_pdf(rotate: i64) -> Vec<u8> {
    let src = sample_pdf(&["rotated page body"]);
    let mut doc = Document::load_mem(&src).expect("load sample");
    let page_id = doc.get_pages()[&1];
    doc.get_dictionary_mut(page_id)
        .expect("page")
        .set("Rotate", rotate);
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save");
    out
}

fn number(object: &Object) -> f64 {
    match object {
        Object::Integer(value) => *value as f64,
        Object::Real(value) => f64::from(*value),
        other => panic!("expected a number, got {other:?}"),
    }
}

/// Operations of the stamp: everything after the last `q` that opens it.
fn stamp_operations(bytes: &[u8]) -> Vec<lopdf::content::Operation> {
    let doc = Document::load_mem(bytes).expect("load stamped");
    let page_id = doc.get_pages()[&1];
    let content =
        Content::decode(&doc.get_page_content(page_id).expect("content")).expect("decode");
    let start = content
        .operations
        .iter()
        .rposition(|op| op.operator == "BT")
        .expect("stamp text object");
    content.operations[start..].to_vec()
}

fn text_matrix(bytes: &[u8]) -> [f64; 6] {
    let ops = stamp_operations(bytes);
    let tm = ops.iter().find(|op| op.operator == "Tm").expect("stamp Tm");
    let values: Vec<f64> = tm.operands.iter().map(number).collect();
    [
        values[0], values[1], values[2], values[3], values[4], values[5],
    ]
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < 1e-6
}

#[test]
fn stamp_upright_on_rotated_pages() {
    let (w, h) = LETTER;
    for rotate in [90_i64, 270] {
        let out = stamp_page_numbers(
            &rotated_pdf(rotate),
            "{page}",
            StampPosition::BottomRight,
            12.0,
            1,
        )
        .expect("stamp rotated page");
        let [a, b, c, d, e, f] = text_matrix(&out);
        // The displayed page is the stored page turned clockwise by /Rotate,
        // so upright text runs along the stored page's y axis.
        let (expected_u, expected_v) = match rotate {
            90 => ((0.0, 1.0), (-1.0, 0.0)),
            _ => ((0.0, -1.0), (1.0, 0.0)),
        };
        assert!(
            close(a, expected_u.0) && close(b, expected_u.1),
            "{rotate}: baseline direction ({a}, {b})"
        );
        assert!(
            close(c, expected_v.0) && close(d, expected_v.1),
            "{rotate}: up direction ({c}, {d})"
        );
        // Map the stamp origin back to displayed coordinates (displayed page is
        // h wide and w tall).
        let (u, v) = match rotate {
            90 => (f, w - e),
            _ => (h - f, e),
        };
        assert!(
            u > h / 2.0 && u < h,
            "{rotate}: stamp must sit at the displayed right, u = {u}"
        );
        assert!(
            close(v, 36.0),
            "{rotate}: stamp must sit 36pt above the displayed bottom, v = {v}"
        );
    }
}

#[test]
fn stamp_on_unrotated_page_keeps_the_existing_layout() {
    let out = stamp_page_numbers(
        &rotated_pdf(0),
        "{page}",
        StampPosition::BottomLeft,
        10.0,
        1,
    )
    .expect("stamp");
    assert_eq!(text_matrix(&out), [1.0, 0.0, 0.0, 1.0, 36.0, 36.0]);
}

#[test]
fn stamp_bates_pads_and_refuses_placeholders_in_prefix() {
    let src = sample_pdf(&["one", "two"]);
    let out =
        stamp_bates(&src, "DK-", "-X", 6, 41, StampPosition::BottomRight, 9.0).expect("bates");
    let doc = Document::load_mem(&out).expect("load");
    let second = doc.get_page_content(doc.get_pages()[&2]).expect("content");
    assert!(String::from_utf8_lossy(&second).contains("(DK-000042-X) Tj"));
    for (prefix, suffix) in [("{total}", ""), ("", "{page}")] {
        let error = stamp_bates(&src, prefix, suffix, 6, 1, StampPosition::BottomRight, 9.0)
            .expect_err("placeholders are not allowed in prefix or suffix");
        assert_eq!(error.stable_code(), "invalid_input");
    }
    let error = stamp_bates(&src, "DK-", "", 0, 1, StampPosition::BottomRight, 9.0)
        .expect_err("digits must be 1 to 16");
    assert_eq!(error.stable_code(), "invalid_input");
}

#[test]
fn stamp_refuses_control_characters_and_protected_files() {
    let src = sample_pdf(&["one"]);
    let error = stamp_page_numbers(&src, "page\u{7}{page}", StampPosition::BottomRight, 9.0, 1)
        .expect_err("control characters are refused");
    assert_eq!(error.stable_code(), "invalid_input");

    let protected = meta::encrypt(&src, "user-secret", "owner-secret").expect("encrypt");
    let owner_only = meta::encrypt(&src, "", "owner-secret").expect("encrypt owner only");
    for bytes in [protected, owner_only] {
        let error = stamp_page_numbers(&bytes, "{page}", StampPosition::BottomRight, 9.0, 1)
            .expect_err("protected input is refused");
        assert_eq!(error.stable_code(), "password_protected");
        let error = stamp_bates(&bytes, "DK-", "", 6, 1, StampPosition::BottomRight, 9.0)
            .expect_err("protected input is refused");
        assert_eq!(error.stable_code(), "password_protected");
    }
}

fn packaged_font(file: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../packages/doc-yantra-fonts/fonts")
        .join(file);
    std::fs::read(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

#[test]
#[serial]
fn stamp_non_latin() {
    register_font(&packaged_font("NotoSansDevanagari-Variable.ttf")).expect("register Devanagari");
    register_font(&packaged_font("NotoSansCJKsc-Regular.otf")).expect("register CJK");
    let src = sample_pdf(&["one", "two"]);
    for template in ["पृष्ठ {page}", "第 {page} 页"] {
        let out = stamp_page_numbers(&src, template, StampPosition::BottomCenter, 12.0, 1)
            .unwrap_or_else(|err| panic!("stamp {template}: {err}"));
        let doc = Document::load_mem(&out).expect("load");
        let page_id = doc.get_pages()[&2];
        let fonts = doc.get_page_fonts(page_id).expect("page fonts");
        assert!(
            fonts
                .values()
                .any(|font| font.get(b"Subtype").and_then(Object::as_name).ok()
                    == Some(b"Type0".as_slice())),
            "{template}: the stamp must embed a registered font"
        );
        let ops = stamp_operations(&out);
        let shown: Vec<&Object> = ops
            .iter()
            .filter(|op| op.operator == "Tj")
            .flat_map(|op| op.operands.iter())
            .collect();
        assert!(!shown.is_empty(), "{template}: the stamp shows glyphs");
        for operand in shown {
            assert!(
                matches!(operand, Object::String(_, StringFormat::Hexadecimal)),
                "{template}: glyphs are drawn as glyph ids, not WinAnsi text"
            );
            if let Object::String(bytes, _) = operand {
                assert_ne!(bytes.as_slice(), b"?", "{template}: never a question mark");
            }
        }
        let raw =
            String::from_utf8_lossy(&doc.get_page_content(page_id).expect("content")).into_owned();
        assert!(
            raw.contains("/ActualText"),
            "{template}: the label stays searchable"
        );
    }

    let error = stamp_page_numbers(
        &src,
        "\u{13000} {page}",
        StampPosition::BottomRight,
        12.0,
        1,
    )
    .expect_err("a character no font covers");
    assert_eq!(error.stable_code(), "missing_glyph");
}
