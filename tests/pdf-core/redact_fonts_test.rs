//! Fonts that are written again after content was dropped: they hold the kept
//! letters only, do not depend on the dropped ones, and the kept text looks,
//! copies and searches as before.

#![cfg(feature = "pdfium")]

use std::collections::{BTreeMap, BTreeSet};

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use pdf_core::assembly::{merge, split};
use pdf_core::extract::{extract_text_pages, search};
use pdf_core::page_text::page_text;
use pdf_core::raster::{RenderOptions, render_page};
use pdf_core::redact_pure::redact_pure;
use pdf_core::redact_types::RedactArea;
use pdf_core::testkit::fonts::rebuild_fonts_after;
use pdf_core::testkit::layouts::{LayoutFont, LayoutPage, TextLayout};
use pdf_core::testkit::page_letters;
use ttf_parser::{Face, GlyphId, cff};

// ---------------------------------------------------------------------------
// Files and edits
// ---------------------------------------------------------------------------

fn repository_file(path: &str) -> Vec<u8> {
    let path = format!("{}/../{path}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn fixture(name: &str) -> Vec<u8> {
    repository_file(&format!("tests/fixtures/pdf-core/kept-fonts/{name}.pdf"))
}

fn load(pdf: &[u8]) -> Document {
    Document::load_mem(pdf).expect("load a PDF")
}

fn saved(document: &mut Document) -> Vec<u8> {
    let mut pdf = Vec::new();
    document.save_to(&mut pdf).expect("save a PDF");
    pdf
}

fn page_id(document: &Document, page: u32) -> ObjectId {
    document.get_pages()[&(page + 1)]
}

fn operations(document: &Document, page: u32) -> Vec<Operation> {
    let content = document
        .get_page_content(page_id(document, page))
        .expect("page content");
    Content::decode(&content)
        .expect("decode page content")
        .operations
}

fn is_show(operation: &Operation) -> bool {
    matches!(operation.operator.as_str(), "Tj" | "TJ" | "'")
}

/// Drops every show of `page` whose number `dropped` wants gone, and returns
/// how many shows the page had.
fn drop_shows(document: &mut Document, page: u32, dropped: impl Fn(usize) -> bool) -> usize {
    let mut shows = 0;
    let mut operations = operations(document, page);
    operations.retain_mut(|operation| {
        if !is_show(operation) {
            return true;
        }
        shows += 1;
        if dropped(shows - 1) && operation.operator == "'" {
            // It also starts the next line.
            *operation = Operation::new("T*", Vec::new());
            return true;
        }
        !dropped(shows - 1)
    });
    let content = Content { operations }.encode().expect("encode");
    let id = page_id(document, page);
    document.change_page_content(id, content).expect("set");
    shows
}

/// Drops the pairs of operators on a page that have no text between them.
fn drop_empty_pairs(document: &mut Document, page: u32) {
    // Pairs of one kind can start inside one of another kind and end after it.
    let kind = |operation: &Operation| match operation.operator.as_str() {
        "BT" => Some((0, 1)),
        "ET" => Some((0, -1)),
        "BMC" | "BDC" => Some((1, 1)),
        "EMC" => Some((1, -1)),
        "q" => Some((2, 1)),
        "Q" => Some((2, -1)),
        _ => None,
    };
    let mut kept: Vec<Operation> = Vec::new();
    let mut open: [Vec<usize>; 3] = Default::default();
    for operation in operations(document, page) {
        match kind(&operation) {
            Some((kind, 1)) => open[kind].push(kept.len()),
            Some((kind_of_pair, _)) => {
                let start = open[kind_of_pair].pop().expect("a pair");
                let inside = &kept[start + 1..];
                let mut depths = [0; 3];
                for (kind, step) in inside.iter().filter_map(kind) {
                    depths[kind] += step;
                }
                if depths == [0; 3] && !inside.iter().any(is_show) {
                    kept.truncate(start);
                    continue;
                }
            }
            None => {}
        }
        kept.push(operation);
    }
    let content = Content { operations: kept }.encode().expect("encode");
    let id = page_id(document, page);
    document.change_page_content(id, content).expect("set");
}

/// What a file says about when and how it was made.
fn drop_metadata(document: &mut Document) {
    document.trailer.remove(b"Info");
    let catalog = document.catalog_mut().expect("catalog");
    catalog.remove(b"Metadata");
}

// ---------------------------------------------------------------------------
// Made-up documents
// ---------------------------------------------------------------------------

/// Pages with the given content that share one resource dictionary.
fn made_pdf(
    contents: &[impl AsRef<[u8]>],
    resources: impl FnOnce(&mut Document) -> Dictionary,
) -> Vec<u8> {
    let mut document = Document::with_version("1.7");
    let resources = resources(&mut document);
    let resources = document.add_object(resources);
    let parent = document.new_object_id();
    let kids: Vec<Object> = contents
        .iter()
        .map(|content| {
            let content =
                document.add_object(Stream::new(Dictionary::new(), content.as_ref().to_vec()));
            let page = dictionary! {
                "Type" => "Page",
                "Parent" => parent,
                "MediaBox" => vec![0.into(), 0.into(), 400.into(), 200.into()],
                "Resources" => resources,
                "Contents" => content,
            };
            document.add_object(page).into()
        })
        .collect();
    let count = kids.len() as i64;
    let pages = dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count };
    document.objects.insert(parent, pages.into());
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => parent });
    document.trailer.set("Root", catalog);
    saved(&mut document)
}

fn one_font(font: ObjectId) -> Dictionary {
    dictionary! { "Font" => dictionary! { "F1" => font } }
}

fn liberation_sans() -> Vec<u8> {
    repository_file("packages/doc-yantra-fonts/fonts/LiberationSans-Regular.ttf")
}

fn letter_width(face: &Face<'_>, character: char) -> i64 {
    let glyph = face.glyph_index(character).unwrap_or(GlyphId(0));
    i64::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * 1000 / i64::from(face.units_per_em())
}

/// A descriptor with a TrueType program.
fn descriptor(document: &mut Document, program: Vec<u8>, flags: i64) -> ObjectId {
    let program = document.add_object(Stream::new(Dictionary::new(), program));
    document.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "Made+Up",
        "Flags" => flags,
        "FontBBox" => vec![(-500).into(), (-300).into(), 1300.into(), 1000.into()],
        "ItalicAngle" => 0,
        "Ascent" => 905,
        "Descent" => -212,
        "CapHeight" => 700,
        "StemV" => 80,
        "FontFile2" => program,
    })
}

/// Liberation Sans as a simple font with the codes of Windows.
fn windows_font(document: &mut Document) -> Dictionary {
    let program = liberation_sans();
    let face = Face::parse(&program, 0).expect("parse the font");
    let widths: Vec<Object> = (32u8..127)
        .map(|code| letter_width(&face, char::from(code)).into())
        .collect();
    dictionary! {
        "Type" => "Font",
        "Subtype" => "TrueType",
        "BaseFont" => "MadeUp",
        "Encoding" => "WinAnsiEncoding",
        "FirstChar" => 32,
        "LastChar" => 126,
        "Widths" => widths,
        "FontDescriptor" => descriptor(document, program.clone(), 32),
    }
}

fn helvetica(document: &mut Document) -> ObjectId {
    document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    })
}

fn stream(document: &mut Document, dict: Dictionary, content: &str) -> ObjectId {
    document.add_object(Stream::new(dict, content.as_bytes().to_vec()))
}

/// A Type 3 font with the boxes `letters` as A, B, C and so on.
fn box_font(document: &mut Document, letters: &[(i64, i64)]) -> Dictionary {
    let mut glyphs = Dictionary::new();
    let mut names: Vec<Object> = vec![65.into()];
    let mut widths: Vec<Object> = Vec::new();
    for (letter, (width, height)) in ('A'..).zip(letters) {
        let content = format!("{width} 0 0 0 {width} {height} d1 0 0 {width} {height} re f");
        glyphs.set(
            letter.to_string(),
            stream(document, Dictionary::new(), &content),
        );
        names.push(Object::Name(letter.to_string().into_bytes()));
        widths.push((width + 50).into());
    }
    dictionary! {
        "Type" => "Font",
        "Subtype" => "Type3",
        "FontBBox" => vec![0.into(), 0.into(), 2000.into(), 2000.into()],
        "FontMatrix" => vec![0.001.into(), 0.into(), 0.into(), 0.001.into(), 0.into(), 0.into()],
        "CharProcs" => glyphs,
        "Encoding" => dictionary! { "Type" => "Encoding", "Differences" => names },
        "FirstChar" => 65,
        "LastChar" => 64 + letters.len() as i64,
        "Widths" => widths,
        "Resources" => Dictionary::new(),
    }
}

// ---------------------------------------------------------------------------
// Looking at the result
// ---------------------------------------------------------------------------

fn follow<'a>(document: &'a Document, object: &'a Object) -> &'a Object {
    document.dereference(object).expect("an object").1
}

fn dict<'a>(document: &'a Document, holder: &'a Dictionary, key: &str) -> &'a Dictionary {
    let object = holder
        .get(key.as_bytes())
        .unwrap_or_else(|_| panic!("no /{key}"));
    match follow(document, object) {
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &stream.dict,
        other => panic!("/{key} is {other:?}"),
    }
}

fn array<'a>(document: &'a Document, holder: &'a Dictionary, key: &str) -> &'a Vec<Object> {
    follow(document, holder.get(key.as_bytes()).expect("a key"))
        .as_array()
        .expect("an array")
}

fn data(document: &Document, holder: &Dictionary, key: &str) -> Vec<u8> {
    let stream = follow(document, holder.get(key.as_bytes()).expect("a key"));
    let stream = stream.as_stream().expect("a stream");
    stream
        .decompressed_content()
        .unwrap_or_else(|_| stream.content.clone())
}

fn fonts(document: &Document, page: u32) -> &Dictionary {
    let page = document
        .get_dictionary(page_id(document, page))
        .expect("page");
    dict(document, dict(document, page, "Resources"), "Font")
}

fn font<'a>(document: &'a Document, page: u32, name: &str) -> &'a Dictionary {
    dict(document, fonts(document, page), name)
}

/// Every string of a page with the name of its font.
fn strings(document: &Document, page: u32) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    let mut font = String::new();
    for operation in operations(document, page) {
        if operation.operator == "Tf" {
            let name = operation.operands[0].as_name().expect("a font name");
            font = String::from_utf8_lossy(name).into_owned();
        }
        if !is_show(&operation) {
            continue;
        }
        for operand in &operation.operands {
            let items = match operand {
                Object::Array(items) => items.as_slice(),
                other => std::slice::from_ref(other),
            };
            for item in items {
                if let Object::String(bytes, _) = item {
                    found.push((font.clone(), bytes.clone()));
                }
            }
        }
    }
    found
}

/// The entries of a code-to-text table.
fn text_table(table: &[u8]) -> BTreeMap<u32, String> {
    let table = String::from_utf8_lossy(table);
    let mut found = BTreeMap::new();
    let mut listed = false;
    for line in table.lines() {
        listed = (listed || line.ends_with(" beginbfchar")) && line != "endbfchar";
        let parts: Vec<&str> = line
            .split(['<', '>', ' '])
            .filter(|part| !part.is_empty())
            .collect();
        if let [code, text] = parts[..]
            && listed
            && line.starts_with('<')
            && let Ok(code) = u32::from_str_radix(code, 16)
        {
            let units: Vec<u16> = (0..text.len() / 4)
                .filter_map(|index| u16::from_str_radix(&text[index * 4..index * 4 + 4], 16).ok())
                .collect();
            found.insert(code, String::from_utf16_lossy(&units));
        }
    }
    found
}

fn drawn(pdf: &[u8], page: u32) -> Vec<u8> {
    let options = RenderOptions {
        scale: 2.0,
        ..RenderOptions::default()
    };
    render_page(pdf, page, &options).expect("draw a page")
}

/// Text without control characters: a viewer makes one up for a code that has
/// no text.
fn copied(pdf: &[u8]) -> Vec<String> {
    let pages = extract_text_pages(pdf).expect("copy the text");
    let is_text = |character: &char| !character.is_control() && !character.is_whitespace();
    pages
        .iter()
        .map(|page| page.chars().filter(is_text).collect())
        .collect()
}

/// Whether every dot of a picture has one like it in the other picture, at most
/// one dot away.
fn looks_alike(first: &[u8], second: &[u8]) -> bool {
    let [first, second] = [first, second].map(|png| {
        let picture = image::load_from_memory(png).expect("read a picture");
        picture.to_luma8()
    });
    are_alike(&first, &second)
}

fn are_alike(first: &image::GrayImage, second: &image::GrayImage) -> bool {
    let has_like = |of: &image::GrayImage, others: &image::GrayImage| {
        of.enumerate_pixels().all(|(x, y, dot)| {
            (y.saturating_sub(1)..=y + 1).any(|y| {
                (x.saturating_sub(1)..=x + 1).any(|x| {
                    let other = others.get_pixel_checked(x, y);
                    other.is_some_and(|other| other[0].abs_diff(dot[0]) < 80)
                })
            })
        })
    };
    first.dimensions() == second.dimensions() && has_like(first, second) && has_like(second, first)
}

/// Drops content once with the fonts written again and once without, checks
/// that every page looks and copies the same, and returns the new file.
fn rebuilt(pdf: &[u8], edit: impl Fn(&mut Document)) -> Vec<u8> {
    rebuilt_and_compared(pdf, edit, |plain, new| plain == new)
}

fn rebuilt_and_compared(
    pdf: &[u8],
    edit: impl Fn(&mut Document),
    is_same: impl Fn(&[u8], &[u8]) -> bool,
) -> Vec<u8> {
    let new = rebuild_fonts_after(pdf, &edit).expect("write the fonts again");
    let mut plain = load(pdf);
    edit(&mut plain);
    let plain = saved(&mut plain);
    assert_eq!(copied(&plain), copied(&new), "the copied text");
    for page in 0..load(&new).get_pages().len() as u32 {
        assert!(
            is_same(&drawn(&plain, page), &drawn(&new, page)),
            "page {page} looks different"
        );
    }
    new
}

fn refusal(pdf: &[u8], edit: impl FnOnce(&mut Document)) -> String {
    match rebuild_fonts_after(pdf, edit) {
        Ok(_) => panic!("the font was not refused"),
        Err(error) => {
            assert_eq!(
                error.machine_detail(),
                Some("font_not_reducible"),
                "{error}"
            );
            error.to_string()
        }
    }
}

// ---------------------------------------------------------------------------
// Files from Chromium, LibreOffice, Ghostscript and the Office engine
// ---------------------------------------------------------------------------

const KINDS: [&str; 8] = [
    "chrome",
    "chrome-scripts",
    "libreoffice",
    "ghostscript",
    "libreoffice-type1",
    "ghostscript-cff",
    "ghostscript-cid",
    "office-cff",
];

/// Shows of the first page that differ between the files of one kind.
fn drop_differing_lines(document: &mut Document) {
    drop_metadata(document);
    drop_shows(document, 0, |show| show == 1 || show == 2);
}

#[test]
fn fonts_do_not_depend_on_dropped_letters() {
    for kind in KINDS {
        let [a, b, c] = ["a", "b", "c"].map(|which| {
            let pdf = fixture(&format!("{kind}-{which}"));
            rebuild_fonts_after(&pdf, drop_differing_lines).expect("write the fonts again")
        });
        assert!(a == b, "{kind}: the files differ");
        assert!(a == c, "{kind}: the third file differs");
        let text = &copied(&a)[0];
        assert!(text.contains("asitis.Totalduesoon"), "{kind}: {text}");
    }
}

/// The pages of a file, taken apart and put together again. Every page then
/// has a copy of its fonts.
fn put_together_again(pdf: &[u8]) -> Vec<u8> {
    let pages = split(pdf).expect("take the pages apart");
    let pages: Vec<&[u8]> = pages.iter().map(Vec::as_slice).collect();
    merge(&pages).expect("put the pages together")
}

#[test]
fn a_copy_of_a_changed_font_is_written_again_too() {
    for kind in KINDS {
        let [a, b, c] = ["a", "b", "c"].map(|which| {
            let pdf = put_together_again(&fixture(&format!("{kind}-{which}")));
            rebuild_fonts_after(&pdf, drop_differing_lines).expect("write the fonts again")
        });
        assert!(a == b, "{kind}: the files differ");
        assert!(a == c, "{kind}: the third file differs");
    }
    let pdf = put_together_again(&fixture("libreoffice-a"));
    let document = load(&rebuilt(&pdf, drop_differing_lines));
    for (name, codes) in drawn_codes(&document) {
        let count = codes.len() as u32;
        assert_eq!(codes, (1..=count).collect::<Vec<_>>(), "{name}");
    }
}

/// The code-to-text tables and programs of the fonts of the first page.
fn font_parts(pdf: &[u8]) -> Vec<(BTreeMap<u32, String>, Vec<u8>)> {
    let document = load(pdf);
    let mut parts: Vec<_> = fonts(&document, 0)
        .iter()
        .map(|(_, font)| {
            let font = follow(&document, font).as_dict().expect("a font");
            let descriptor = dict(&document, font, "FontDescriptor");
            (
                text_table(&data(&document, font, "ToUnicode")),
                data(&document, descriptor, "FontFile2"),
            )
        })
        .collect();
    parts.sort();
    parts
}

#[test]
fn texts_of_syllables_come_from_kept_text() {
    let kept = "राम और मेराकाका कमरे में काम कर के आएราม น้ำที่นี่ มาก นก";
    for kind in ["libreoffice-scripts", "ghostscript-scripts"] {
        let [a, b, c] = ["a", "b", "c"].map(|which| {
            let pdf = fixture(&format!("{kind}-{which}"));
            let lines = line_numbers(&load(&pdf));
            let edit = |document: &mut Document| {
                drop_metadata(document);
                drop_shows(document, 0, |show| matches!(lines[show], 1 | 2));
                drop_empty_pairs(document, 0);
            };
            let new = rebuilt_and_compared(&pdf, edit, looks_alike);
            // Any other line can go as well.
            for line in 0..5 {
                let edit = |document: &mut Document| {
                    drop_shows(document, 0, |show| lines[show] == line);
                };
                rebuilt_and_compared(&pdf, edit, looks_alike);
            }
            // Without the texts of the syllables nothing tells what is right.
            if kind == "libreoffice-scripts" && which == "a" {
                let message = refusal(&pdf, |document| {
                    edit(document);
                    drop_marked_content(document);
                });
                assert!(message.contains("text of a letter"), "{message}");
            }
            new
        });
        // Lines are cut at texts around letters, but only at those that the
        // kept text needs.
        if kind == "libreoffice-scripts" {
            assert!(a == b, "{kind}: the files differ");
            assert!(a == c, "{kind}: the third file differs");
        }
        let shown = [&a, &b, &c].map(|pdf| strings(&load(pdf), 0));
        assert_eq!(shown[0], shown[1], "{kind}");
        assert_eq!(shown[0], shown[2], "{kind}");
        for page in 0..load(&a).get_pages().len() as u32 {
            for (text, letters) in marked_letters(&load(&a), page) {
                assert!(letters > 1, "{kind}: {text}");
            }
        }
        let [a, b, c] = [a, b, c].map(|pdf| font_parts(&pdf));
        for (texts, _) in &a {
            for text in texts.values() {
                assert!(kept.contains(text.as_str()), "{kind}: {text}");
            }
        }
        assert_eq!(a[0].0, b[0].0, "{kind}");
        assert_eq!(a[1].0, b[1].0, "{kind}");
        assert!(a == b, "{kind}: the fonts differ");
        assert!(a == c, "{kind}: the third file differs");
        // A letter that stands alone has its own text.
        assert!(
            a.iter()
                .any(|(texts, _)| texts.values().any(|text| text == "क"))
        );
    }
}

/// The texts around letters on a page, and how many letters each stands for.
fn marked_letters(document: &Document, page: u32) -> Vec<(String, usize)> {
    let mut found = Vec::new();
    let mut open = false;
    for operation in operations(document, page) {
        match operation.operator.as_str() {
            "BDC" => {
                let list = operation.operands[1].as_dict().ok();
                let text = list.and_then(|list| list.get(b"ActualText").ok());
                open = text.is_some();
                if let Some(Object::String(text, _)) = text {
                    let units: Vec<u16> = text[2..]
                        .chunks(2)
                        .map(|unit| u16::from_be_bytes([unit[0], unit[1]]))
                        .collect();
                    found.push((String::from_utf16_lossy(&units), 0));
                }
            }
            "EMC" => open = false,
            _ if is_show(&operation) && open => {
                let texts = operation.operands.iter().flat_map(|operand| match operand {
                    Object::Array(items) => items.clone(),
                    other => vec![other.clone()],
                });
                let letters = texts.filter_map(|text| Some(text.as_str().ok()?.len()));
                found.last_mut().expect("a text").1 += letters.sum::<usize>();
            }
            _ => {}
        }
    }
    found
}

/// A file whose font numbers its letters a, b, -, c, space and d from 1 on, with
/// 2010 as the text of the hyphen, and this page.
fn counted_pdf(content: &str) -> Vec<u8> {
    let first = "BT /F1 20 Tf 10 150 Td (Zebra) Tj 0 -20 Td (ab-c) Tj <1F> Tj (d) Tj ET";
    let pdf = made_pdf(&[first], |document| {
        let mut font = windows_font(document);
        // Code 31 is a blank too, so that no code 32 is left.
        font.set("FirstChar", 31);
        let mut widths = vec![Object::Integer(278)];
        widths.extend(array(document, &font, "Widths").clone());
        font.set("Widths", widths);
        let names: Vec<Object> = vec![31.into(), "space".into()];
        let encoding = dictionary! { "BaseEncoding" => "WinAnsiEncoding", "Differences" => names };
        font.set("Encoding", encoding);
        one_font(document.add_object(font))
    });
    let mut document = load(&rebuilt(&pdf, drop_first_line));
    let font = fonts(&document, 0)
        .get(b"F1")
        .and_then(Object::as_reference);
    let table = "1 begincodespacerange <00> <FF> endcodespacerange\n6 beginbfchar\n\
                 <01> <0061>\n<02> <0062>\n<03> <2010>\n<04> <0063>\n<05> <0020>\n\
                 <06> <0064>\nendbfchar";
    let table = stream(&mut document, Dictionary::new(), table);
    let font = document.get_dictionary_mut(font.expect("a font"));
    font.expect("a font").set("ToUnicode", table);
    let page = page_id(&document, 0);
    let content = content.as_bytes().to_vec();
    document.change_page_content(page, content).expect("set");
    saved(&mut document)
}

#[test]
fn lines_are_joined_where_a_text_around_a_letter_is_not_needed() {
    let hyphen = "/Span <</ActualText <FEFF002D>>> BDC";
    let edit = |document: &mut Document| {
        drop_shows(document, 0, |show| show == 0);
    };
    let first = "BT /F1 20 Tf 10 150 Td <0403> Tj ET";
    // The widths of a, b and the hyphen are 556, 556 and 333.
    let cut = format!(
        "{first} q 0 g BT 10 100 Td /F1 20 Tf <0102> Tj {hyphen} 1 0 0 1 32.25 100 Tm \
         /F1 20 Tf <03> Tj EMC 1 0 0 1 38.9 100 Tm <01> Tj 1 0 0 1 55 100 Tm <04> Tj ET Q"
    );
    let placed = format!(
        "{first} q 0 g q 2 0 0 2 0 0 cm {hyphen} BT 5 50 Td /F1 10 Tf <03> Tj ET EMC Q \
         BT 16.65 100 Td /F1 20 Tf 50 Tz <0102> Tj ET Q"
    );
    let whole = format!(
        "{first} q 0 g BT 1 0 0 1 10 100 Tm /F1 20 Tf {hyphen} <03> Tj EMC \
         [<0102> 2 <03> -470 <04>] TJ ET Q"
    );
    let lines = |content: &str| {
        let new = rebuilt_and_compared(&counted_pdf(content), edit, looks_alike);
        let document = load(&new);
        let texts = text_table(&data(&document, font(&document, 0, "F1"), "ToUnicode"));
        (strings(&document, 0), texts, marked_letters(&document, 0))
    };
    let (shown, texts, marks) = lines(&cut);
    let shown: Vec<&[u8]> = shown.iter().map(|(_, text)| text.as_slice()).collect();
    // A gap that can be seen stays.
    assert_eq!(shown, [&[1u8, 2, 3, 1][..], &[4]]);
    assert_eq!(texts[&3], "-");
    assert_eq!(marks, []);

    let (shown, _, marks) = lines(&placed);
    assert_eq!(shown.len(), 2, "the scale changes in between");
    assert_eq!(marks, []);

    // The first use decides, and another one then needs a text around it.
    let (shown, texts, marks) = lines(&whole);
    assert_eq!(texts[&1], "-");
    assert_eq!(marks, [("\u{2010}".to_string(), 1)]);
    let shown: Vec<&[u8]> = shown.iter().map(|(_, text)| text.as_slice()).collect();
    assert_eq!(shown, [&[1u8, 2, 3][..], &[1], &[4]]);
}

#[test]
fn lines_that_are_written_in_an_unusual_way_are_refused() {
    let hyphen = "/Span <</ActualText <FEFF002D>>> BDC <03> Tj EMC";
    for unusual in ["7 Tr", "0 0 m 9 9 l S"] {
        let content = format!(
            "BT /F1 20 Tf 10 150 Td <0403> Tj ET BT /F1 20 Tf 10 100 Td {unusual} {hyphen} ET"
        );
        let message = refusal(&counted_pdf(&content), drop_first_line);
        assert!(message.contains("unusual"), "{message}");
    }
    let long = "01".repeat(600_000);
    let content = format!(
        "BT /F1 20 Tf 10 150 Td <0403> Tj ET BT /F1 20 Tf 10 100 Td {hyphen} <{long}> Tj ET"
    );
    let message = refusal(&counted_pdf(&content), drop_first_line);
    assert!(message.contains("too long"), "{message}");
}

#[test]
fn texts_of_syllables_need_kept_syllables_when_nothing_is_around_them() {
    // The first letter of a syllable has the text of all of it, and the vowel
    // signs have none. Nothing on the pages says so.
    let table = "1 begincodespacerange <00> <FF> endcodespacerange\n4 beginbfchar\n\
                 <41> <09150940>\n<42> <09320940>\n<43> <092E>\n<20> <0020>\nendbfchar";
    let made = |first: &str, second: &str| {
        let content =
            format!("BT /F1 9 Tf 10 150 Td ({first}) Tj 0 -20 Td ({second}) Tj (C) Tj ET");
        made_pdf(&[content], |document| {
            let mut font = windows_font(document);
            let texts = stream(document, Dictionary::new(), table);
            font.set("ToUnicode", texts);
            one_font(document.add_object(font))
        })
    };
    // Code a is a vowel sign, and so is code b.
    for (first, second) in [
        ("Aa CBa", "AC"),
        ("Aa", "AbC"),
        ("AaC", "Ab"),
        ("Ba Aa", "Ba A"),
    ] {
        let message = refusal(&made(first, second), drop_first_line);
        assert!(message.contains("text of a letter"), "{first}: {message}");
    }
    for (first, second) in [
        ("Ba C", "Aa"),
        ("Aa", "CAa"),
        ("Aa Ba", "Aa Ba A"),
        ("C", "AC"),
    ] {
        rebuilt(&made(first, second), drop_first_line);
    }
}

/// The line of every show on the first page, by the height of its place.
fn line_numbers(document: &Document) -> Vec<usize> {
    let mut lines: Vec<i64> = Vec::new();
    let mut found = Vec::new();
    let mut height = 0;
    for operation in operations(document, 0) {
        match operation.operator.as_str() {
            "Td" | "Tm" => {
                let y = operation.operands.last().expect("a place");
                height = y.as_float().expect("a number").round() as i64;
            }
            _ if is_show(&operation) => {
                if !lines.contains(&height) {
                    lines.push(height);
                }
                found.push(lines.len() - 1);
            }
            _ => {}
        }
    }
    found
}

fn drop_marked_content(document: &mut Document) {
    let mut operations = operations(document, 0);
    operations.retain(|operation| !matches!(operation.operator.as_str(), "BDC" | "BMC" | "EMC"));
    let content = Content { operations }.encode().expect("encode");
    let id = page_id(document, 0);
    document.change_page_content(id, content).expect("set");
}

#[test]
fn kept_text_looks_copies_and_searches_the_same() {
    for kind in KINDS {
        let pdf = fixture(&format!("{kind}-a"));
        for page in 0..2 {
            let shows = drop_shows(&mut load(&pdf), page, |_| false);
            for dropped in 0..shows {
                rebuilt(&pdf, |document| {
                    drop_shows(document, page, |show| show == dropped);
                });
            }
            let new = rebuilt(&pdf, |document| {
                drop_shows(document, page, |show| show % 2 == 1);
            });
            if page == 0 {
                for word in ["Quinn", "7403 958", "Bella and"] {
                    let hits = |pdf| search(pdf, word, true).expect("search").len();
                    assert_eq!(hits(&pdf), hits(&new), "{kind}: {word}");
                    assert!(hits(&new) > 0, "{kind}: {word}");
                }
            }
        }
    }
}

/// The number of glyphs in a new font program. Checks that glyph 0 is empty
/// and that the other glyphs have names that only tell their codes.
fn checked_glyphs(document: &Document, font: &Dictionary, codes: &[u32]) -> u32 {
    let descriptor = dict(document, font, "FontDescriptor");
    let names: Vec<String> = codes.iter().map(|code| format!("g{code}")).collect();
    if descriptor.has(b"FontFile2") {
        let program = data(document, descriptor, "FontFile2");
        let face = Face::parse(&program, 0).expect("read the new program");
        assert!(face.glyph_bounding_box(GlyphId(0)).is_none());
        assert!(face.names().is_empty());
        return face.number_of_glyphs().into();
    }
    if descriptor.has(b"FontFile3") {
        let program = data(document, descriptor, "FontFile3");
        let table = cff::Table::parse(&program).expect("read the new program");
        assert!(
            table
                .glyph_name(GlyphId(0))
                .is_none_or(|name| name == ".notdef")
        );
        let glyphs = table.number_of_glyphs();
        for glyph in 1..glyphs {
            let (name, number) = (
                table.glyph_name(GlyphId(glyph)),
                table.glyph_cid(GlyphId(glyph)),
            );
            let name = name.map(str::to_string);
            assert!(number == Some(glyph) || name.as_ref() == names.get(usize::from(glyph) - 1));
        }
        return glyphs.into();
    }
    let found = type1_glyph_names(&data(document, descriptor, "FontFile"));
    assert_eq!(found[0], ".notdef");
    assert_eq!(found[1..], names);
    found.len() as u32
}

/// The names in the encrypted part of a Type 1 font.
fn type1_glyph_names(program: &[u8]) -> Vec<String> {
    let end = b"eexec\n";
    let place = program.windows(end.len()).position(|word| word == end);
    let mut key = 55_665u16;
    let plain: Vec<u8> = program[place.expect("an encrypted part") + end.len()..]
        .iter()
        .map(|byte| {
            let plain = byte ^ (key >> 8) as u8;
            key = (u16::from(*byte).wrapping_add(key))
                .wrapping_mul(52_845)
                .wrapping_add(22_719);
            plain
        })
        .collect();
    let list = b"/CharStrings";
    let place = plain.windows(list.len()).position(|word| word == list);
    let mut rest = &plain[place.expect("glyphs") + 1..];
    let mut names = Vec::new();
    // `/name length RD data`; the names have no other form in a new program.
    while let Some(place) = rest.iter().position(|byte| *byte == b'/') {
        rest = &rest[place + 1..];
        let head = String::from_utf8_lossy(&rest[..rest.len().min(40)]).into_owned();
        let words: Vec<&str> = head.split(' ').collect();
        if let [name, length, "RD", ..] = words[..]
            && let Ok(length) = length.parse::<usize>()
        {
            rest = &rest[name.len() + words[1].len() + 5 + length..];
            names.push(name.to_string());
        }
    }
    names
}

/// The drawn codes of every font by name, from the page content alone.
fn drawn_codes(document: &Document) -> BTreeMap<String, Vec<u32>> {
    let mut found: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    for page in 0..document.get_pages().len() as u32 {
        for (name, bytes) in strings(document, page) {
            let subtype = font(document, page, &name).get(b"Subtype");
            let composite = subtype.and_then(Object::as_name).ok() == Some(b"Type0");
            let codes = found.entry(name).or_default();
            for code in bytes.chunks(if composite { 2 } else { 1 }) {
                let code = code
                    .iter()
                    .fold(0, |value, byte| value << 8 | u32::from(*byte));
                if !codes.contains(&code) {
                    codes.push(code);
                }
            }
        }
    }
    found
}

#[test]
fn fonts_hold_the_drawn_letters_only() {
    for kind in KINDS {
        let pdf = fixture(&format!("{kind}-a"));
        let new = rebuild_fonts_after(&pdf, drop_differing_lines).expect("write the fonts again");
        check_changed_fonts(kind, &new);
        check_changed_fonts(kind, &redacted(&pdf));
    }
}

/// The fonts of the two dropped lines have exactly the letters that are drawn.
fn check_changed_fonts(kind: &str, pdf: &[u8]) {
    let document = load(pdf);
    let mut checked = 0;
    for (name, codes) in &drawn_codes(&document) {
        let pages = document.get_pages().len() as u32;
        let page = (0..pages).find(|page| fonts(&document, *page).has(name.as_bytes()));
        let font = font(&document, page.expect("a page with the font"), name);
        let base = font.get(b"BaseFont").and_then(Object::as_name);
        // The dropped lines use the regular and the bold font.
        let is_changed = |base: &[u8]| {
            let base = String::from_utf8_lossy(base);
            ["LiberationSans", "NotoSansCJK", "OfficeCore"]
                .iter()
                .any(|name| base.contains(name))
        };
        if !base.is_ok_and(is_changed) {
            continue;
        }
        checked += 1;
        let count = codes.len() as u32;
        // First drawn, first numbered; code 32 is left out, because the
        // space of these files has another code.
        let numbers: Vec<u32> = (1..)
            .filter(|code| font.has(b"DescendantFonts") || *code != 32)
            .take(codes.len())
            .collect();
        assert_eq!(codes, &numbers, "{kind} {name}");

        let texts = text_table(&data(&document, font, "ToUnicode"));
        let listed: Vec<u32> = texts.keys().copied().collect();
        assert_eq!(listed, numbers, "{kind} {name}: texts");
        let distinct: BTreeSet<&String> = texts.values().collect();
        assert_eq!(
            distinct.len(),
            texts.len(),
            "{kind} {name}: every letter once"
        );

        let holder = match font.has(b"DescendantFonts") {
            true => array(&document, font, "DescendantFonts")[0].clone(),
            false => Object::Dictionary(font.clone()),
        };
        let holder = follow(&document, &holder).as_dict().expect("a font");
        if holder.has(b"W") {
            let widths = array(&document, holder, "W");
            assert_eq!(widths[0].as_i64().ok(), Some(1));
            assert_eq!(widths[1].as_array().expect("widths").len(), codes.len());
            assert_eq!(widths.len(), 2);
        } else {
            assert_eq!(
                array(&document, holder, "Widths").len() as u32,
                numbers[codes.len() - 1]
            );
        }

        let glyphs = checked_glyphs(&document, holder, &numbers);
        assert_eq!(glyphs, count + 1, "{kind} {name}: glyphs");
    }
    // The Office engine has one font for both lines.
    let fonts = if kind.ends_with("cid") || kind.starts_with("office") {
        1
    } else {
        2
    };
    assert_eq!(checked, fonts, "{kind}: fonts");
}

// ---------------------------------------------------------------------------
// Whole files after a redaction
// ---------------------------------------------------------------------------

const ALL_KINDS: [&str; 10] = [
    "chrome",
    "chrome-scripts",
    "libreoffice",
    "libreoffice-scripts",
    "ghostscript",
    "ghostscript-scripts",
    "libreoffice-type1",
    "ghostscript-cff",
    "ghostscript-cid",
    "office-cff",
];

/// The box along lines 2 and 3 of the first page that reaches to the letters of
/// the lines beside them, but does not touch any. It covers the bars.
fn differing_lines(pdf: &[u8]) -> RedactArea {
    // The bottom and top of the letters of each line.
    let mut lines: Vec<(f64, f64, f64)> = Vec::new();
    for letter in page_letters(pdf, 0).expect("read the letters") {
        let height = letter.origin.1;
        let (bottom, top) = (letter.bounds.bottom.into(), letter.bounds.top.into());
        match lines.iter_mut().find(|line| (line.0 - height).abs() < 6.0) {
            Some(line) => *line = (height, line.1.min(bottom), line.2.max(top)),
            None => lines.push((height, bottom, top)),
        }
    }
    let page = pdf_core::meta::page_sizes(pdf).expect("page sizes")[0];
    let (top, bottom) = (lines[0].1 - 0.1, lines[3].2 + 0.1);
    RedactArea {
        page_index: 0,
        left: 5.0,
        top: (page.1 - top) / page.1 * 100.0,
        width: 90.0,
        height: (top - bottom) / page.1 * 100.0,
    }
}

fn redacted(pdf: &[u8]) -> Vec<u8> {
    let area = differing_lines(pdf);
    redact_pure(pdf, &[area]).expect("redact two lines").pdf
}

/// The lines of these files stand so close that the box does not cover the bars
/// in full. How far a bar goes is known to show, in steps of half a letter size.
const BARS_SHOW: [&str; 2] = ["ghostscript-cid", "office-cff"];

/// The file without the black shapes of the first page, and how many there are.
fn without_bars(pdf: &[u8]) -> (Vec<u8>, usize) {
    let mut document = load(pdf);
    let mut operations = operations(&document, 0);
    let start = operations
        .iter()
        .rposition(|operation| operation.operator == "rg")
        .expect("the black shapes");
    let bars = operations.split_off(start);
    let content = Content { operations }.encode().expect("encode");
    let id = page_id(&document, 0);
    document.change_page_content(id, content).expect("set");
    let count = bars.iter().filter(|bar| bar.operator == "f").count();
    (saved(&mut document), count)
}

#[test]
fn redacted_files_do_not_depend_on_the_removed_text() {
    for kind in ALL_KINDS {
        let [a, b, c] = ["a", "b", "c"].map(|which| {
            let file = redacted(&fixture(&format!("{kind}-{which}")));
            match BARS_SHOW.contains(&kind) {
                true => without_bars(&file),
                false => (file, 0),
            }
        });
        assert!(a == b, "{kind}: the files differ");
        assert!(a == c, "{kind}: the third file differs");
    }
}

/// A new font has the height of its letters, which can be more than the old font
/// said. That does not put a kept letter into an area.
#[test]
fn letters_beside_an_area_stay_when_their_font_gets_another_height() {
    let content = "BT /F1 20 Tf 10 100 Td (\\(kept\\)) Tj 0 -24 Td (Zebra) Tj ET";
    let pdf = made_pdf(&[content], |document| {
        let font = windows_font(document);
        let heights = font.get(b"FontDescriptor").and_then(Object::as_reference);
        let heights = document.get_dictionary_mut(heights.expect("a descriptor"));
        let heights = heights.expect("a descriptor");
        heights.set("Ascent", 700);
        heights.set("Descent", -50);
        one_font(document.add_object(font))
    });
    let (_, height) = pdf_core::meta::page_sizes(&pdf).expect("page sizes")[0];
    // Below 0.05 and above 0.2 font sizes under the first line.
    let area = RedactArea {
        page_index: 0,
        left: 0.0,
        top: (height - 98.0) / height * 100.0,
        width: 100.0,
        height: 25.0 / height * 100.0,
    };
    let new = redact_pure(&pdf, &[area]).expect("redact the second line");
    assert_eq!(copied(&new.pdf), ["(kept)"]);
}

/// Letters are as high as their outlines, so a box drawn a little higher than a
/// word leaves the next line alone, whatever the font says about its height.
#[test]
fn a_box_close_to_the_next_line_leaves_its_letters() {
    let content = "BT /F1 12 Tf 10 100 Td (it jumps up) Tj 0 -14.4 Td (19 in Zurich) Tj ET";
    let fonts: [fn(&mut Document) -> Dictionary; 2] = [windows_font, |document| {
        let font = helvetica(document);
        let font = document.get_dictionary(font).expect("the font");
        font.clone()
    }];
    for font in fonts {
        let pdf = made_pdf(&[content], |document| {
            let font = font(document);
            one_font(document.add_object(font))
        });
        // Below "jumps" by 0.8 points: its lowest letters reach 2.6 points down.
        let area = RedactArea {
            page_index: 0,
            left: 20.5 / 400.0 * 100.0,
            top: (200.0 - 110.0) / 200.0 * 100.0,
            width: 33.0 / 400.0 * 100.0,
            height: 13.4 / 200.0 * 100.0,
        };
        let new = redact_pure(&pdf, &[area]).expect("redact the word");
        assert_eq!(copied(&new.pdf).concat(), "itup19inZurich");
        let words = extract_text_pages(&new.pdf).expect("copy the text");
        assert!(words[0].contains("19 in Zurich"), "{words:?}");
    }
}

/// Cairo gives the parts of a syllable no text of their own, and does not say
/// that its glyph numbers are those of the program.
#[test]
fn letters_without_a_text_stay_beside_a_removed_word() {
    let program = liberation_sans();
    let face = Face::parse(&program, 0).expect("parse the font");
    let glyph = |letter: char| face.glyph_index(letter).expect("a glyph").0;
    let hex = |text: &str| -> String {
        let codes = text.chars().map(|letter| format!("{:04X}", glyph(letter)));
        codes.collect()
    };
    let mut widths = Vec::new();
    let mut texts = String::new();
    for letter in "WabcPriya".chars() {
        // The first letter is drawn far beyond its cell.
        let width = match letter {
            'W' => 200,
            _ => letter_width(&face, letter),
        };
        let text = if letter == 'W' {
            0xFFFD
        } else {
            u32::from(letter)
        };
        widths.push(Object::Integer(glyph(letter).into()));
        widths.push(vec![Object::Integer(width)].into());
        texts.push_str(&format!("<{:04X}> <{text:04X}>\n", glyph(letter)));
    }
    let table = format!(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
         1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
         9 beginbfchar\n{texts}endbfchar endcmap end end"
    );
    let content = format!(
        "BT /F1 12 Tf 20 100 Td <{}> Tj 60 0 Td <{}> Tj ET",
        hex("Wabc"),
        hex("Priya")
    );
    let pdf = made_pdf(&[content], |document| {
        let descendant = dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => "MadeUp",
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"),
                "Supplement" => 0,
            },
            "W" => widths,
            "FontDescriptor" => descriptor(document, program.clone(), 4),
        };
        let descendant = document.add_object(descendant);
        let table = stream(document, Dictionary::new(), &table);
        one_font(document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "MadeUp",
            "Encoding" => "Identity-H",
            "DescendantFonts" => vec![descendant.into()],
            "ToUnicode" => table,
        }))
    });
    let area = RedactArea {
        page_index: 0,
        left: 79.0 / 4.0,
        top: 45.0,
        width: 10.0,
        height: 5.0,
    };
    let new = redact_pure(&pdf, &[area]).expect("redact the word");
    let kept = copied(&new.pdf).concat();
    assert!(kept.contains("abc") && !kept.contains("riya"), "{kept}");
}

/// A glyph that starts with `d0` does not say where it is. What it paints does.
#[test]
fn letters_without_a_declared_box_have_that_of_their_drawing() {
    let drawing = "600 0 d0 50 0 m 550 0 l 550 700 l 50 700 l h f";
    let pdf = made_pdf(&["BT /F1 12 Tf 10 100 Td (abcdefgh) Tj ET"], |document| {
        let names: Vec<String> = ('a'..='h').map(String::from).collect();
        let mut glyphs = Dictionary::new();
        for name in &names {
            let glyph = stream(document, Dictionary::new(), drawing);
            glyphs.set(name.as_str(), glyph);
        }
        let mut differences = vec![Object::Integer(97)];
        differences.extend(names.iter().map(|name| Object::from(name.as_str())));
        let bounds = [-210, -300, 1270, 1000].map(Object::from).to_vec();
        let matrix = [0.001, 0.0, 0.0, 0.001, 0.0, 0.0]
            .map(Object::from)
            .to_vec();
        one_font(document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type3",
            "FontBBox" => bounds,
            "FontMatrix" => matrix,
            "FirstChar" => 97,
            "LastChar" => 104,
            "Widths" => vec![Object::Integer(600); 8],
            "Encoding" => dictionary! { "Type" => "Encoding", "Differences" => differences },
            "CharProcs" => glyphs,
            "Resources" => dictionary! {},
        }))
    });
    // On the third and fourth letter only.
    let area = RedactArea {
        page_index: 0,
        left: (10.0 + 14.6) / 400.0 * 100.0,
        top: (200.0 - 105.0) / 200.0 * 100.0,
        width: 14.0 / 400.0 * 100.0,
        height: 3.0 / 200.0 * 100.0,
    };
    let new = redact_pure(&pdf, &[area]).expect("redact two letters");
    assert_eq!(copied(&new.pdf).concat(), "abefgh");
}

/// All texts that the fonts of a file list, and all that its pages draw.
fn listed_and_drawn(pdf: &[u8]) -> [BTreeSet<String>; 2] {
    // Some programs list a control character for a letter without a text.
    let is_text = |text: &String| text.chars().any(|c| !c.is_control() && !c.is_whitespace());
    let document = load(pdf);
    let mut listed = BTreeSet::new();
    for object in document.objects.values() {
        if let Ok(font) = object.as_dict()
            && font.has(b"ToUnicode")
        {
            let texts = text_table(&data(&document, font, "ToUnicode")).into_values();
            listed.extend(texts.filter(is_text));
        }
    }
    let pages = 0..document.get_pages().len() as u32;
    let drawn = pages
        .flat_map(|page| page_letters(pdf, page).expect("read the letters"))
        .filter_map(|letter| letter.text)
        .filter(is_text)
        .collect();
    [listed, drawn]
}

#[test]
fn no_font_of_a_redacted_file_lists_a_removed_letter() {
    let mut files: Vec<(String, Vec<u8>, Vec<u8>)> = ALL_KINDS
        .iter()
        .flat_map(|kind| ["a", "b", "c"].map(|which| format!("{kind}-{which}")))
        .map(|name| {
            let pdf = fixture(&name);
            let new = redacted(&pdf);
            (name, pdf, new)
        })
        .collect();
    let program = liberation_sans();
    for font in [
        LayoutFont::Type3,
        LayoutFont::SimpleTrueType(&program),
        LayoutFont::CidTrueType(&program),
    ] {
        let page = LayoutPage {
            font,
            ..LayoutPage::new(TextLayout::OneString, "Quinn Zorja")
        };
        let area = page.area(page.word_box(-0.1, 0.8));
        let new = redact_pure(&page.pdf(), &[area]).expect("redact a word");
        files.push(("a made-up page".to_string(), page.pdf(), new.pdf));
    }
    let mut with_lost_letters = 0;
    for (name, old, new) in files {
        let [_, old_drawn] = listed_and_drawn(&old);
        let [listed, drawn] = listed_and_drawn(&new);
        assert!(!drawn.is_empty() && !listed.is_empty(), "{name}");
        let extra: Vec<&String> = listed.difference(&drawn).collect();
        assert!(extra.is_empty(), "{name}: {extra:?}");
        with_lost_letters += usize::from(!old_drawn.is_subset(&drawn));
    }
    assert!(with_lost_letters >= 20, "only {with_lost_letters} files");
}

/// The page with the letters of a word in the opposite order, and the box
/// around the word. The space that the word takes stays the same.
fn with_reversed_word(pdf: &[u8], page: u32, word: &str) -> (Vec<u8>, RedactArea) {
    let letters = page_letters(pdf, page).expect("read the letters");
    let text: Vec<&str> = letters
        .iter()
        .map(|letter| letter.text.as_deref().unwrap_or("?"))
        .collect();
    let count = word.chars().count();
    let start = (0..text.len() - count)
        .find(|start| text[*start..start + count].concat() == word)
        .unwrap_or_else(|| panic!("{word} is not on the page"));

    let mut document = load(pdf);
    let mut widths: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
    for (name, font) in fonts(&document, page).iter() {
        let font = follow(&document, font).as_dict().expect("a font");
        let is_composite = font.has(b"DescendantFonts");
        widths.insert(name.clone(), if is_composite { 2 } else { 1 });
    }
    let mut operations = operations(&document, page);
    let mut codes: Vec<Vec<u8>> = Vec::new();
    // Once to collect the codes, once to put them back.
    for is_done in [false, true] {
        let (mut width, mut next) = (1, 0);
        for operation in &mut operations {
            if operation.operator == "Tf" {
                let name = operation.operands[0].as_name().expect("a font name");
                width = widths[name];
            }
            if !is_show(operation) {
                continue;
            }
            let strings = operation
                .operands
                .iter_mut()
                .flat_map(|operand| match operand {
                    Object::Array(items) => items.iter_mut().collect(),
                    other => vec![other],
                });
            for item in strings {
                let Object::String(bytes, _) = item else {
                    continue;
                };
                for code in bytes.chunks_mut(width) {
                    if is_done {
                        code.copy_from_slice(&codes[next]);
                    } else {
                        codes.push(code.to_vec());
                    }
                    next += 1;
                }
            }
        }
        if !is_done {
            assert_eq!(codes.len(), letters.len(), "one code for each letter");
            codes[start..start + count].reverse();
        }
    }
    let content = Content { operations }.encode().expect("encode");
    let id = page_id(&document, page);
    document.change_page_content(id, content).expect("set");

    let (left, right) = (letters[start].origin, letters[start + count].origin);
    let size = pdf_core::meta::page_sizes(pdf).expect("page sizes")[page as usize];
    let area = RedactArea {
        page_index: page,
        left: (left.0 + 1.0) / size.0 * 100.0,
        top: (size.1 - left.1 - 4.0) / size.1 * 100.0,
        width: (right.0 - left.0 - 2.0) / size.0 * 100.0,
        height: 3.0 / size.1 * 100.0,
    };
    (saved(&mut document), area)
}

#[test]
fn the_order_of_removed_letters_does_not_show() {
    for kind in ALL_KINDS {
        if kind.contains("scripts") && !kind.starts_with("chrome") {
            continue;
        }
        let pdf = fixture(&format!("{kind}-a"));
        for (page, word) in [(0, "stands"), (0, "noon"), (1, "Quinn"), (1, "7403")] {
            let (turned, area) = with_reversed_word(&pdf, page, word);
            let [first, second] = [&pdf, &turned].map(|pdf| {
                let output = redact_pure(pdf, std::slice::from_ref(&area));
                output
                    .unwrap_or_else(|error| panic!("{kind} {word}: {error}"))
                    .pdf
            });
            assert!(first == second, "{kind} {word}: the files differ");
            let old = page_letters(&pdf, page).expect("read the letters");
            let new = page_letters(&first, page).expect("read the letters");
            assert_eq!(old.len(), new.len() + word.len(), "{kind} {word}");
            let [old, new] = [&pdf, &first].map(|pdf| {
                let text = &copied(pdf)[page as usize];
                text.matches(word).count()
            });
            assert_eq!(old, new + 1, "{kind} {word}");
        }
    }
}

/// The dots of a page that are more than `edge` dots away from a box.
fn drawn_outside(pdf: &[u8], area: &RedactArea, edge: f64) -> image::GrayImage {
    let picture = image::load_from_memory(&drawn(pdf, area.page_index)).expect("read a picture");
    let mut picture = picture.to_luma8();
    let (width, height) = (f64::from(picture.width()), f64::from(picture.height()));
    let across = area.left / 100.0 * width..(area.left + area.width) / 100.0 * width;
    let down = area.top / 100.0 * height..(area.top + area.height) / 100.0 * height;
    for (x, y, dot) in picture.enumerate_pixels_mut() {
        let near = |range: &std::ops::Range<f64>, at: u32| {
            range.start - edge < f64::from(at) && f64::from(at) < range.end + edge
        };
        if near(&across, x) && near(&down, y) {
            dot.0 = [0];
        }
    }
    picture
}

#[test]
fn the_kept_text_of_a_redacted_file_is_as_before() {
    for kind in ALL_KINDS {
        let pdf = fixture(&format!("{kind}-a"));
        let (new, area) = (redacted(&pdf), differing_lines(&pdf));
        let [old_text, new_text] = [&pdf, &new].map(|pdf| copied(pdf));
        assert_eq!(old_text[1..], new_text[1..], "{kind}: other pages");
        assert_ne!(old_text[0], new_text[0], "{kind}");
        for page in 1..old_text.len() as u32 {
            let same = match kind.contains("scripts") {
                true => looks_alike(&drawn(&pdf, page), &drawn(&new, page)),
                false => drawn(&pdf, page) == drawn(&new, page),
            };
            assert!(same, "{kind}: page {page} looks different");
        }
        // The writer rounds places, so edges of letters can be a little lighter.
        let edge = if BARS_SHOW.contains(&kind) { 22.0 } else { 2.0 };
        let [old, new_page] = [&pdf, &new].map(|pdf| drawn_outside(pdf, &area, edge));
        assert!(
            are_alike(&old, &new_page),
            "{kind}: the first page looks different"
        );

        let words: &[&str] = match kind.ends_with("scripts") && !kind.starts_with("chrome") {
            true => &["काम", "मेरा"],
            false => &["Quinn", "7403 958", "Bella and", "agreement", "noon"],
        };
        for word in words {
            let hits = |pdf| search(pdf, word, true).expect("search").len();
            assert_eq!(hits(&pdf), hits(&new), "{kind}: {word}");
            assert!(hits(&new) > 0, "{kind}: {word}");
        }
    }
}

// ---------------------------------------------------------------------------
// Simple fonts
// ---------------------------------------------------------------------------

#[test]
fn word_spacing_on_other_pages_stays() {
    // 35 different letters, so a plain count would reach code 32.
    let many = "BT /F1 9 Tf 7 Tw 10 100 Td (abcdefghijklmnopqrstuvwxyz ABCDEFGHI jk) Tj ET";
    let pdf = made_pdf(
        &[
            "BT /F1 9 Tf 10 100 Td (Zebra 75) Tj 0 -20 Td (kept words) Tj ET",
            many,
        ],
        |document| {
            let font = windows_font(document);
            one_font(document.add_object(font))
        },
    );
    let new = rebuilt(&pdf, |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    let document = load(&new);
    let old_text = b"abcdefghijklmnopqrstuvwxyz ABCDEFGHI jk";
    let (_, text) = &strings(&document, 1)[0];
    for (old, new) in old_text.iter().zip(text) {
        assert_eq!(*old == b' ', *new == b' ', "code {new}");
    }
    let texts = text_table(&data(&document, font(&document, 1, "F1"), "ToUnicode"));
    assert_eq!(texts[&32], " ");
    // The file had no code-to-text table; the texts come from the encoding.
    assert!(texts.values().all(|text| !"Z75".contains(text.as_str())));
}

#[test]
fn letters_that_two_tables_give_different_glyphs_are_refused() {
    let content = "BT /F1 9 Tf 10 100 Td (Zebra) Tj 0 -20 Td (kept) Tj ET";
    let made = |change: fn(&mut Vec<u8>)| {
        made_pdf(&[content], |document| {
            let mut font = windows_font(document);
            let mut program = liberation_sans();
            change(&mut program);
            font.set("FontDescriptor", descriptor(document, program, 32));
            one_font(document.add_object(font))
        })
    };
    let edit = |document: &mut Document| {
        drop_shows(document, 0, |show| show == 0);
    };
    rebuilt(&made(|_| {}), edit);
    let pdf = made(|program| {
        // The Macintosh table of the font gives `k` the glyph of `l`.
        let cmap = table_offset(program, b"cmap");
        let count = u16::from_be_bytes([program[cmap + 2], program[cmap + 3]]) as usize;
        let record = (0..count)
            .map(|index| cmap + 4 + index * 8)
            .find(|record| program[*record..*record + 4] == [0, 1, 0, 0])
            .expect("a Macintosh table");
        let offset = u32::from_be_bytes(program[record + 4..record + 8].try_into().unwrap());
        let table = cmap + offset as usize;
        assert_eq!(program[table..table + 2], [0, 6], "a trimmed table");
        let first = u16::from_be_bytes([program[table + 6], program[table + 7]]) as usize;
        let k = table + 10 + (usize::from(b'k') - first) * 2;
        program.copy_within(k + 2..k + 4, k);
    });
    assert!(refusal(&pdf, edit).contains("disagree"));
}

/// Liberation Sans with an empty glyph 0 and only the character tables that
/// `is_kept` wants, by platform and encoding.
fn with_character_tables(is_kept: impl Fn(u16, u16) -> bool) -> Vec<u8> {
    let mut program = liberation_sans();
    let short = |program: &[u8], at: usize| u16::from_be_bytes([program[at], program[at + 1]]);
    let cmap = table_offset(&program, b"cmap");
    for index in 0..usize::from(short(&program, cmap + 2)) {
        let record = cmap + 4 + index * 8;
        if !is_kept(short(&program, record), short(&program, record + 2)) {
            // A platform that no viewer asks for.
            program[record..record + 2].copy_from_slice(&[0, 2]);
        }
    }
    let (head, loca) = (
        table_offset(&program, b"head"),
        table_offset(&program, b"loca"),
    );
    let size = if short(&program, head + 50) == 0 {
        2
    } else {
        4
    };
    program.copy_within(loca + size..loca + size * 2, loca);
    program
}

/// `text` in a TrueType font with these flags, encoding and program. Its texts
/// are those of ASCII.
fn simple_true_type(text: &str, flags: i64, encoding: Option<&str>, program: Vec<u8>) -> Vec<u8> {
    let content = format!("BT /F1 14 Tf 10 100 Td (Zebra) Tj 0 -20 Td ({text}) Tj ET");
    made_pdf(&[&content], |document| {
        let mut font = windows_font(document);
        font.remove(b"Encoding");
        if let Some(encoding) = encoding {
            font.set("Encoding", encoding);
        }
        let texts = "1 begincodespacerange <00> <FF> endcodespacerange\n\
                     1 beginbfrange <20> <7E> <0020> endbfrange";
        font.set("ToUnicode", stream(document, Dictionary::new(), texts));
        let mut widths = array(document, &font, "Widths").clone();
        widths.resize(224, 333.into());
        font.set("Widths", widths);
        font.set("LastChar", 255);
        font.set("FontDescriptor", descriptor(document, program, flags));
        one_font(document.add_object(font))
    })
}

fn drop_first_line(document: &mut Document) {
    drop_shows(document, 0, |show| show == 0);
}

#[test]
fn symbol_fonts_with_a_table_of_characters_keep_their_glyphs() {
    for table in [(3, 1), (0, 3)] {
        let program = with_character_tables(|platform, encoding| (platform, encoding) == table);
        let pdf = simple_true_type("kept words", 4, None, program);
        let new = rebuilt(&pdf, drop_first_line);
        let blank = rebuilt(&pdf, |document| {
            drop_shows(document, 0, |_| true);
        });
        assert!(drawn(&new, 0) != drawn(&blank, 0), "{table:?}");
    }
}

#[test]
fn a_letter_without_a_glyph_is_refused_unless_it_is_a_blank() {
    let program = || with_character_tables(|platform, _| platform == 3);
    let made = |text| simple_true_type(text, 32, Some("WinAnsiEncoding"), program());
    // A no-break space has a glyph; code 127 has no character, and some
    // viewers draw a bullet for it.
    rebuilt(&made("kept\\240words"), drop_first_line);
    let message = refusal(&made("kept\\177"), drop_first_line);
    assert!(message.contains("no glyph"), "{message}");
}

#[test]
fn line_heights_do_not_tell_about_dropped_letters() {
    let made = |ascent: i64, descent: i64, height: i64| {
        let pdf = simple_true_type("one sea", 32, Some("WinAnsiEncoding"), liberation_sans());
        let mut document = load(&pdf);
        for object in document.objects.values_mut() {
            if let Object::Dictionary(dict) = object
                && dict.has_type(b"FontDescriptor")
            {
                dict.set("Ascent", ascent);
                dict.set("Descent", descent);
                dict.set("CapHeight", height);
            }
        }
        rebuild_fonts_after(&saved(&mut document), drop_first_line).expect("write the font again")
    };
    let first = made(538, -9, 538);
    assert!(first == made(539, -211, 539));
    assert!(first == made(905, -212, 700));
}

#[test]
fn punctuation_that_only_the_old_codes_tell_is_refused() {
    let made = |text: &str| {
        let pdf = simple_true_type(text, 4, None, liberation_sans());
        let mut document = load(&pdf);
        for object in document.objects.values_mut() {
            if let Object::Dictionary(dict) = object {
                dict.remove(b"ToUnicode");
            }
        }
        saved(&mut document)
    };
    let message = refusal(&made("- . - , !"), drop_first_line);
    assert!(message.contains("text of a letter"), "{message}");
}

fn table_offset(program: &[u8], tag: &[u8; 4]) -> usize {
    let count = u16::from_be_bytes([program[4], program[5]]) as usize;
    let record = (0..count)
        .map(|index| 12 + index * 16)
        .find(|record| &program[*record..*record + 4] == tag)
        .expect("the table");
    u32::from_be_bytes(program[record + 8..record + 12].try_into().unwrap()) as usize
}

#[test]
fn text_that_only_the_old_codes_tell_is_refused() {
    let pdf = made_pdf(
        &["BT /F1 9 Tf 10 100 Td (Zebra) Tj 0 -20 Td (kept) Tj ET"],
        |document| {
            let mut font = windows_font(document);
            font.remove(b"Encoding");
            font.set("FontDescriptor", descriptor(document, liberation_sans(), 4));
            one_font(document.add_object(font))
        },
    );
    let message = refusal(&pdf, |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    assert!(message.contains("text of a letter"), "{message}");
}

/// Two lines in a font that has glyphs for the codes in use only and says
/// nothing about their text, as Ghostscript writes Windows fonts. `letter`
/// tells which one a code draws.
fn font_with_own_codes(lines: [&[u8]; 2], letter: impl Fn(u8) -> char) -> Vec<u8> {
    let mut program = liberation_sans();
    let mut table: Vec<u8> = [0u16, 1, 1, 0, 0, 12, 6, 10 + 2 * 256, 0, 0, 256]
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect();
    let mut widths: Vec<Object> = Vec::new();
    let face = Face::parse(&program, 0).expect("parse the font");
    for code in 0..=u8::MAX {
        let is_used = lines.iter().any(|line| line.contains(&code));
        let glyph = face.glyph_index(letter(code)).filter(|_| is_used);
        table.extend(glyph.map_or(0, |glyph| glyph.0).to_be_bytes());
        widths.push(letter_width(&face, letter(code)).into());
    }
    let record = (0..32)
        .map(|index| 12 + index * 16)
        .find(|record| &program[*record..*record + 4] == b"cmap")
        .expect("the table");
    let place = [program.len() as u32, table.len() as u32].map(u32::to_be_bytes);
    program[record + 8..record + 16].copy_from_slice(&place.concat());
    program.extend(table);
    let mut content = b"BT /F1 14 Tf 10 100 Td ".to_vec();
    for line in lines {
        let hex: String = line.iter().map(|code| format!("{code:02X}")).collect();
        content.extend(format!("<{hex}> Tj 0 -20 Td ").bytes());
    }
    content.extend(b"ET");
    made_pdf(&[content], |document| {
        let mut font = windows_font(document);
        font.remove(b"Encoding");
        font.set("FirstChar", 0);
        font.set("LastChar", 255);
        font.set("Widths", widths);
        font.set("FontDescriptor", descriptor(document, program, 4));
        one_font(document.add_object(font))
    })
}

#[test]
fn codes_that_are_characters_stay_when_nothing_else_tells_the_text() {
    let made = |gone: &[u8]| font_with_own_codes([gone, b"It's kept \xB7 so"], char::from);
    let new = rebuilt(&made(b"Zebra"), drop_first_line);
    let document = load(&new);
    let font = font(&document, 0, "F1");
    assert!(!font.has(b"ToUnicode") && !font.has(b"Encoding"));
    assert_eq!(strings(&document, 0)[0].1, b"It's kept \xB7 so");
    let program = data(
        &document,
        dict(&document, font, "FontDescriptor"),
        "FontFile2",
    );
    // The empty glyph, the ten different letters and one that is a part of
    // another.
    assert_eq!(Face::parse(&program, 0).unwrap().number_of_glyphs(), 12);
    assert!(new == rebuilt(&made(b"arbeZ"), drop_first_line));
}

#[test]
fn codes_that_count_the_letters_are_refused_without_a_text() {
    // Without the codes that strings have to escape.
    let letters = b"Zebrakpts,.";
    let codes: Vec<u8> = (b'!'..)
        .filter(|code| !b"()".contains(code))
        .take(11)
        .collect();
    let coded = |text: &[u8]| -> Vec<u8> {
        let place = |letter| letters.iter().position(|other| other == letter).unwrap();
        text.iter().map(|letter| codes[place(letter)]).collect()
    };
    let pdf = font_with_own_codes([&coded(b"Zebra"), &coded(b"kepts,.")], |code| {
        let index = codes.iter().position(|other| *other == code);
        index.map_or('x', |index| char::from(letters[index]))
    });
    let message = refusal(&pdf, drop_first_line);
    assert!(message.contains("text of a letter"), "{message}");
}

#[test]
fn fonts_that_are_not_embedded_keep_public_codes() {
    let pdf = made_pdf(
        &["BT /F1 9 Tf 10 100 Td (Zebra) Tj 0 -20 Td (kept \\200\\201) Tj ET"],
        |document| {
            let table = "1 begincodespacerange <00> <FF> endcodespacerange\n\
                         3 beginbfchar\n<5A> <005A>\n<6B> <006B>\n<65> <0065>\nendbfchar";
            let table = stream(document, Dictionary::new(), table);
            let widths: Vec<Object> = (0..=255).map(|code| (300 + code).into()).collect();
            let font = document.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
                "FirstChar" => 0,
                "LastChar" => 255,
                "Widths" => widths,
                "ToUnicode" => table,
                "Encoding" => dictionary! {
                    "BaseEncoding" => "WinAnsiEncoding",
                    "Differences" => vec![
                        90.into(), "Z".into(), 128.into(), "oe".into(), "fi".into(), "ae".into(),
                    ],
                },
            });
            one_font(font)
        },
    );
    let new = rebuilt(&pdf, |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    let document = load(&new);
    // Codes that the file defined itself are numbered again.
    assert_eq!(strings(&document, 0)[0].1, b"kept \x01\x02");
    let font = font(&document, 0, "F1");
    let texts = text_table(&data(&document, font, "ToUnicode"));
    let texts: Vec<(u32, &str)> = texts
        .iter()
        .map(|(code, text)| (*code, text.as_str()))
        .collect();
    let expected = [
        (1, "\u{153}"),
        (2, "fi"),
        (32, " "),
        (101, "e"),
        (107, "k"),
        (112, "p"),
        (116, "t"),
    ];
    assert_eq!(texts, expected);
    let names = array(&document, dict(&document, font, "Encoding"), "Differences");
    let expected: Vec<Object> = vec![1.into(), "oe".into(), 2.into(), "fi".into()];
    assert_eq!(names, &expected);
    let widths = array(&document, font, "Widths");
    let listed: Vec<usize> = (0..widths.len())
        .filter(|index| widths[*index] != 0.into())
        .collect();
    assert_eq!(
        font.get(b"FirstChar").and_then(Object::as_i64).ok(),
        Some(1)
    );
    assert_eq!(listed, [0, 1, 31, 100, 106, 111, 115]);
}

#[test]
fn fonts_that_are_not_embedded_get_new_tags() {
    let pdf = made_pdf(
        &["BT /F1 9 Tf 10 100 Td (Zebra) Tj 0 -20 Td (kept) Tj ET"],
        |document| {
            let mut font = windows_font(document);
            font.set("BaseFont", "QWERTY+LiberationSans");
            let mut descriptor = dict(document, &font, "FontDescriptor").clone();
            descriptor.remove(b"FontFile2");
            descriptor.set("FontName", "QWERTY+LiberationSans");
            font.set("FontDescriptor", document.add_object(descriptor));
            one_font(document.add_object(font))
        },
    );
    let document = load(&rebuilt(&pdf, drop_first_line));
    let font = font(&document, 0, "F1");
    let name = |dict: &Dictionary, key: &[u8]| {
        let name = dict.get(key).and_then(Object::as_name).expect("a name");
        String::from_utf8_lossy(name).into_owned()
    };
    assert_eq!(name(font, b"BaseFont"), "AAAAAA+LiberationSans");
    let descriptor = dict(&document, font, "FontDescriptor");
    assert_eq!(name(descriptor, b"FontName"), "AAAAAA+LiberationSans");
    // The heights of a cut font may have been measured on its letters.
    for key in ["Ascent", "Descent", "CapHeight", "FontBBox"] {
        assert!(!descriptor.has(key.as_bytes()), "{key}");
    }
}

#[test]
fn a_changed_font_that_cannot_be_read_is_refused_and_an_undrawn_one_goes() {
    for (key, program, what) in [
        ("FontFile", "%!PROGRAM", "Type 1"),
        ("FontFile3", "\u{1}PROGRAM", "CFF"),
    ] {
        let pdf = made_pdf(
            &["BT /F1 9 Tf 10 100 Td (Zebra) Tj 0 -20 Td (kept) Tj /F2 9 Tf (plain) Tj ET"],
            |document| {
                let program = stream(document, Dictionary::new(), program);
                let descriptor = document.add_object(dictionary! {
                    "Type" => "FontDescriptor", "FontName" => "MadeUp", "Flags" => 32, key => program,
                });
                let widths: Vec<Object> = vec![500.into(); 95];
                let font = document.add_object(dictionary! {
                    "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "MadeUp",
                    "FirstChar" => 32, "LastChar" => 126, "Widths" => widths,
                    "Encoding" => "WinAnsiEncoding", "FontDescriptor" => descriptor,
                });
                let plain = helvetica(document);
                dictionary! { "Font" => dictionary! { "F1" => font, "F2" => plain } }
            },
        );
        let message = refusal(&pdf, |document| {
            drop_shows(document, 0, |show| show == 0);
        });
        assert!(message.contains(what), "{message}");

        let new = rebuild_fonts_after(&pdf, |document| {
            drop_shows(document, 0, |show| show < 2);
        })
        .expect("nothing draws with the font any more");
        let text = String::from_utf8_lossy(&new).into_owned();
        assert!(!text.contains("PROGRAM") && !text.contains("MadeUp"));
    }
}

#[test]
fn glyph_names_of_a_file_lead_to_the_right_letters() {
    let pdf = made_pdf(
        &["BT /F1 20 Tf 10 100 Td (Zebra) Tj 0 -40 Td (\\001\\002\\003k) Tj ET"],
        |document| {
            let mut font = windows_font(document);
            let names: Vec<Object> = vec![1.into(), "eacute".into(), "fi".into(), "uni0416".into()];
            let encoding = dictionary! {
                "BaseEncoding" => "WinAnsiEncoding", "Differences" => names,
            };
            let mut widths: Vec<Object> = vec![0.into(); 31];
            widths[..3].fill(556.into());
            widths.extend(array(document, &font, "Widths").clone());
            font.set("Encoding", encoding);
            font.set("FirstChar", 1);
            font.set("Widths", widths);
            one_font(document.add_object(font))
        },
    );
    let new = rebuilt(&pdf, |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    let document = load(&new);
    let texts = text_table(&data(&document, font(&document, 0, "F1"), "ToUnicode"));
    let texts: Vec<&str> = texts.values().map(String::as_str).collect();
    assert_eq!(texts, ["\u{e9}", "fi", "\u{416}", "k"]);
}

// ---------------------------------------------------------------------------
// Type 1 and CFF fonts
// ---------------------------------------------------------------------------

/// A font with a Type 1 program made by hand. Its own code table has A, B and
/// Z, and an accented e under 8. The program is changed by `change`.
fn type1_font(document: &mut Document, flags: i64, change: impl Fn(&mut Vec<u8>)) -> Dictionary {
    let mut program = repository_file("tests/fixtures/pdf-core/kept-fonts/made-up-type1.pfa");
    change(&mut program);
    let descriptor = descriptor(document, Vec::new(), flags);
    let program = document.add_object(Stream::new(Dictionary::new(), program));
    let changed = document.get_object_mut(descriptor);
    let changed = changed.and_then(Object::as_dict_mut).expect("a descriptor");
    changed.remove(b"FontFile2");
    changed.set("FontFile", program);
    let widths: Vec<Object> = vec![640.into(); 256];
    dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "MadeUp",
        "FirstChar" => 0, "LastChar" => 255, "Widths" => widths, "FontDescriptor" => descriptor,
    }
}

const TYPE1_TEXT: &str = "BT /F1 40 Tf 10 100 Td (Z) Tj 0 -50 Td (AB\\010A) Tj ET";

fn drop_first_show(document: &mut Document) {
    drop_shows(document, 0, |show| show == 0);
}

#[test]
fn a_type1_program_tells_its_letters_itself() {
    let pdf = made_pdf(&[TYPE1_TEXT], |document| {
        let font = type1_font(document, 4, |_| {});
        one_font(document.add_object(font))
    });
    let page = page_text(&pdf, &Default::default()).expect("read the page");
    assert_eq!(page.pages[0].text.trim(), "Z\nAB\u{e9}A");

    let new = rebuilt(&pdf, drop_first_show);
    let document = load(&new);
    assert_eq!(strings(&document, 0)[0].1, [1, 2, 3, 1]);
    let font = font(&document, 0, "F1");
    let texts = text_table(&data(&document, font, "ToUnicode"));
    let texts: Vec<&str> = texts.values().map(String::as_str).collect();
    assert_eq!(texts, ["A", "B", "\u{e9}"]);
    let program = data(
        &document,
        dict(&document, font, "FontDescriptor"),
        "FontFile",
    );
    // The accented letter is made of two more.
    let names = type1_glyph_names(&program);
    assert_eq!(names, [".notdef", "g1", "g2", "g3", "e", "acute"]);
    let page = page_text(&new, &Default::default()).expect("read the page");
    assert_eq!(page.pages[0].text.trim(), "AB\u{e9}A");
}

#[test]
fn letters_that_viewers_may_look_up_in_two_ways_are_refused() {
    // The program gives code 65 the letter B, the usual table the letter A.
    let swap = |program: &mut Vec<u8>| {
        let old = b"dup 65/A put dup 66 /B put";
        let place = program.windows(old.len()).position(|part| part == old);
        let place = place.expect("the code table");
        program[place..place + old.len()].copy_from_slice(b"dup 65/B put dup 66 /A put");
    };
    let made = |flags: i64, encoding: Option<Object>| {
        made_pdf(
            &["BT /F1 40 Tf 10 100 Td (Z) Tj 0 -50 Td (AB) Tj ET"],
            |document| {
                let mut font = type1_font(document, flags, swap);
                if let Some(encoding) = &encoding {
                    font.set("Encoding", encoding.clone());
                }
                one_font(document.add_object(font))
            },
        )
    };
    // A symbol font only has its own table, and an encoding wins.
    rebuilt(&made(4, None), drop_first_show);
    rebuilt(&made(32, Some("WinAnsiEncoding".into())), drop_first_show);
    let message = refusal(&made(32, None), drop_first_show);
    assert!(message.contains("disagree"), "{message}");
    // An encoding that names a letter which the program does not have.
    let names: Vec<Object> = vec![65.into(), "alpha".into()];
    let encoding = dictionary! { "Type" => "Encoding", "Differences" => names };
    let message = refusal(&made(4, Some(encoding.into())), drop_first_show);
    assert!(message.contains("no glyph"), "{message}");
}

#[test]
fn boxes_of_letters_come_from_cff_programs() {
    // The area covers the third line and reaches into the space above the
    // letters of the fourth, but not to the letters.
    let (left, bottom, right, top) = (40.0, 739.5, 200.0, 755.0);
    for kind in ["office-cff", "ghostscript-cid"] {
        let old = fixture(&format!("{kind}-a"));
        let new = rebuilt(&old, |document| {
            drop_shows(document, 0, |show| show == 4);
        });
        for pdf in [old, new] {
            let document = load(&pdf);
            let page = document
                .get_dictionary(page_id(&document, 0))
                .expect("page");
            let size = page.get(b"MediaBox").and_then(Object::as_array);
            let size: Vec<f64> = size
                .expect("a page size")
                .iter()
                .map(|value| value.as_float().expect("a number").into())
                .collect();
            let area = RedactArea {
                page_index: 0,
                left: left / size[2] * 100.0,
                top: (size[3] - top) / size[3] * 100.0,
                width: (right - left) / size[2] * 100.0,
                height: (top - bottom) / size[3] * 100.0,
            };
            let done = redact_pure(&pdf, &[area]).expect("remove an area");
            let text = &copied(&done.pdf)[0];
            assert!(!text.contains("7401"), "{kind}: {text}");
            assert!(text.contains("MariaKellerTotalduesoon"), "{kind}: {text}");
        }
    }
}

/// A composite font with the letters of ASCII under their Unicode numbers.
fn composite_font(document: &mut Document, encoding: &str, descendant: Dictionary) -> ObjectId {
    // The table must have the same code ranges as the encoding.
    let codes = match encoding.contains("UTF16") {
        true => "3 begincodespacerange <0000> <D7FF> <D800DC00> <DBFFDFFF> <E000> <FFFF>",
        false => "1 begincodespacerange <0000> <FFFF>",
    };
    let texts = "1 beginbfrange <0020> <007E> <0020> endbfrange";
    let texts = format!("{codes} endcodespacerange\n{texts}");
    let texts = stream(document, Dictionary::new(), &texts);
    let mut descendant = descendant;
    descendant.set("Type", "Font");
    descendant.set("Subtype", "CIDFontType2");
    descendant.set("BaseFont", "MadeUp");
    let descendant = document.add_object(descendant);
    document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "MadeUp", "Encoding" => encoding,
        "ToUnicode" => texts, "DescendantFonts" => vec![descendant.into()],
    })
}

fn collection(ordering: &str) -> Dictionary {
    dictionary! {
        "Registry" => Object::string_literal("Adobe"),
        "Ordering" => Object::string_literal(ordering), "Supplement" => 0,
    }
}

/// `text` as a string of two-byte codes.
fn wide(text: &str) -> String {
    let codes: String = text
        .chars()
        .map(|letter| format!("{:04X}", u32::from(letter)))
        .collect();
    format!("<{codes}>")
}

#[test]
fn vertical_text_and_glyph_maps_stay_right() {
    let content = format!(
        "BT /F1 20 Tf 50 180 Td {} Tj 60 0 Td {} Tj ET",
        wide("Zebra"),
        wide("kept")
    );
    let pdf = made_pdf(&[&content], |document| {
        let program = liberation_sans();
        let face = Face::parse(&program, 0).expect("parse the font");
        let map: Vec<u8> = (0..128u32)
            .flat_map(|code| {
                let glyph = char::from_u32(code).and_then(|letter| face.glyph_index(letter));
                glyph.map_or(0, |glyph| glyph.0).to_be_bytes()
            })
            .collect();
        let map = document.add_object(Stream::new(Dictionary::new(), map));
        // `e` goes further down and to the side, `p` and `t` less.
        let list: Vec<Object> = vec![
            101.into(),
            vec![(-1500).into(), 100.into(), 700.into()].into(),
            112.into(),
            116.into(),
            (-700).into(),
            300.into(),
            800.into(),
        ];
        let descendant = dictionary! {
            "CIDSystemInfo" => collection("Identity"), "CIDToGIDMap" => map, "DW" => 556,
            "DW2" => vec![850.into(), (-1100).into()], "W2" => list,
            "FontDescriptor" => descriptor(document, program.clone(), 4),
        };
        one_font(composite_font(document, "Identity-V", descendant))
    });
    let new = rebuilt(&pdf, |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    let document = load(&new);
    assert_eq!(strings(&document, 0)[0].1, [0, 1, 0, 2, 0, 3, 0, 4]);
    let descendant = &array(&document, font(&document, 0, "F1"), "DescendantFonts")[0];
    let descendant = follow(&document, descendant).as_dict().expect("a font");
    let listed = array(&document, descendant, "W2")[1]
        .as_array()
        .expect("a list");
    assert_eq!(listed.len(), 12);
    assert_eq!(listed[3..6], [(-1500).into(), 100.into(), 700.into()]);
}

#[test]
fn text_that_only_the_codes_of_a_composite_font_tell_is_kept_or_refused() {
    // The codes are the characters; a map leads to the glyphs.
    let made = |program: Vec<u8>| {
        let content = format!(
            "BT /F1 14 Tf 10 100 Td {} Tj 0 -20 Td {} Tj ET",
            wide("Zebra"),
            wide("12.5% (kept)")
        );
        made_pdf(&[&content], |document| {
            let source = liberation_sans();
            let face = Face::parse(&source, 0).expect("parse the font");
            let mut map = Vec::new();
            for code in 0..127u8 {
                let glyph = face.glyph_index(char::from(code)).unwrap_or(GlyphId(0));
                map.extend(glyph.0.to_be_bytes());
            }
            let map = document.add_object(Stream::new(Dictionary::new(), map));
            let descriptor = descriptor(document, program, 4);
            let descendant = dictionary! {
                "CIDSystemInfo" => collection("Identity"), "DW" => 600,
                "CIDToGIDMap" => map, "FontDescriptor" => descriptor,
            };
            let font = composite_font(document, "Identity-H", descendant);
            let object = document.get_object_mut(font).and_then(Object::as_dict_mut);
            object.expect("a font").remove(b"ToUnicode");
            one_font(font)
        })
    };
    let new = rebuilt(&made(liberation_sans()), drop_first_line);
    let document = load(&new);
    let texts = text_table(&data(&document, font(&document, 0, "F1"), "ToUnicode"));
    assert_eq!(texts.into_values().collect::<String>(), "12.5% (kept)");

    let without_table = with_character_tables(|_, _| false);
    let message = refusal(&made(without_table), drop_first_line);
    assert!(message.contains("text of a letter"), "{message}");
}

#[test]
fn composite_fonts_that_are_not_embedded_keep_public_codes() {
    let content = format!(
        "BT /F1 20 Tf 10 100 Td {} Tj {} Tj ET",
        wide("Zb"),
        wide("kept")
    );
    let pdf = made_pdf(&[&content], |document| {
        let widths: Vec<Object> = (0..200).map(|cid| (400 + cid).into()).collect();
        let descendant = dictionary! {
            "CIDSystemInfo" => collection("Japan1"), "DW" => 1000,
            "W" => vec![Object::Integer(1), widths.into()],
        };
        one_font(composite_font(document, "UniJIS-UTF16-H", descendant))
    });
    let new = rebuild_fonts_after(&pdf, |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    let document = load(&new.expect("write the font again"));
    assert_eq!(strings(&document, 0)[0].1, b"\0k\0e\0p\0t");
    let font = font(&document, 0, "F1");
    let texts = text_table(&data(&document, font, "ToUnicode"));
    let texts: String = texts.into_values().collect();
    assert_eq!(texts, "ekpt");
    let descendant = &array(&document, font, "DescendantFonts")[0];
    let descendant = follow(&document, descendant).as_dict().expect("a font");
    assert_eq!(array(&document, descendant, "W").len(), 8);
}

// ---------------------------------------------------------------------------
// Type 3 fonts
// ---------------------------------------------------------------------------

#[test]
fn type3_fonts_keep_the_drawn_glyphs_only() {
    let made = |dropped: &str| {
        let content = format!("BT /F1 20 Tf 10 100 Td ({dropped}) Tj 0 -40 Td (CAC) Tj ET");
        made_pdf(
            &[content.as_str(), "BT /F1 20 Tf 10 100 Td (DA) Tj ET"],
            |document| {
                let font = box_font(
                    document,
                    &[(400, 300), (300, 1700), (500, 500), (450, 200), (350, 1500)],
                );
                one_font(document.add_object(font))
            },
        )
    };
    let edit = |document: &mut Document| {
        drop_shows(document, 0, |show| show == 0);
    };
    let new = rebuilt(&made("ABBA"), edit);
    assert!(new == rebuilt(&made("CEDE"), edit), "the files differ");

    let document = load(&new);
    assert_eq!(strings(&document, 0)[0].1, [1, 2, 1]);
    assert_eq!(strings(&document, 1)[0].1, [3, 2]);
    let font = font(&document, 0, "F1");
    let glyphs = dict(&document, font, "CharProcs");
    let names: BTreeSet<&[u8]> = glyphs.iter().map(|(name, _)| name.as_slice()).collect();
    assert_eq!(names, BTreeSet::from([b"g1".as_slice(), b"g2", b"g3"]));
    assert_eq!(
        data(&document, glyphs, "g2"),
        b"400 0 0 0 400 300 d1 0 0 400 300 re f"
    );
    let bounds: Vec<Object> = vec![0.into(), 0.into(), 500.into(), 500.into()];
    assert_eq!(array(&document, font, "FontBBox"), &bounds);
    let texts = text_table(&data(&document, font, "ToUnicode"));
    assert_eq!(texts.values().collect::<Vec<_>>(), ["C", "A", "D"]);
}

#[test]
fn fonts_of_one_typeface_keep_the_box_that_all_of_them_start_with() {
    // Two fonts with other letters of one word. Readers take the height of the
    // word from code 0, which nothing draws.
    let content = "BT /F1 20 Tf 10 150 Td (AB) Tj /F2 20 Tf (B) Tj \
                   /F1 20 Tf 0 -50 Td (B) Tj /F2 20 Tf (A) Tj ET";
    let pdf = made_pdf(&[content], |document| {
        let mut font = |letters: &[(i64, i64)]| {
            let mut font = box_font(document, letters);
            let mut glyphs = dict(document, &font, "CharProcs").clone();
            let filler = "600 0 50 0 550 900 d1 50 0 500 900 re f";
            glyphs.set("g0", stream(document, Dictionary::new(), filler));
            let mut widths: Vec<Object> = vec![0.into(); 65];
            widths[0] = 600.into();
            widths.extend(array(document, &font, "Widths").clone());
            font.set("CharProcs", glyphs);
            font.set("FirstChar", 0);
            font.set("Widths", widths);
            let mut names: Vec<Object> = vec![0.into(), "g0".into()];
            names.extend([65.into(), "A".into(), "B".into()]);
            font.set("Encoding", dictionary! { "Differences" => names });
            document.add_object(font)
        };
        let fonts = [
            font(&[(400, 300), (300, 700)]),
            font(&[(500, 200), (100, 100)]),
        ];
        dictionary! { "Font" => dictionary! { "F1" => fonts[0], "F2" => fonts[1] } }
    });
    let new = rebuilt(&pdf, |document| {
        drop_shows(document, 0, |show| show < 2);
    });
    let document = load(&new);
    for (name, codes) in strings(&document, 0) {
        assert_eq!(codes, [1]);
        let font = font(&document, 0, &name);
        assert_eq!(array(&document, font, "Widths")[0], 600.into());
        let bounds: Vec<Object> = vec![0.into(), 0.into(), 550.into(), 900.into()];
        assert_eq!(array(&document, font, "FontBBox"), &bounds);
        assert_eq!(dict(&document, font, "CharProcs").len(), 2);
    }
}

#[test]
fn a_blank_code_32_without_a_text_stays_a_space() {
    let made = |space: &'static str| {
        made_pdf(
            &["BT /F1 20 Tf 10 100 Td (B) Tj 0 -40 Td (A A) Tj ET"],
            |document| {
                let mut font = box_font(document, &[(400, 300), (300, 700)]);
                let mut glyphs = dict(document, &font, "CharProcs").clone();
                glyphs.set("a32", stream(document, Dictionary::new(), space));
                let mut widths: Vec<Object> = vec![0.into(); 33];
                widths[0] = 250.into();
                widths.extend(array(document, &font, "Widths").clone());
                font.set("CharProcs", glyphs);
                font.set("FirstChar", 32);
                font.set("Widths", widths);
                let names: Vec<Object> =
                    vec![32.into(), "a32".into(), 65.into(), "A".into(), "B".into()];
                font.set("Encoding", dictionary! { "Differences" => names });
                one_font(document.add_object(font))
            },
        )
    };
    let edit = |document: &mut Document| {
        drop_shows(document, 0, |show| show == 0);
    };
    let new = load(&rebuilt(&made("250 0 0 0 0 0 d1"), edit));
    assert_eq!(strings(&new, 0)[0].1, b"\x01 \x01");
    let texts = text_table(&data(&new, font(&new, 0, "F1"), "ToUnicode"));
    assert_eq!(texts.get(&32).map(String::as_str), Some(" "));
    // The same code draws a letter in a font whose codes only count.
    let new = rebuild_fonts_after(&made("250 0 0 0 200 200 d1 0 0 200 200 re f"), edit);
    let new = load(&new.expect("write the font again"));
    assert_eq!(strings(&new, 0)[0].1, [1, 2, 1]);
}

#[test]
fn type3_glyphs_keep_their_own_resources_only() {
    let pdf = made_pdf(
        &["BT /F1 20 Tf 10 100 Td (BA) Tj 0 -40 Td (A) Tj ET"],
        |document| {
            let mut font = box_font(document, &[(400, 300), (300, 700)]);
            let glyphs = dictionary! {
                "A" => stream(document, Dictionary::new(), "400 0 d0 400 0 0 300 0 0 cm /PicA Do"),
                "B" => stream(document, Dictionary::new(), "300 0 d0 300 0 0 700 0 0 cm /PicB Do"),
            };
            let picture = |document: &mut Document, name: &str| {
                let dict = dictionary! {
                    "Type" => "XObject", "Subtype" => "Image", "Width" => 4, "Height" => 1,
                    "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
                };
                stream(document, dict, name)
            };
            let pictures = dictionary! {
                "PicA" => picture(document, "\u{1}AA\u{2}"),
                "PicB" => picture(document, "\u{1}BB\u{2}"),
            };
            font.set("CharProcs", glyphs);
            font.set("Resources", dictionary! { "XObject" => pictures });
            one_font(document.add_object(font))
        },
    );
    let new = rebuilt(&pdf, |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    let document = load(&new);
    let font = font(&document, 0, "F1");
    let pictures = dict(&document, dict(&document, font, "Resources"), "XObject");
    assert_eq!(pictures.len(), 1);
    assert_eq!(data(&document, pictures, "X1"), b"\x01AA\x02");
    let bounds: Vec<Object> = vec![0.into(), 0.into(), 400.into(), 300.into()];
    assert_eq!(array(&document, font, "FontBBox"), &bounds);
}

// ---------------------------------------------------------------------------
// Which fonts and which strings
// ---------------------------------------------------------------------------

#[test]
fn fonts_stay_as_they_are_until_they_or_a_copy_lose_a_letter() {
    // The other font has a program and a name of its own.
    let made = |name: &str, other: &str, dropped: &str| {
        let content = format!(
            "BT {dropped} 9 Tf 10 100 Td (Zebra) Tj /F1 9 Tf 0 -20 Td (kept) Tj \
             /F2 9 Tf 0 -20 Td (also) Tj ET"
        );
        let program = repository_file(&format!("packages/doc-yantra-fonts/fonts/{other}.ttf"));
        made_pdf(&[content], |document| {
            let first = windows_font(document);
            let mut second = first.clone();
            second.set("BaseFont", name);
            second.set("FontDescriptor", descriptor(document, program, 32));
            let [first, second] = [first, second].map(|font| document.add_object(font));
            dictionary! { "Font" => dictionary! { "F1" => first, "F2" => second } }
        })
    };
    let program = |document: &Document, name: &str| {
        let descriptor = dict(document, font(document, 0, name), "FontDescriptor");
        data(document, descriptor, "FontFile2")
    };
    let pdf = made("Other", "LiberationMono-Regular", "/F1");
    let document = load(&rebuilt(&pdf, |_| {}));
    assert_eq!(strings(&document, 0)[1].1, b"kept");
    assert!(program(&document, "F1") == liberation_sans());

    let document = load(&rebuilt(&pdf, drop_first_line));
    let shown = strings(&document, 0);
    assert_eq!(shown[0].1, [1, 2, 3, 4]);
    assert_eq!(shown[1], ("F2".to_string(), b"also".to_vec()));
    assert!(program(&document, &shown[0].0).len() < 100_000);
    let old = font(&load(&pdf), 0, "F2").clone();
    for key in [b"BaseFont".as_slice(), b"Encoding", b"Widths"] {
        assert_eq!(font(&document, 0, "F2").get(key).ok(), old.get(key).ok());
    }

    // The same name with another tag, or the same program, make a copy.
    for (name, other) in [
        ("ABCDEF+MadeUp", "LiberationMono-Regular"),
        ("Other", "LiberationSans-Regular"),
    ] {
        for dropped in ["/F1", "/F2"] {
            let new = rebuilt(&made(name, other, dropped), drop_first_line);
            let shown = strings(&load(&new), 0);
            assert_eq!(shown[0].1, [1, 2, 3, 4]);
            assert_eq!(shown[1].1, [1, 2, 3, 4]);
            assert!(new.len() < 100_000, "an old program is still there");
        }
    }
}

#[test]
fn a_font_that_shares_a_program_with_a_changed_one_changes_too() {
    let pdf = made_pdf(
        &["BT /F1 9 Tf 10 100 Td (Zebra) Tj 0 -20 Td (kept) Tj /F2 9 Tf (also) Tj ET"],
        |document| {
            let font = windows_font(document);
            let twin = document.add_object(font.clone());
            let font = document.add_object(font);
            dictionary! { "Font" => dictionary! { "F1" => font, "F2" => twin } }
        },
    );
    let new = rebuilt(&pdf, |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    let document = load(&new);
    let shown: Vec<Vec<u8>> = strings(&document, 0)
        .into_iter()
        .map(|(_, text)| text)
        .collect();
    assert_eq!(shown, [[1, 2, 3, 4], [1, 2, 3, 4]]);
    assert!(new.len() < 100_000, "the old program is still there");
}

#[test]
fn a_font_of_a_public_collection_can_stay_if_it_lost_nothing() {
    let first = "BT /F1 9 Tf 10 100 Td (Zebra) Tj 0 -20 Td (kept) Tj ET";
    let pdf = made_pdf(
        &[first, "BT /F2 9 Tf 10 100 Td <82A082A2> Tj <82A4> Tj ET"],
        |document| {
            let font = windows_font(document);
            let font = document.add_object(font);
            let descendant = document.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "CIDFontType0", "BaseFont" => "Ryumin-Light",
                "CIDSystemInfo" => collection("Japan1"), "DW" => 1000,
            });
            let public = document.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "Ryumin-Light-90ms-RKSJ-H",
                "Encoding" => "90ms-RKSJ-H", "DescendantFonts" => vec![descendant.into()],
            });
            dictionary! { "Font" => dictionary! { "F1" => font, "F2" => public } }
        },
    );
    let document = load(&rebuilt(&pdf, drop_first_line));
    assert_eq!(strings(&document, 0)[0].1, [1, 2, 3, 4]);
    assert_eq!(strings(&document, 1)[0].1, [0x82, 0xA0, 0x82, 0xA2]);
    let message = refusal(&pdf, |document| {
        drop_shows(document, 1, |show| show == 0);
    });
    assert!(message.contains("cannot be read"), "{message}");
}

/// Adds something that is not drawn but uses the shared fonts.
type Addition = fn(&mut Document);

#[test]
fn letters_of_content_that_nobody_sees_count_as_gone() {
    fn resources_of(document: &Document) -> Object {
        let page = document.get_dictionary(page_id(document, 0)).expect("page");
        page.get(b"Resources").expect("resources").clone()
    }
    fn form(document: &mut Document) -> ObjectId {
        let form = dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "Resources" => resources_of(document),
            "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        };
        stream(document, form, "BT /F1 9 Tf (Zebra) Tj ET")
    }
    let additions: [(&str, Addition); 4] = [
        ("an orphan page", |document| {
            let content = stream(document, Dictionary::new(), "BT /F1 9 Tf (Zebra) Tj ET");
            let resources = resources_of(document);
            document.add_object(dictionary! {
                "Type" => "Page", "Resources" => resources, "Contents" => content,
            });
        }),
        ("a template", |document| {
            let content = stream(document, Dictionary::new(), "BT /F1 9 Tf (Zebra) Tj ET");
            let resources = resources_of(document);
            document.add_object(dictionary! {
                "Type" => "Template", "Resources" => resources, "Contents" => content,
            });
        }),
        ("an undrawn form", |document| {
            form(document);
        }),
        (
            "an appearance of a comment that is on no page",
            |document| {
                let appearance = form(document);
                document.add_object(dictionary! {
                    "Type" => "Annot", "Subtype" => "Widget",
                    "AP" => dictionary! { "D" => dictionary! { "Off" => appearance } },
                });
            },
        ),
    ];
    let pdf = made_pdf(&["BT /F1 9 Tf 10 100 Td (kept) Tj ET"], |document| {
        let font = windows_font(document);
        one_font(document.add_object(font))
    });
    for (what, add) in additions {
        let mut document = load(&pdf);
        add(&mut document);
        let with_addition = saved(&mut document);
        // A redaction counts them before it takes such content away.
        let corner = RedactArea {
            page_index: 0,
            left: 0.0,
            top: 0.0,
            width: 1.0,
            height: 1.0,
        };
        let redacted = redact_pure(&with_addition, &[corner]).expect("redact a corner");
        for new in [rebuilt(&with_addition, |_| {}), redacted.pdf] {
            assert_eq!(strings(&load(&new), 0)[0].1, [1, 2, 3, 4], "{what}");
            assert!(
                new.len() < 100_000,
                "{what}: the old program is still there"
            );
        }
    }
    // Every state of an appearance on a page may be shown, so its codes stay.
    let mut document = load(&pdf);
    let appearance = form(&mut document);
    let comment = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget",
        "Rect" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "AP" => dictionary! { "N" => dictionary! { "Off" => appearance } }, "AS" => "On",
    });
    let page = page_id(&document, 0);
    let page = document.get_object_mut(page).and_then(Object::as_dict_mut);
    page.expect("page").set("Annots", vec![comment.into()]);
    let new = rebuilt(&saved(&mut document), |_| {});
    assert_eq!(strings(&load(&new), 0)[0].1, b"kept");
}

#[test]
fn the_font_of_a_string_is_found_through_streams_and_forms() {
    let pdf = made_pdf(
        &[
            "BT /F1 9 Tf 10 100 Td (Zebra) Tj ET",
            "BT /F1 9 Tf 10 100 Td",
            "/F1 9 Tf q /F2 9 Tf Q BT 10 100 Td (after) Tj ET /X1 Do",
        ],
        |document| {
            let font = windows_font(document);
            let font = document.add_object(font);
            let plain = helvetica(document);
            // A form without a font of its own draws with that of the page.
            let form = dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 400.into(), 200.into()],
            };
            let form = stream(document, form, "BT 10 50 Td (inherited) Tj ET");
            dictionary! {
                "Font" => dictionary! { "F1" => font, "F2" => plain },
                "XObject" => dictionary! { "X1" => form },
            }
        },
    );
    // The second page goes on in a second stream.
    let mut document = load(&pdf);
    let second = stream(&mut document, Dictionary::new(), "(carried) Tj ET");
    let page = page_id(&document, 1);
    let page = document.get_object_mut(page).and_then(Object::as_dict_mut);
    let page = page.expect("page");
    let first = page.get(b"Contents").expect("contents").clone();
    page.set("Contents", vec![first, second.into()]);
    let pdf = saved(&mut document);

    let new = rebuilt(&pdf, |document| {
        drop_shows(document, 0, |_| true);
    });
    assert!(new.len() < 100_000, "the old program is still there");
    assert_eq!(copied(&new), ["", "carried", "afterinherited"]);
}

#[test]
fn content_can_go_on_in_another_stream_between_any_two_operands() {
    let content = "BT /F1 9 Tf 10 100 Td [ (some) -900 (words) ] TJ /F2 9 Tf (more) Tj ET";
    let words: Vec<&str> = content.split(' ').collect();
    let first = "BT /F1 9 Tf 10 150 Td (Zebra) Tj ET";
    let pdf = made_pdf(&[first, content], |document| {
        let mut fonts = Dictionary::new();
        for (name, base) in [("F1", "First"), ("F2", "Second")] {
            let mut font = windows_font(document);
            font.set("BaseFont", base);
            fonts.set(name, document.add_object(font));
        }
        dictionary! { "Font" => fonts }
    });
    for cut in 1..words.len() {
        let mut document = load(&pdf);
        let (before, after) = words.split_at(cut);
        let parts = [before, after]
            .map(|part| stream(&mut document, Dictionary::new(), &part.join(" ")).into());
        let page = page_id(&document, 1);
        let page = document.get_object_mut(page).and_then(Object::as_dict_mut);
        page.expect("page").set("Contents", parts.to_vec());
        let new = rebuilt(&saved(&mut document), drop_first_line);
        assert_eq!(copied(&new)[1], "somewordsmore", "{before:?}");
        let read = page_text(&new, &Default::default()).expect("read the page");
        assert!(read.pages[1].failure.is_none(), "{before:?}");
    }
}

#[test]
fn property_lists_do_not_hide_strings() {
    let pdf = made_pdf(
        &[
            "BT /F1 9 Tf 10 100 Td (Zebra) Tj ET",
            "/Span <</ActualText (over 100 >% of it)>> BDC BT /F1 9 Tf 10 100 Td (words) Tj ET EMC",
            "/Span <</MCID 0/A <</B <41>>>>> BDC BT /F1 9 Tf 10 100 Td (words) Tj ET EMC",
        ],
        |document| {
            let font = windows_font(document);
            one_font(document.add_object(font))
        },
    );
    let document = load(&rebuilt(&pdf, |document| {
        drop_shows(document, 0, |_| true);
    }));
    for page in 1..3 {
        assert_eq!(strings(&document, page)[0].1, [1, 2, 3, 4, 5]);
    }
}

#[test]
fn a_font_that_a_graphics_state_selects_is_refused() {
    let pdf = made_pdf(
        &[
            "BT /F1 9 Tf 10 100 Td (Zebra) Tj ET",
            "/G1 gs BT 10 100 Td (by state) Tj ET",
        ],
        |document| {
            let font = windows_font(document);
            let font = document.add_object(font);
            let state = dictionary! { "Font" => vec![font.into(), 9.into()] };
            dictionary! {
                "Font" => dictionary! { "F1" => font },
                "ExtGState" => dictionary! { "G1" => state },
            }
        },
    );
    let message = refusal(&pdf, |document| {
        drop_shows(document, 0, |_| true);
    });
    assert!(message.contains("graphics state"), "{message}");
}

#[test]
fn strings_that_two_fonts_share_are_refused() {
    let form_page = "/F1 9 Tf /X1 Do";
    let pdf = made_pdf(
        &[
            "BT /F1 9 Tf 10 100 Td (Zebra) Tj ET",
            form_page,
            "/F2 9 Tf /X1 Do",
        ],
        |document| {
            let font = windows_font(document);
            let font = document.add_object(font);
            let plain = helvetica(document);
            let form = dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 400.into(), 200.into()],
            };
            let form = stream(document, form, "BT 10 50 Td (inherited) Tj ET");
            dictionary! {
                "Font" => dictionary! { "F1" => font, "F2" => plain },
                "XObject" => dictionary! { "X1" => form },
            }
        },
    );
    let message = refusal(&pdf, |document| {
        drop_shows(document, 0, |_| true);
    });
    assert!(message.contains("another font"), "{message}");
}

#[test]
fn a_form_can_be_drawn_with_another_spacing_and_scale() {
    let pages = [
        "BT /F1 9 Tf 10 100 Td (Zebra) Tj ET",
        "/X1 Do",
        "2 Tc 50 Tz 3 TL /X1 Do",
    ];
    let pdf = with_form(&made_pdf(&pages, windows_fonts), "X1", |document| {
        let page = document.get_dictionary(page_id(document, 0)).expect("page");
        let mut dict = form_dict(400, 200);
        dict.set(
            "Resources",
            page.get(b"Resources").expect("resources").clone(),
        );
        stream(document, dict, "BT /F1 9 Tf 10 50 Td (in both) Tj ET")
    });
    let new = rebuilt(&pdf, drop_first_line);
    assert_eq!(copied(&new)[1..], ["inboth", "inboth"]);
}

#[test]
fn a_font_that_unreadable_content_may_use_is_refused() {
    let pdf = made_pdf(
        &[
            "BT /F1 9 Tf 10 100 Td (Zebra) Tj 0 -20 Td (kept) Tj ET",
            "(broken",
        ],
        |document| {
            let font = windows_font(document);
            one_font(document.add_object(font))
        },
    );
    let message = refusal(&pdf, |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    assert!(message.contains("cannot be read"), "{message}");
    // It does not matter while no font lost anything.
    rebuild_fonts_after(&pdf, |_| {}).expect("nothing changed");
}

#[test]
fn form_fields_get_a_font_that_can_write_new_text() {
    let pdf = made_pdf(
        &["BT /F1 9 Tf 10 100 Td (Zebra) Tj 0 -20 Td (kept) Tj ET"],
        |document| {
            let font = windows_font(document);
            one_font(document.add_object(font))
        },
    );
    let mut document = load(&pdf);
    let mut fonts = fonts(&document, 0).clone();
    // A copy that nothing draws, and a font for check marks.
    let copy = dict(&document, &fonts, "F1").clone();
    fonts.set("F2", document.add_object(copy));
    let marks = document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "ZapfDingbats",
    });
    fonts.set("F3", marks);
    let field = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
        "T" => Object::string_literal("name"),
        "Rect" => vec![200.into(), 50.into(), 300.into(), 70.into()],
        "DA" => Object::string_literal("/F1 9 Tf 0 g"),
    });
    let page = page_id(&document, 0);
    let page = document.get_object_mut(page).and_then(Object::as_dict_mut);
    page.expect("page").set("Annots", vec![field.into()]);
    let form =
        dictionary! { "Fields" => vec![field.into()], "DR" => dictionary! { "Font" => fonts } };
    document
        .catalog_mut()
        .expect("catalog")
        .set("AcroForm", form);
    let new = rebuilt(&saved(&mut document), |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    let document = load(&new);
    let form = dict(&document, document.catalog().expect("catalog"), "AcroForm");
    let fonts = dict(&document, dict(&document, form, "DR"), "Font");
    for (font, expected) in [
        ("F1", "Helvetica"),
        ("F2", "Helvetica"),
        ("F3", "ZapfDingbats"),
    ] {
        let name = dict(&document, fonts, font).get(b"BaseFont");
        let name = name.and_then(Object::as_name).ok();
        assert_eq!(name, Some(expected.as_bytes()), "{font}");
    }
    assert!(new.len() < 100_000, "the old program is still there");
}

#[test]
fn spaced_one_byte_codes_of_a_composite_font_are_refused() {
    let made = |spacing: &str| {
        let content = format!("BT /F1 9 Tf {spacing} Tw 10 100 Td <5A> Tj 0 -20 Td <6B2074> Tj ET");
        made_pdf(&[&content], |document| {
            let map = "/CMapName /Own def 1 begincodespacerange <00> <FF> endcodespacerange\n\
                       1 begincidrange <00> <FF> 0 endcidrange";
            let map = stream(
                document,
                dictionary! { "Type" => "CMap", "CMapName" => "Own" },
                map,
            );
            let texts = "1 begincodespacerange <00> <FF> endcodespacerange\n\
                         1 beginbfrange <20> <7E> <0020> endbfrange";
            let texts = stream(document, Dictionary::new(), texts);
            let descriptor = descriptor(document, liberation_sans(), 4);
            let descendant = document.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "MadeUp",
                "CIDSystemInfo" => dictionary! {
                    "Registry" => Object::string_literal("Adobe"),
                    "Ordering" => Object::string_literal("Identity"), "Supplement" => 0,
                },
                "CIDToGIDMap" => "Identity", "DW" => 600,
                "FontDescriptor" => descriptor,
            });
            one_font(document.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "MadeUp", "Encoding" => map,
                "ToUnicode" => texts, "DescendantFonts" => vec![descendant.into()],
            }))
        })
    };
    let edit = |document: &mut Document| {
        drop_shows(document, 0, |show| show == 0);
    };
    let new = rebuilt(&made("0"), edit);
    assert_eq!(strings(&load(&new), 0)[0].1, [0, 1, 0, 2, 0, 3]);
    let message = refusal(&made("4"), edit);
    assert!(message.contains("word spacing"), "{message}");
}

#[test]
fn a_font_that_is_gone_does_not_change_the_names_of_the_others() {
    let made = |dropped: &str| {
        let content = format!("BT 10 100 Td {dropped} Tj /F2 9 Tf 0 -20 Td (kept) Tj ET");
        made_pdf(&[&content], |document| {
            let mut first = windows_font(document);
            first.set("BaseFont", "BAAAAA+First");
            let mut second = windows_font(document);
            second.set("BaseFont", "CAAAAA+Second");
            let first = document.add_object(first);
            let second = document.add_object(second);
            dictionary! { "Font" => dictionary! { "F1" => first, "F2" => second } }
        })
    };
    for dropped in ["/F1 9 Tf (gone)", "/F2 9 Tf (gone)"] {
        let new = rebuilt(&made(dropped), |document| {
            drop_shows(document, 0, |show| show == 0);
        });
        let document = load(&new);
        let (font_name, _) = &strings(&document, 0)[0];
        let name = font(&document, 0, font_name).get(b"BaseFont");
        let name = name.and_then(Object::as_name).expect("a name");
        assert_eq!(name, b"AAAAAA+Second");
    }
}

// ---------------------------------------------------------------------------
// Where viewers find text and fonts
// ---------------------------------------------------------------------------

/// The shared fonts of the pages: F1 is Liberation Sans.
fn windows_fonts(document: &mut Document) -> Dictionary {
    let font = windows_font(document);
    one_font(document.add_object(font))
}

/// Adds a form to the resources of all pages and returns the file.
fn with_form(pdf: &[u8], name: &str, form: impl FnOnce(&mut Document) -> ObjectId) -> Vec<u8> {
    let mut document = load(pdf);
    let form = form(&mut document);
    let page = document.get_dictionary(page_id(&document, 0));
    let resources = page.expect("page").get(b"Resources").expect("resources");
    let resources = resources.as_reference().expect("a reference");
    let mut changed = document.get_dictionary(resources).expect("dict").clone();
    let mut forms = Dictionary::new();
    forms.set(name, form);
    changed.set("XObject", forms);
    document.objects.insert(resources, changed.into());
    saved(&mut document)
}

/// Adds an annotation with this appearance to the first page.
fn with_annotation(pdf: &[u8], dict: Dictionary, content: &str) -> Vec<u8> {
    let mut document = load(pdf);
    let appearance = stream(&mut document, dict, content);
    let annotation = document.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FreeText", "F" => 4,
        "Rect" => vec![10.into(), 20.into(), 210.into(), 60.into()],
        "AP" => dictionary! { "N" => appearance },
    });
    let page = page_id(&document, 0);
    let page = document.get_object_mut(page).and_then(Object::as_dict_mut);
    page.expect("page").set("Annots", vec![annotation.into()]);
    saved(&mut document)
}

/// What a form or an appearance needs, without `/Resources`.
fn form_dict(width: i64, height: i64) -> Dictionary {
    dictionary! {
        "Type" => "XObject", "Subtype" => "Form",
        "BBox" => vec![0.into(), 0.into(), width.into(), height.into()],
    }
}

const FIRST_LINE: &str = "BT /F1 9 Tf 10 150 Td (Zebra) Tj 0 -20 Td (kept) Tj ET";

/// The visible text of the first page, drawn letters only.
fn looks_the_same_without_the_first_line(pdf: &[u8]) -> Vec<u8> {
    let new = rebuilt(pdf, drop_first_line);
    assert!(new.len() < 100_000, "the old program is still there");
    new
}

#[test]
fn forms_and_comments_without_a_font_use_that_of_the_page() {
    let plain = made_pdf(&[format!("{FIRST_LINE} /X1 Do")], windows_fonts);
    let words = "BT /F1 9 Tf 10 10 Td (borrowed words) Tj ET";
    let others = [
        None,
        Some(Dictionary::new()),
        Some(dictionary! { "ProcSet" => vec!["PDF".into(), "Text".into()] }),
    ];
    for resources in others {
        let mut dict = form_dict(200, 40);
        if let Some(resources) = resources {
            dict.set("Resources", resources);
        }
        let pdf = with_form(&plain, "X1", |document| {
            stream(document, dict.clone(), words)
        });
        let new = looks_the_same_without_the_first_line(&pdf);
        assert_eq!(copied(&new), ["keptborrowedwords"]);
        let read = page_text(&new, &Default::default()).expect("read the page");
        assert!(
            read.pages[0].failure.is_none(),
            "{:?}",
            read.pages[0].failure
        );

        looks_the_same_without_the_first_line(&with_annotation(&plain, dict, words));
    }
}

#[test]
fn text_with_a_font_that_only_some_viewers_find_is_refused() {
    // The form lists fonts, but not this one. Some viewers then look further.
    let plain = made_pdf(&[format!("{FIRST_LINE} /X1 Do")], windows_fonts);
    let pdf = with_form(&plain, "X1", |document| {
        let mut dict = form_dict(200, 40);
        let other = helvetica(document);
        let fonts = dictionary! { "F2" => other };
        dict.set("Resources", dictionary! { "Font" => fonts });
        stream(document, dict, "BT /F1 9 Tf 10 10 Td (words) Tj ET")
    });
    let message = refusal(&pdf, drop_first_line);
    assert!(message.contains("viewers"), "{message}");
    // A pattern that has no fonts.
    let content = format!("{FIRST_LINE} /Pattern cs /P1 scn 9 9 90 90 re f");
    let pdf = made_pdf(&[content], |document| {
        let mut pattern = form_dict(100, 30);
        for (key, value) in [("PatternType", 1), ("PaintType", 1), ("TilingType", 1)] {
            pattern.set(key, value);
        }
        pattern.set("XStep", 100);
        pattern.set("YStep", 30);
        pattern.set("Resources", Dictionary::new());
        pattern.remove(b"Subtype");
        let pattern = stream(document, pattern, "BT /F1 9 Tf 10 10 Td (tile) Tj ET");
        let mut resources = windows_fonts(document);
        resources.set("Pattern", dictionary! { "P1" => pattern });
        resources
    });
    let message = refusal(&pdf, drop_first_line);
    assert!(message.contains("viewers"), "{message}");
    // A font that no viewer finds is not one of the file.
    let pdf = with_form(&plain, "X1", |document| {
        let mut dict = form_dict(200, 40);
        dict.set("Resources", Dictionary::new());
        stream(document, dict, "BT /F9 9 Tf 10 10 Td (words) Tj ET")
    });
    let new = rebuilt(&pdf, drop_first_line);
    assert_eq!(copied(&new), ["keptwords"]);
}

#[test]
fn appearances_count_without_a_subtype() {
    let plain = made_pdf(&[FIRST_LINE], windows_fonts);
    let mut dict = form_dict(200, 40);
    dict.remove(b"Subtype");
    let document = load(&plain);
    dict.set("Resources", {
        let page = document
            .get_dictionary(page_id(&document, 0))
            .expect("page");
        page.get(b"Resources").expect("resources").clone()
    });
    let words = "BT /F1 9 Tf 10 10 Td (note words) Tj ET";
    looks_the_same_without_the_first_line(&with_annotation(&plain, dict, words));
}

#[test]
fn text_after_an_inline_picture_is_read() {
    let raw: Vec<u8> = [10u8, 200].repeat(8);
    let mut flate = Stream::new(Dictionary::new(), [10u8, 200].repeat(400));
    flate.compress().expect("pack");
    let hex: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
    let with_end = [&[0, b' ', b'E', b'I', b' ', b'(', b'a'][..], &raw[7..]].concat();
    let pictures: [(&str, &str, Vec<u8>); 9] = [
        ("/W 4 /H 4 /CS /G", "\n", raw.clone()),
        ("/W 4 /H 4 /CS /G", "", raw.clone()),
        (
            "/Width 4 /Height 4 /ColorSpace /DeviceGray",
            "",
            raw.clone(),
        ),
        ("/W 4 /H 4 /CS /G", "\n", with_end),
        (
            "/W 4 /H 4 /CS /G /F /AHx",
            "",
            [hex.as_bytes(), b">"].concat(),
        ),
        (
            "/W 4 /H 4 /CS /G /F [/AHx]",
            " ",
            [hex.as_bytes(), b">"].concat(),
        ),
        ("/W 4 /H 1 /CS /G /F /A85", "", b"zEI z~>".to_vec()),
        ("/W 40 /H 20 /CS /G /F /Fl", "", flate.content.clone()),
        (
            "/W 4 /H 4 /CS /G /F /RL",
            "",
            [&[15][..], &raw, &[128]].concat(),
        ),
    ];
    for (dict, before_end, picture) in pictures {
        let content = [
            format!("{FIRST_LINE} q 20 0 0 20 50 60 cm BI {dict} /BPC 8 ID ").as_bytes(),
            &picture,
            before_end.as_bytes(),
            b"EI Q BT /F1 9 Tf 10 10 Td (words after it) Tj ET",
        ]
        .concat();
        let pdf = made_pdf(&[FIRST_LINE.as_bytes(), &content], windows_fonts);
        let new = looks_the_same_without_the_first_line(&pdf);
        let after = &copied(&new)[1];
        assert!(
            after.ends_with("wordsafterit"),
            "{dict} {before_end:?}: {after}"
        );
    }
    let endless = format!("{FIRST_LINE} BI /W 9 /H 9 /BPC 8 /CS /G ID abc BT (words) Tj ET");
    let pdf = made_pdf(&[FIRST_LINE, &endless], windows_fonts);
    let message = refusal(&pdf, drop_first_line);
    assert!(message.contains("cannot be read"), "{message}");
}

#[test]
fn every_font_has_a_name_of_its_own_in_the_whole_file() {
    // A viewer that sees the same name and size again may keep the old font.
    let pdf = made_pdf(
        &[format!("{FIRST_LINE} /X1 Do"), FIRST_LINE.into()],
        windows_fonts,
    );
    let pdf = with_form(&pdf, "X1", |document| {
        let mut dict = form_dict(200, 40);
        let mut font = windows_font(document);
        font.set("BaseFont", "Other");
        let font = document.add_object(font);
        dict.set("Resources", one_font(font));
        stream(document, dict, "BT /F1 9 Tf 10 10 Td (other) Tj ET")
    });
    let new = looks_the_same_without_the_first_line(&pdf);
    let document = load(&new);
    let mut names: BTreeMap<Vec<u8>, BTreeSet<ObjectId>> = BTreeMap::new();
    for object in document.objects.values() {
        let holder = match object {
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => &stream.dict,
            _ => continue,
        };
        let resources = holder.get(b"Resources").and_then(Object::as_dict);
        let Ok(fonts) = resources.and_then(|dict| dict.get(b"Font")?.as_dict()) else {
            continue;
        };
        for (name, font) in fonts.iter() {
            let font = font.as_reference().expect("a font object");
            names.entry(name.clone()).or_default().insert(font);
        }
    }
    assert_eq!(names.len(), 2);
    assert!(names.values().all(|fonts| fonts.len() == 1), "{names:?}");
}

#[test]
fn fonts_of_the_viewer_need_no_widths() {
    // The names of the codes in the fields of a form.
    let names: Vec<Object> = vec![
        24.into(),
        "breve".into(),
        "caron".into(),
        39.into(),
        "quotesingle".into(),
        96.into(),
        "grave".into(),
        128.into(),
        "bullet".into(),
        "dagger".into(),
        160.into(),
        "Euro".into(),
    ];
    let differences = dictionary! { "Type" => "Encoding", "Differences" => names.clone() };
    let mut with_base = differences.clone();
    with_base.set("BaseEncoding", "WinAnsiEncoding");
    let fonts: [(&str, &str, Object); 4] = [
        ("Type1", "Helvetica", differences.into()),
        ("Type1", "Helvetica", with_base.into()),
        ("Type1", "Helvetica", "MacRomanEncoding".into()),
        ("TrueType", "ArialMT", "WinAnsiEncoding".into()),
    ];
    for (kind, name, encoding) in fonts {
        let plain = made_pdf(&[FIRST_LINE], windows_fonts);
        let mut document = load(&plain);
        let font = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => kind, "BaseFont" => name, "Encoding" => encoding,
        });
        let mut dict = form_dict(200, 40);
        dict.set("Resources", one_font(font));
        let words = "/Tx BMC BT /F1 9 Tf 10 10 Td (field words) Tj ET EMC";
        let pdf = with_annotation(&saved(&mut document), dict, words);
        looks_the_same_without_the_first_line(&pdf);
    }
}

// ---------------------------------------------------------------------------
// Files made to break or stall a reader
// ---------------------------------------------------------------------------

/// Runs with the small stack that the WebAssembly build has.
fn with_small_stack<T: Send>(run: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn_scoped(scope, run)
            .expect("start a thread")
            .join()
            .expect("no panic")
    })
}

#[test]
fn deeply_nested_forms_are_refused() {
    let made = |levels: usize| {
        made_pdf(
            &["BT /F1 9 Tf 10 100 Td (Zebra) Tj ET /X1 Do"],
            |document| {
                let font = windows_font(document);
                let fonts = one_font(document.add_object(font));
                let form =
                    |document: &mut Document, mut resources: Dictionary, inner, content: &str| {
                        if let Some(inner) = inner {
                            resources
                                .set("XObject", dictionary! { "X1" => Object::Reference(inner) });
                        }
                        let form = dictionary! {
                            "Type" => "XObject", "Subtype" => "Form", "Resources" => resources,
                            "BBox" => vec![0.into(), 0.into(), 400.into(), 200.into()],
                        };
                        stream(document, form, content)
                    };
                let text = "BT /F1 9 Tf 10 50 Td (inner) Tj ET";
                let mut inner = form(document, fonts.clone(), None, text);
                for _ in 1..levels {
                    inner = form(document, Dictionary::new(), Some(inner), "/X1 Do /X1 Do");
                }
                let mut resources = fonts;
                resources.set("XObject", dictionary! { "X1" => inner });
                resources
            },
        )
    };
    let edit = |document: &mut Document| {
        drop_shows(document, 0, |_| true);
    };
    // Every level draws the next one twice, so this is 512 times the text.
    rebuild_fonts_after(&made(10), edit).expect("ten levels are fine");
    let deep = made(2_000);
    let message = with_small_stack(|| refusal(&deep, edit));
    assert!(message.contains("cannot be read"), "{message}");
}

/// Everything `edit` leaves is refused as too much work.
fn assert_limited(pdf: &[u8]) {
    let error = rebuild_fonts_after(pdf, |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    let error = error.expect_err("a limit");
    assert_eq!(error.stable_code(), "resource_limit", "{error}");
}

#[test]
fn work_that_many_fonts_repeat_is_limited() {
    // A small file: 100 fonts share a program that unpacks to 50 MB.
    let many_fonts = |document: &mut Document, count: usize, program: Stream| {
        let mut font = windows_font(document);
        let program = document.add_object(program);
        let mut descriptor = dict(document, &font, "FontDescriptor").clone();
        descriptor.set("FontFile2", program);
        font.set("FontDescriptor", descriptor);
        let font = document.add_object(font);
        let mut fonts = Dictionary::new();
        for number in 0..count {
            let font = document.get_dictionary(font).expect("a font").clone();
            fonts.set(format!("F{number}"), document.add_object(font));
        }
        dictionary! { "Font" => fonts }
    };
    let content: String = (0..100)
        .map(|number| format!("BT /F{number} 9 Tf 10 100 Td (Zebra) Tj (kept) Tj ET\n"))
        .collect();
    let mut program = liberation_sans();
    program.resize(50_000_000, 0);
    let mut bomb = Stream::new(Dictionary::new(), program);
    bomb.compress().expect("pack the program");
    assert!(bomb.content.len() < 400_000);
    assert_limited(&made_pdf(&[&content], |document| {
        many_fonts(document, 100, bomb)
    }));

    // 2,000 broken pages that all may use 2,000 fonts.
    let mut contents = vec!["BT /F1 9 Tf (Zebra) Tj (kept) Tj ET"];
    contents.resize(2_000, "(broken");
    assert_limited(&made_pdf(&contents, |document| {
        many_fonts(document, 2_000, Stream::new(Dictionary::new(), Vec::new()))
    }));
}

#[test]
fn changes_of_the_font_are_limited() {
    let changes = "/F1 1 Tf()Tj/F2 1 Tf()Tj ".repeat(1_100_000);
    let content = format!("BT /F1 9 Tf (Zebra) Tj (kept) Tj {changes}");
    assert_limited(&made_pdf(&[&content], |document| {
        let font = windows_font(document);
        let font = document.add_object(font);
        let plain = helvetica(document);
        dictionary! { "Font" => dictionary! { "F1" => font, "F2" => plain } }
    }));
}

/// A TrueType font whose glyph 1 is a triangle and whose glyph `n` is made of
/// `parts(n)` copies of glyph `n - 1`.
fn nested_glyphs(count: u16, parts: impl Fn(u16) -> usize) -> Vec<u8> {
    hinted_glyphs(count, 0, parts)
}

/// [`nested_glyphs`] with so many bytes of hinting in the triangle.
fn hinted_glyphs(count: u16, hinting: i16, parts: impl Fn(u16) -> usize) -> Vec<u8> {
    let shorts = |values: &[i16]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_be_bytes())
            .collect()
    };
    let (mut glyf, mut loca, mut metrics) = (Vec::new(), Vec::new(), Vec::new());
    for glyph in 0..count {
        loca.extend((glyf.len() as u32).to_be_bytes());
        metrics.extend(shorts(&[500, 0]));
        if glyph == 1 {
            glyf.extend(shorts(&[1, 0, 0, 100, 100, 2, hinting]));
            glyf.resize(glyf.len() + hinting as usize, 0x4F);
            glyf.extend([1, 1, 1]);
            glyf.extend(shorts(&[0, 100, -50, 0, 0, 100]));
            glyf.push(0);
        } else if glyph > 1 {
            glyf.extend(shorts(&[-1, 0, 0, 100, 100]));
            let parts = parts(glyph);
            for part in 0..parts {
                let more = if part + 1 < parts { 0x20 } else { 0 };
                glyf.extend(shorts(&[0x2 | more, glyph as i16 - 1, 0]));
            }
        }
    }
    loca.extend((glyf.len() as u32).to_be_bytes());
    let mut head = vec![0; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[12..16].copy_from_slice(&[0x5F, 0x0F, 0x3C, 0xF5]);
    head[50..52].copy_from_slice(&1u16.to_be_bytes());
    let mut hhea = vec![0; 36];
    hhea[..4].copy_from_slice(&[0, 1, 0, 0]);
    hhea[4..8].copy_from_slice(&shorts(&[800, -200]));
    hhea[34..].copy_from_slice(&count.to_be_bytes());
    let mut maxp = vec![0; 32];
    maxp[..4].copy_from_slice(&[0, 1, 0, 0]);
    maxp[4..6].copy_from_slice(&count.to_be_bytes());

    let tables: [(&[u8; 4], Vec<u8>); 6] = [
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", metrics),
        (b"loca", loca),
        (b"maxp", maxp),
    ];
    let mut out = vec![0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0];
    let mut offset = 12 + tables.len() * 16;
    for (tag, table) in &tables {
        out.extend(*tag);
        for value in [0, offset as u32, table.len() as u32] {
            out.extend(value.to_be_bytes());
        }
        offset += table.len();
    }
    for (_, table) in tables {
        out.extend(table);
    }
    out
}

/// A composite font without a program, whose codes are all two bytes long.
fn wide_font(document: &mut Document, texts: Option<ObjectId>) -> ObjectId {
    let descendant = document.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "MadeUp",
        "CIDSystemInfo" => collection("Identity"), "DW" => 600,
    });
    let mut font = dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "MadeUp",
        "Encoding" => "Identity-H", "DescendantFonts" => vec![descendant.into()],
    };
    if let Some(texts) = texts {
        font.set("ToUnicode", texts);
    }
    document.add_object(font)
}

#[test]
fn lists_of_codes_and_texts_are_limited() {
    // One long string in a form that 200 fonts draw.
    let codes: String = (1..60_000).map(|code| format!("{code:04X}")).collect();
    let many = |document: &mut Document, texts: Option<ObjectId>| {
        let mut fonts = Dictionary::new();
        fonts.set("F1", helvetica(document));
        for number in 2..202 {
            fonts.set(format!("F{number}"), wide_font(document, texts));
        }
        dictionary! { "Font" => fonts }
    };
    let uses: String = (2..202)
        .map(|number| format!("/F{number} 1 Tf /X1 Do "))
        .collect();
    let content = format!("BT /F1 9 Tf (Zebra) Tj (kept) Tj ET {uses}");
    let pdf = made_pdf(&[content], |document| many(document, None));
    assert_limited(&with_form(&pdf, "X1", |document| {
        stream(document, form_dict(9, 9), &format!("BT <{codes}> Tj ET"))
    }));

    // 200 fonts whose table lists every code, inside marked content.
    let uses: String = (2..202)
        .map(|number| format!("/F{number} 1 Tf /Span <</ActualText (abc)>> BDC <0041> Tj EMC "))
        .collect();
    let content = format!("BT /F1 9 Tf (Zebra) Tj (kept) Tj {uses} ET");
    assert_limited(&made_pdf(&[content], |document| {
        let ranges: String = (0..256)
            .map(|high| format!("<{high:02X}00> <{high:02X}FF> <0915093F{high:02X}00>\n"))
            .collect();
        let table = format!(
            "1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
             256 beginbfrange\n{ranges}endbfrange"
        );
        let texts = stream(document, Dictionary::new(), &table);
        many(document, Some(texts))
    }));
}

#[test]
fn a_letter_that_many_codes_repeat_is_limited() {
    // A triangle with 32,000 bytes of hinting, drawn under 20,000 codes.
    let program = hinted_glyphs(2, 32_000, |_| 1);
    let codes: String = (1..20_001).map(|code| format!("{code:04X}")).collect();
    let content = format!("BT /F1 1 Tf 10 100 Td <0001> Tj <{codes}> Tj ET");
    let pdf = made_pdf(&[content], |document| {
        let descriptor = descriptor(document, program, 4);
        let map = document.add_object(Stream::new(Dictionary::new(), [0, 1].repeat(65_536)));
        let table = "1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
                     1 beginbfrange <0000> <FFFF> <0041> endbfrange";
        let texts = stream(document, Dictionary::new(), table);
        let descendant = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "MadeUp",
            "CIDSystemInfo" => collection("Identity"), "DW" => 500,
            "CIDToGIDMap" => map, "FontDescriptor" => descriptor,
        });
        one_font(document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "MadeUp",
            "Encoding" => "Identity-H", "ToUnicode" => texts,
            "DescendantFonts" => vec![descendant.into()],
        }))
    });
    let message = refusal(&pdf, |document| {
        drop_shows(document, 0, |show| show == 0);
    });
    assert!(message.contains("too complex"), "{message}");
}

/// Draws glyph 1, which is dropped, and then `glyph`.
fn glyph_pdf(program: Vec<u8>, glyph: u16) -> Vec<u8> {
    let content = format!("BT /F1 40 Tf 10 100 Td <0001> Tj 0 -50 Td <{glyph:04X}> Tj ET");
    made_pdf(&[&content], |document| {
        let descriptor = descriptor(document, program, 4);
        let descendant = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "MadeUp",
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"), "Supplement" => 0,
            },
            "CIDToGIDMap" => "Identity", "DW" => 500, "FontDescriptor" => descriptor,
        });
        one_font(document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "MadeUp",
            "Encoding" => "Identity-H", "DescendantFonts" => vec![descendant.into()],
        }))
    })
}

#[test]
fn glyphs_made_of_too_many_others_are_refused() {
    let edit = |document: &mut Document| {
        drop_shows(document, 0, |show| show == 0);
    };
    // Glyph 4 is made of glyph 3, that of glyph 2 and that of the triangle.
    let new = rebuilt(&glyph_pdf(nested_glyphs(20, |_| 2), 4), edit);
    let document = load(&new);
    let descendant = &array(&document, font(&document, 0, "F1"), "DescendantFonts")[0];
    let descendant = follow(&document, descendant).as_dict().expect("a font");
    let program = data(
        &document,
        dict(&document, descendant, "FontDescriptor"),
        "FontFile2",
    );
    let face = Face::parse(&program, 0).expect("read the new program");
    assert_eq!(face.number_of_glyphs(), 5);

    // Doubled 15 times, and tripled seven times.
    for (program, glyph) in [
        (nested_glyphs(20, |_| 2), 16),
        (nested_glyphs(20, |_| 3), 8),
    ] {
        let pdf = glyph_pdf(program, glyph);
        let message = with_small_stack(|| refusal(&pdf, edit));
        assert!(message.contains("too complex"), "{message}");
    }
}

#[test]
fn page_text_does_not_draw_glyphs_made_of_too_many_others() {
    // Every glyph draws the one before it twice, 59 levels deep. The letters
    // then have the size that the PDF file gives them.
    let pdf = glyph_pdf(nested_glyphs(60, |_| 2), 1);
    let page = page_text(&pdf, &Default::default()).expect("read the page");
    assert!(page.pages[0].failure.is_none());
}

#[test]
fn damaged_font_programs_never_panic() {
    let kinds = [
        "libreoffice",
        "libreoffice-type1",
        "ghostscript-cff",
        "office-cff",
    ];
    for (kind, rounds) in kinds.into_iter().zip([600, 400, 400, 400]) {
        damage_programs(kind, rounds);
    }
}

fn damage_programs(kind: &str, rounds: usize) {
    let pdf = fixture(&format!("{kind}-a"));
    let programs: Vec<ObjectId> = {
        let document = load(&pdf);
        let is_program = |object: &Object| {
            object.as_stream().is_ok_and(|stream| {
                let subtype = stream.dict.get(b"Subtype").and_then(Object::as_name);
                stream.dict.has(b"Length1") || matches!(subtype, Ok(b"Type1C" | b"CIDFontType0C"))
            })
        };
        let programs = document
            .objects
            .iter()
            .filter(|(_, object)| is_program(object));
        programs.map(|(id, _)| *id).collect()
    };
    assert!(!programs.is_empty());
    let mut random = 0x2545_F491_4F6C_DD1Du64;
    let mut next = |below: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random % below as u64) as usize
    };
    let mut refused = 0;
    for round in 0..rounds {
        let mut document = load(&pdf);
        for id in &programs {
            let stream = document.get_object_mut(*id).and_then(Object::as_stream_mut);
            let stream = stream.expect("a program");
            let mut program = stream.decompressed_content().expect("unpack");
            for _ in 0..3 {
                // The table list and the head of the font every other time.
                let place = next(if round % 2 == 0 { 400 } else { program.len() });
                program[place] = next(256) as u8;
            }
            if round % 20 == 0 {
                program.truncate(next(program.len()));
            }
            stream.set_plain_content(program);
        }
        let result = rebuild_fonts_after(&saved(&mut document), drop_differing_lines);
        if let Err(error) = result {
            assert_eq!(
                error.machine_detail(),
                Some("font_not_reducible"),
                "{error}"
            );
            refused += 1;
        }
    }
    assert!(
        refused > 50 && refused < rounds,
        "{kind}: the damage was too small or too large to matter: {refused}"
    );
}
