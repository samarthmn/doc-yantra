//! DK-24: redaction removes the hidden document data that could carry a copy
//! of the redacted text, reports each removed carrier type once, and re-checks
//! the output before returning it.

use std::collections::BTreeMap;
use std::path::Path;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use pdf_core::PdfCoreError;
use pdf_core::redact_pure::redact_pure;
use pdf_core::redact_types::{
    MAX_REDACTION_WARNINGS, RedactArea, RedactOutput, RedactionObjectKind, RedactionWarning,
    RedactionWarningCode,
};
use pdf_core::testkit::{
    HIDDEN_COPY_CARRIERS, flate_stream, hidden_copies_area, hidden_copies_pdf,
    redact_pure_skipping_removal, sample_pdf, utf16_text,
};

const SECRET: &str = "REDACT-ME-4242";

/// Changes a test PDF before it is saved, given the document, the page id,
/// the page dictionary and the catalog.
type Customize = Box<dyn Fn(&mut Document, ObjectId, &mut Dictionary, &mut Dictionary)>;

fn top_band() -> RedactArea {
    hidden_copies_area()
}

fn full_page(page_index: u32) -> RedactArea {
    RedactArea {
        page_index,
        left: 0.0,
        top: 0.0,
        width: 100.0,
        height: 100.0,
    }
}

/// The byte forms a copy of `text` can take inside a PDF: UTF-8, UTF-16 in
/// both byte orders, and PDFDocEncoding (identical to UTF-8 for ASCII, and to
/// Latin-1 for the accented letters these tests use).
fn encodings(text: &str) -> Vec<Vec<u8>> {
    let mut forms = vec![text.as_bytes().to_vec()];
    let units: Vec<u16> = text.encode_utf16().collect();
    forms.push(units.iter().flat_map(|unit| unit.to_be_bytes()).collect());
    forms.push(units.iter().flat_map(|unit| unit.to_le_bytes()).collect());
    if text.chars().all(|character| u32::from(character) < 0x100) {
        forms.push(text.chars().map(|character| character as u8).collect());
    }
    forms.sort();
    forms.dedup();
    forms
}

fn contains_any(haystack: &[u8], forms: &[Vec<u8>]) -> bool {
    forms.iter().any(|form| {
        haystack
            .windows(form.len())
            .any(|window| window == form.as_slice())
    })
}

/// Every place `text` still appears in `pdf`: the raw file bytes, and every
/// string, name, dictionary key and decoded stream of every object.
fn leaks(pdf: &[u8], text: &str) -> Vec<String> {
    let forms = encodings(text);
    let mut found = Vec::new();
    if contains_any(pdf, &forms) {
        found.push("raw file bytes".to_string());
    }
    let document = Document::load_mem(pdf).expect("load PDF for the leak scan");
    let mut visit = |label: String, object: &Object| {
        scan_object(object, &forms, &label, &mut found, 0);
    };
    visit(
        "trailer".to_string(),
        &Object::Dictionary(document.trailer.clone()),
    );
    for (id, object) in &document.objects {
        visit(format!("object {} {}", id.0, id.1), object);
    }
    found
}

fn scan_object(
    object: &Object,
    forms: &[Vec<u8>],
    label: &str,
    found: &mut Vec<String>,
    depth: usize,
) {
    assert!(depth < 128, "{label}: fixture nesting is unexpectedly deep");
    match object {
        Object::String(bytes, _) | Object::Name(bytes) => {
            if contains_any(bytes, forms) {
                found.push(format!("{label}: string or name"));
            }
        }
        Object::Array(items) => {
            for item in items {
                scan_object(item, forms, label, found, depth + 1);
            }
        }
        Object::Dictionary(dict) => scan_dict(dict, forms, label, found, depth),
        Object::Stream(stream) => {
            scan_dict(&stream.dict, forms, label, found, depth);
            let decoded = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            if contains_any(&decoded, forms) || contains_any(&stream.content, forms) {
                found.push(format!("{label}: stream data"));
            }
        }
        _ => {}
    }
}

fn scan_dict(
    dict: &Dictionary,
    forms: &[Vec<u8>],
    label: &str,
    found: &mut Vec<String>,
    depth: usize,
) {
    for (key, value) in dict.iter() {
        if contains_any(key, forms) {
            found.push(format!("{label}: dictionary key"));
        }
        scan_object(
            value,
            forms,
            &format!("{label} /{}", String::from_utf8_lossy(key)),
            found,
            depth + 1,
        );
    }
}

fn warning_codes(output: &RedactOutput) -> Vec<&'static str> {
    output
        .warnings
        .iter()
        .map(|warning| warning.code.as_str())
        .collect()
}

fn document_warnings(output: &RedactOutput) -> Vec<&RedactionWarning> {
    output
        .warnings
        .iter()
        .filter(|warning| warning.kind == RedactionObjectKind::Document)
        .collect()
}

fn page_content_text(pdf: &[u8], page_index: usize) -> String {
    let document = Document::load_mem(pdf).expect("load PDF for page content");
    let page_id = *document
        .get_pages()
        .values()
        .nth(page_index)
        .expect("page exists");
    let content = document.get_page_content(page_id).expect("page content");
    String::from_utf8_lossy(&content).into_owned()
}

fn assert_fails_closed(result: pdf_core::Result<RedactOutput>, expected: &str, label: &str) {
    match result {
        Err(PdfCoreError::Unsupported(message)) => assert!(
            message.contains(expected),
            "{label}: refusal does not mention {expected:?}: {message}"
        ),
        Err(error) => panic!("{label}: expected a fail-closed refusal, got {error:?}"),
        Ok(output) => panic!(
            "{label}: expected a fail-closed refusal, got a PDF with warnings {:?}",
            warning_codes(&output)
        ),
    }
}

/// A one-page US Letter PDF drawing `operations` with Helvetica as `/F1`,
/// after `customize` has edited the page and catalog dictionaries.
fn custom_pdf(
    operations: Vec<Operation>,
    customize: impl FnOnce(&mut Document, ObjectId, &mut Dictionary, &mut Dictionary),
) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        Content { operations }.encode().expect("encode content"),
    ));
    let mut page = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => content_id,
        "Resources" => dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        },
    };
    let mut catalog = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    customize(&mut doc, page_id, &mut page, &mut catalog);
    doc.objects.insert(page_id, Object::Dictionary(page));
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(catalog);
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).expect("serialize custom fixture");
    bytes
}

fn show_line(text: &[u8], size: i64, x: i64, y: i64) -> Vec<Operation> {
    vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), size.into()]),
        Operation::new("Td", vec![x.into(), y.into()]),
        Operation::new(
            "Tj",
            vec![Object::String(text.to_vec(), lopdf::StringFormat::Literal)],
        ),
        Operation::new("ET", vec![]),
    ]
}

/// Secret under the top band, and a kept line near the bottom.
fn secret_page(secret: &[u8]) -> Vec<Operation> {
    let mut operations = show_line(secret, 24, 72, 720);
    operations.extend(show_line(b"Kept line outside the redaction", 12, 72, 100));
    operations
}

/// Puts `value` into an entry of a note outside the redacted area. The note
/// stays, and with it every entry the engine does not know.
fn hide_in_note(doc: &mut Document, page: &mut Dictionary, value: impl Into<Object>) {
    let note = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => vec![500.into(), 40.into(), 520.into(), 60.into()],
        "DocYantraHidden" => value.into(),
    });
    page.set("Annots", vec![note.into()]);
}

#[test]
fn hidden_copies_are_removed_from_every_carrier() {
    let input = hidden_copies_pdf(SECRET, &HIDDEN_COPY_CARRIERS);
    let before = leaks(&input, SECRET);
    for expected in [
        "/Title",
        "/Author",
        "/EmbeddedFiles",
        "/Contents",
        "/Dests",
        "/PageLabels",
        "/PieceInfo",
        "dictionary key",
        "stream data",
    ] {
        assert!(
            before.iter().any(|place| place.contains(expected)),
            "fixture does not hide the secret near {expected}: {before:?}"
        );
    }
    assert!(
        before.len() >= 20,
        "fixture hides too few copies: {before:?}"
    );

    let output = redact_pure(&input, &[top_band()]).expect("redact hidden-copies fixture");

    assert_eq!(
        leaks(&output.pdf, SECRET),
        Vec::<String>::new(),
        "the redacted text survived somewhere in the output"
    );
    assert!(
        page_content_text(&output.pdf, 0).contains("Kept line outside the redaction"),
        "text outside the redaction area was lost"
    );
    assert_eq!(output.page_count, 1);
}

#[test]
fn every_carrier_type_is_gone_after_redaction() {
    let input = hidden_copies_pdf(SECRET, &HIDDEN_COPY_CARRIERS);
    let output = redact_pure(&input, &[top_band()]).expect("redact hidden-copies fixture");
    let document = Document::load_mem(&output.pdf).expect("reload output");

    assert!(document.trailer.get(b"Info").is_err(), "/Info survived");
    let catalog = document.catalog().expect("output catalog");
    for key in [
        b"Metadata".as_slice(),
        b"AF",
        b"Outlines",
        b"Dests",
        b"PageLabels",
        b"Collection",
    ] {
        assert!(
            catalog.get(key).is_err(),
            "catalog /{} survived",
            String::from_utf8_lossy(key)
        );
    }
    if let Ok(names) = catalog.get(b"Names") {
        let names = match names {
            Object::Reference(id) => document.get_dictionary(*id).expect("names dictionary"),
            other => other.as_dict().expect("names dictionary"),
        };
        assert!(
            names.get(b"EmbeddedFiles").is_err(),
            "/EmbeddedFiles survived"
        );
        assert!(names.get(b"Dests").is_err(), "/Names /Dests survived");
    }

    let page_id = *document.get_pages().values().next().expect("output page");
    let page = document
        .get_dictionary(page_id)
        .expect("output page dictionary");
    for key in [b"Metadata".as_slice(), b"Thumb", b"PieceInfo", b"AF"] {
        assert!(
            page.get(key).is_err(),
            "page /{} survived",
            String::from_utf8_lossy(key)
        );
    }

    for (id, object) in &document.objects {
        let dict = match object {
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => &stream.dict,
            _ => continue,
        };
        let name = |key: &[u8]| dict.get(key).and_then(Object::as_name).ok();
        assert_ne!(
            name(b"Subtype"),
            Some(b"FileAttachment".as_slice()),
            "{id:?}"
        );
        assert_ne!(
            name(b"Subtype"),
            Some(b"Popup".as_slice()),
            "{id:?}: orphan popup"
        );
        assert_ne!(name(b"Type"), Some(b"EmbeddedFile".as_slice()), "{id:?}");
        assert_ne!(name(b"Type"), Some(b"Metadata".as_slice()), "{id:?}");
        assert_ne!(name(b"Type"), Some(b"Outlines".as_slice()), "{id:?}");
        for key in [
            b"Metadata".as_slice(),
            b"AF",
            b"EF",
            b"RF",
            b"Thumb",
            b"PieceInfo",
        ] {
            assert!(
                dict.get(key).is_err(),
                "{id:?} kept /{}",
                String::from_utf8_lossy(key)
            );
        }
    }
}

#[test]
fn each_removed_carrier_type_adds_one_document_warning() {
    let input = hidden_copies_pdf(SECRET, &HIDDEN_COPY_CARRIERS);
    let output = redact_pure(&input, &[top_band()]).expect("redact hidden-copies fixture");
    let warnings = document_warnings(&output);
    let mut codes: Vec<&str> = warnings
        .iter()
        .map(|warning| warning.code.as_str())
        .collect();
    codes.sort_unstable();
    let mut expected = HIDDEN_COPY_CARRIERS.to_vec();
    expected.sort_unstable();
    assert_eq!(codes, expected, "one warning per removed carrier type");
    assert_eq!(
        output.warnings.len(),
        HIDDEN_COPY_CARRIERS.len(),
        "the glyphs sit inside the area, so only document warnings are expected: {:?}",
        output.warnings
    );
    for warning in warnings {
        assert_eq!(warning.kind, RedactionObjectKind::Document);
        assert_eq!(warning.kind.as_str(), "document");
        assert_eq!(warning.page, 0);
        assert!(!warning.message.is_empty());
        assert!(
            !warning.message.contains(SECRET),
            "warnings must not repeat the redacted text"
        );
    }

    for code in HIDDEN_COPY_CARRIERS {
        let input = hidden_copies_pdf(SECRET, &[code]);
        let output = redact_pure(&input, &[top_band()])
            .unwrap_or_else(|error| panic!("{code}: redact single-carrier fixture: {error}"));
        assert_eq!(
            warning_codes(&output),
            vec![code],
            "{code}: exactly one warning for the one carrier"
        );
        assert_eq!(
            leaks(&output.pdf, SECRET),
            Vec::<String>::new(),
            "{code}: the redacted text survived"
        );
    }
}

#[test]
fn files_without_document_data_get_no_document_warnings() {
    let input = sample_pdf(&["PLAIN SECRET LINE"]);
    let output = redact_pure(&input, &[full_page(0)]).expect("redact plain fixture");
    assert!(
        document_warnings(&output).is_empty(),
        "no carrier existed, so none may be reported: {:?}",
        output.warnings
    );
}

#[test]
fn named_destination_links_keep_pointing_at_their_page() {
    let input = hidden_copies_pdf(SECRET, &["named_destinations_removed"]);
    let output = redact_pure(&input, &[top_band()]).expect("redact named-destination fixture");
    let document = Document::load_mem(&output.pdf).expect("reload output");
    let page_id = *document.get_pages().values().next().expect("output page");
    let page = document
        .get_dictionary(page_id)
        .expect("output page dictionary");
    let annots = page
        .get(b"Annots")
        .and_then(Object::as_array)
        .expect("links survive");
    assert_eq!(annots.len(), 2, "both links are kept");
    let mut explicit = 0;
    for annot in annots {
        let link = document
            .get_dictionary(annot.as_reference().expect("indirect link"))
            .expect("link dictionary");
        let dest = match link.get(b"Dest") {
            Ok(dest) => dest,
            Err(_) => link
                .get(b"A")
                .and_then(Object::as_dict)
                .and_then(|action| action.get(b"D"))
                .expect("GoTo destination"),
        };
        let dest = dest.as_array().expect("named destination became explicit");
        assert_eq!(dest[0].as_reference().ok(), Some(page_id));
        explicit += 1;
    }
    assert_eq!(explicit, 2);
}

#[test]
fn portfolio_refused() {
    let input = custom_pdf(secret_page(SECRET.as_bytes()), |doc, _, _, catalog| {
        let schema = doc.add_object(dictionary! {
            "Type" => "CollectionSchema",
        });
        catalog.set(
            "Collection",
            dictionary! {
                "Type" => "Collection",
                "Schema" => schema,
                "View" => "D",
            },
        );
    });
    assert_fails_closed(redact_pure(&input, &[top_band()]), "portfolio", "portfolio");
}

#[test]
fn verify_catches_leftovers() {
    for code in HIDDEN_COPY_CARRIERS {
        let input = hidden_copies_pdf(SECRET, &[code]);
        assert_fails_closed(
            redact_pure_skipping_removal(&input, &[top_band()], code),
            "verification",
            code,
        );
        redact_pure(&input, &[top_band()])
            .unwrap_or_else(|error| panic!("{code}: full removal must pass the re-check: {error}"));
    }
    assert!(
        redact_pure_skipping_removal(&sample_pdf(&["x"]), &[top_band()], "over_redaction").is_err(),
        "the hook only names document-data carriers"
    );
}

#[test]
fn report_shape_unchanged() {
    let input = hidden_copies_pdf(SECRET, &HIDDEN_COPY_CARRIERS);
    let RedactOutput {
        pdf,
        page_count,
        warnings,
    } = redact_pure(&input, &[top_band()]).expect("redact hidden-copies fixture");
    let _: &Vec<u8> = &pdf;
    let _: u32 = page_count;
    assert!(pdf.starts_with(b"%PDF-"));
    assert_eq!(page_count, 1);
    assert!(warnings.len() <= MAX_REDACTION_WARNINGS);
    assert_eq!(MAX_REDACTION_WARNINGS, 1024);
    for warning in &warnings {
        let RedactionWarning {
            code,
            page,
            kind,
            message,
        } = warning;
        let _: u32 = *page;
        assert!((1..=64).contains(&code.as_str().len()), "{code:?}");
        assert!((1..=64).contains(&kind.as_str().len()), "{kind:?}");
        assert!(message.chars().count() <= 512, "{message}");
    }

    let codes = [
        RedactionWarningCode::OverRedaction,
        RedactionWarningCode::DocumentInfoRemoved,
        RedactionWarningCode::XmpMetadataRemoved,
        RedactionWarningCode::AttachmentsRemoved,
        RedactionWarningCode::BookmarksRemoved,
        RedactionWarningCode::NamedDestinationsRemoved,
        RedactionWarningCode::PageLabelsRemoved,
        RedactionWarningCode::ThumbnailsRemoved,
        RedactionWarningCode::PieceInfoRemoved,
        RedactionWarningCode::HiddenTextRemoved,
        RedactionWarningCode::CoveredTextKept,
        RedactionWarningCode::TagsRemoved,
        RedactionWarningCode::ScriptsRemoved,
        RedactionWarningCode::FormDataRemoved,
        RedactionWarningCode::HiddenPagesRemoved,
        RedactionWarningCode::PossibleCopyKept,
    ]
    .map(RedactionWarningCode::as_str);
    assert_eq!(
        codes,
        [
            "over_redaction",
            "document_info_removed",
            "xmp_metadata_removed",
            "attachments_removed",
            "bookmarks_removed",
            "named_destinations_removed",
            "page_labels_removed",
            "thumbnails_removed",
            "piece_info_removed",
            "hidden_text_removed",
            "covered_text_kept",
            "tags_removed",
            "scripts_removed",
            "form_data_removed",
            "hidden_pages_removed",
            "possible_copy_kept",
        ]
    );
    assert_eq!(RedactionObjectKind::Document.as_str(), "document");
    assert_eq!(RedactionObjectKind::Text.as_str(), "text");
    assert_eq!(RedactionObjectKind::Widget.as_str(), "widget");
}

#[test]
fn warnings_stay_within_the_app_limit_when_many_objects_are_over_redacted() {
    let mut operations = Vec::new();
    for index in 0..1_100 {
        let y = 40.0 + f64::from(index) * 0.65;
        // Thin wedges: plain rules would stay.
        operations.push(Operation::new("m", vec![0.into(), y.into()]));
        operations.push(Operation::new("l", vec![612.into(), y.into()]));
        operations.push(Operation::new("l", vec![612.into(), (y + 0.3).into()]));
        operations.push(Operation::new("f", vec![]));
    }
    let input = custom_pdf(operations, |doc, _, _, _| {
        let info = doc.add_object(dictionary! {
            "Title" => Object::string_literal("Many lines"),
        });
        doc.trailer.set("Info", info);
    });
    let strip = RedactArea {
        page_index: 0,
        left: 49.0,
        top: 0.0,
        width: 1.0,
        height: 100.0,
    };
    let output = redact_pure(&input, &[strip]).expect("redact many-lines fixture");

    assert_eq!(output.warnings.len(), MAX_REDACTION_WARNINGS);
    assert_eq!(
        warning_codes(&output)
            .iter()
            .filter(|code| **code == "document_info_removed")
            .count(),
        1,
        "document warnings are always kept"
    );
    assert_eq!(
        warning_codes(&output)
            .iter()
            .filter(|code| **code == "over_redaction")
            .count(),
        MAX_REDACTION_WARNINGS - 1
    );
    assert!(
        output.warnings.windows(2).all(|pair| (
            pair[0].page,
            pair[0].code,
            pair[0].kind,
            pair[0].message.as_str()
        ) <= (
            pair[1].page,
            pair[1].code,
            pair[1].kind,
            pair[1].message.as_str()
        )),
        "capped warnings keep the stable order"
    );
}

#[test]
fn redacted_text_hidden_outside_known_carriers_fails_closed() {
    let cases: Vec<(&str, Customize)> = vec![
        (
            "custom string",
            Box::new(|doc, _, page, _| {
                hide_in_note(doc, page, Object::string_literal(SECRET));
            }),
        ),
        (
            "custom UTF-16 string",
            Box::new(|doc, _, page, _| {
                hide_in_note(doc, page, utf16_text(&format!("copy: {SECRET}")));
            }),
        ),
        (
            "custom compressed stream",
            Box::new(|doc, _, page, _| {
                let stream = doc.add_object(flate_stream(
                    dictionary! {},
                    format!("var hidden = '{SECRET}';").as_bytes(),
                ));
                hide_in_note(doc, page, stream);
            }),
        ),
        (
            "kept sticky note",
            Box::new(|doc, _, page, _| {
                let note = doc.add_object(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Text",
                    "Rect" => vec![500.into(), 40.into(), 520.into(), 60.into()],
                    "Contents" => Object::string_literal(format!("Remember {SECRET}")),
                });
                page.set("Annots", vec![note.into()]);
            }),
        ),
    ];
    for (label, customize) in cases {
        let input = custom_pdf(
            secret_page(SECRET.as_bytes()),
            |doc, page_id, page, catalog| customize(doc, page_id, page, catalog),
        );
        assert_fails_closed(redact_pure(&input, &[top_band()]), "redacted text", label);
    }
}

#[test]
fn entries_the_engine_does_not_know_are_not_copied() {
    let cases: Vec<(&str, Customize, &[&str])> = vec![
        (
            "custom catalog string",
            Box::new(|_, _, _, catalog| {
                catalog.set("DocYantraHidden", Object::string_literal(SECRET));
            }),
            &[],
        ),
        (
            "custom page string",
            Box::new(|_, _, page, _| {
                page.set("DocYantraHidden", utf16_text(&format!("copy: {SECRET}")));
            }),
            &[],
        ),
        (
            "document script",
            Box::new(|doc, _, _, catalog| {
                let stream = doc.add_object(flate_stream(
                    dictionary! {},
                    format!("var hidden = '{SECRET}';").as_bytes(),
                ));
                catalog.set(
                    "Names",
                    dictionary! {
                        "JavaScript" => dictionary! {
                            "Names" => vec![
                                Object::string_literal("init"),
                                dictionary! { "S" => "JavaScript", "JS" => stream }.into(),
                            ],
                        },
                    },
                );
            }),
            &["scripts_removed"],
        ),
    ];
    for (label, customize, codes) in cases {
        let input = custom_pdf(
            secret_page(SECRET.as_bytes()),
            |doc, page_id, page, catalog| customize(doc, page_id, page, catalog),
        );
        assert!(!leaks(&input, SECRET).is_empty());
        let output =
            redact_pure(&input, &[top_band()]).unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_eq!(leaks(&output.pdf, SECRET), Vec::<String>::new(), "{label}");
        assert_eq!(warning_codes(&output), codes, "{label}");
    }
}

#[test]
fn hidden_copies_are_found_in_utf8_utf16_and_pdfdocencoding() {
    // "Zürich" is one byte per letter in WinAnsi and PDFDocEncoding, two in
    // UTF-8, so each copy below only matches through its own encoding.
    let secret = "Zürich-Geheim-7";
    let win_ansi: Vec<u8> = secret.chars().map(|character| character as u8).collect();
    let stream = flate_stream(dictionary! {}, format!("<note>{secret}</note>").as_bytes());
    let cases = [
        (
            "PDFDocEncoding string",
            Object::String(win_ansi.clone(), lopdf::StringFormat::Literal),
        ),
        ("UTF-16BE string", utf16_text(secret)),
        ("UTF-8 stream", Object::Stream(stream)),
    ];
    for (label, copy) in cases {
        let input = custom_pdf(secret_page(&win_ansi), |doc, _, page, _| {
            let copy = doc.add_object(copy);
            hide_in_note(doc, page, copy);
        });
        assert_fails_closed(redact_pure(&input, &[top_band()]), "redacted text", label);
    }
    let clean = custom_pdf(secret_page(&win_ansi), |_, _, _, _| {});
    redact_pure(&clean, &[top_band()]).expect("no hidden copy, no refusal");
}

/// `data` in rows of `columns` bytes, each row led by the PNG predictor tag
/// `tag` (0 none, 1 Sub, 2 Up) and encoded with it, as `/Predictor 12` reads.
fn png_predicted(data: &[u8], columns: usize, tag: u8) -> Vec<u8> {
    let mut out = Vec::new();
    let mut previous = vec![0u8; columns];
    for row in data.chunks(columns) {
        out.push(tag);
        for (index, &byte) in row.iter().enumerate() {
            let left = if index > 0 { row[index - 1] } else { 0 };
            out.push(match tag {
                1 => byte.wrapping_sub(left),
                2 => byte.wrapping_sub(previous[index]),
                _ => byte,
            });
        }
        previous[..row.len()].copy_from_slice(row);
    }
    out
}

/// `data` in rows of `columns` one-byte samples, each sample stored as the
/// difference from the one before it, as `/Predictor 2` reads.
fn tiff_predicted(data: &[u8], columns: usize) -> Vec<u8> {
    data.chunks(columns)
        .flat_map(|row| {
            (0..row.len()).map(move |index| {
                if index == 0 {
                    row[0]
                } else {
                    row[index].wrapping_sub(row[index - 1])
                }
            })
        })
        .collect()
}

#[test]
fn streams_the_re_check_cannot_read_fail_closed() {
    // Each stream holds a script that copies the redacted text, outside the
    // page content. The re-check must either read it and find the copy, or
    // refuse because it cannot read it; it never passes a stream unread.
    let script = format!("var hidden = '{SECRET}';");
    let png = flate_stream(
        dictionary! { "DecodeParms" => dictionary! { "Predictor" => 12, "Columns" => 8 } },
        &png_predicted(script.as_bytes(), 8, 1),
    );
    let tiff = flate_stream(
        dictionary! { "DecodeParms" => dictionary! { "Predictor" => 2, "Columns" => 8 } },
        &tiff_predicted(script.as_bytes(), 8),
    );
    // Plain text labelled as compressed: no reader inflates it, but anyone can
    // read the stored bytes.
    let plain = Stream::new(
        dictionary! { "Filter" => "FlateDecode" },
        script.as_bytes().to_vec(),
    );
    // A valid zlib header and a short stored block, then a block type that
    // does not exist, then the script in plain bytes.
    let mut broken = vec![0x78, 0x9C, 0x00, 0x05, 0x00, 0xFA, 0xFF];
    broken.extend_from_slice(b"hello");
    broken.push(0x06);
    broken.extend_from_slice(script.as_bytes());
    let broken = Stream::new(dictionary! { "Filter" => "FlateDecode" }, broken);
    // A filter no reader of this engine knows could decode to anything.
    let unknown = Stream::new(
        dictionary! { "Filter" => "DocYantraReversed" },
        script.bytes().rev().collect(),
    );
    let cases = [
        ("Flate with a PNG predictor", png, "redacted text"),
        ("Flate with a TIFF predictor", tiff, "redacted text"),
        ("plain text labelled Flate", plain, "could not decode"),
        ("Flate data that breaks off", broken, "could not decode"),
        ("an unknown filter", unknown, "could not decode"),
    ];
    for (label, stream, expected) in cases {
        if expected == "redacted text" {
            assert!(
                !contains_any(&stream.content, &encodings(SECRET)),
                "{label}: only decoding the stream finds the copy"
            );
        }
        let input = custom_pdf(secret_page(SECRET.as_bytes()), move |doc, _, page, _| {
            let script = doc.add_object(stream);
            hide_in_note(doc, page, script);
        });
        assert_fails_closed(redact_pure(&input, &[top_band()]), expected, label);
    }
}

#[test]
fn referenced_filters_and_parameters_are_followed() {
    // A stream's filter or its parameters may sit in objects of their own;
    // the re-check follows them, so it reads the copy and still skips
    // picture data.
    let script = format!("var hidden = '{SECRET}';");
    let predicted = png_predicted(script.as_bytes(), 8, 1);
    let input = custom_pdf(secret_page(SECRET.as_bytes()), |doc, _, page, _| {
        let params = doc.add_object(dictionary! { "Predictor" => 12, "Columns" => 8 });
        let script = doc.add_object(flate_stream(
            dictionary! { "DecodeParms" => params },
            &predicted,
        ));
        hide_in_note(doc, page, script);
    });
    assert_fails_closed(
        redact_pure(&input, &[top_band()]),
        "redacted text",
        "parameters in their own object",
    );

    let mut picture = vec![0xFF, 0xD8, 0xFF, 0xFE];
    picture.extend_from_slice(SECRET.as_bytes());
    picture.extend_from_slice(&[0xFF, 0xD9]);
    let input = custom_pdf(secret_page(SECRET.as_bytes()), |doc, _, page, _| {
        let filter = doc.add_object(Object::Name(b"DCTDecode".to_vec()));
        let stream = doc.add_object(Stream::new(dictionary! { "Filter" => filter }, picture));
        hide_in_note(doc, page, stream);
    });
    redact_pure(&input, &[top_band()])
        .unwrap_or_else(|error| panic!("a picture filter in its own object: refused: {error:?}"));
}

#[test]
fn image_codec_streams_are_neither_decoded_nor_refused() {
    // JPEG, JPEG 2000, JBIG2 and CCITT fax data decode to pixels, never to
    // text a reader shows; like image samples, the re-check skips them, even
    // when their stored bytes happen to match the redacted text.
    let mut picture = vec![0xFF, 0xD8, 0xFF, 0xFE];
    picture.extend_from_slice(SECRET.as_bytes());
    picture.extend_from_slice(&[0xFF, 0xD9]);
    let filters: Vec<Object> = vec![
        "DCTDecode".into(),
        "JPXDecode".into(),
        "JBIG2Decode".into(),
        "CCITTFaxDecode".into(),
        vec!["ASCIIHexDecode".into(), "DCTDecode".into()].into(),
    ];
    for filter in filters {
        let label = format!("{filter:?}");
        let input = custom_pdf(secret_page(SECRET.as_bytes()), |doc, _, page, _| {
            let data = match &filter {
                Object::Array(_) => picture
                    .iter()
                    .flat_map(|byte| format!("{byte:02X}").into_bytes())
                    .collect(),
                _ => picture.clone(),
            };
            let stream = doc.add_object(Stream::new(
                dictionary! { "Filter" => filter.clone() },
                data,
            ));
            hide_in_note(doc, page, stream);
        });
        let output = redact_pure(&input, &[top_band()])
            .unwrap_or_else(|error| panic!("{label}: picture data refused: {error:?}"));
        assert!(
            !page_content_text(&output.pdf, 0).contains(SECRET),
            "{label}: the page text is still redacted"
        );
    }
}

/// A PDF with `script` in a note: outside the page content, so the re-check
/// reads it.
fn script_pdf(script: Stream) -> Vec<u8> {
    custom_pdf(secret_page(SECRET.as_bytes()), move |doc, _, page, _| {
        let script = doc.add_object(script);
        hide_in_note(doc, page, script);
    })
}

/// `data` LZW-compressed as PDF writers do it (early change, end code last).
fn lzw(data: &[u8]) -> Vec<u8> {
    weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
        .encode(data)
        .expect("LZW encode")
}

#[test]
fn stored_bytes_no_filter_accounts_for_fail_closed() {
    // Filters stop at their end marker, and ASCIIHex skips what is not a hex
    // digit, so a copy stored after the end, plain or compressed again,
    // never reaches what they decode. The re-check refuses every stored
    // byte a filter does not account for, except white space.
    let script = format!("var hidden = '{SECRET}';");
    let filtered = |filter: &str, parts: &[&[u8]]| {
        Stream::new(dictionary! { "Filter" => filter }, parts.concat())
    };
    let zlib = |data: &[u8]| flate_stream(dictionary! {}, data).content;
    let word = SECRET.as_bytes();
    let cases = [
        (
            "ASCIIHex with the word before its end",
            filtered("ASCIIHexDecode", &[b"48656C6C6F ", word, b">"]),
        ),
        (
            "ASCIIHex with the word after its end",
            filtered("ASCIIHexDecode", &[b"48656C6C6F>", word]),
        ),
        (
            "Flate with the word after its end",
            filtered("FlateDecode", &[&zlib(b"hello"), word]),
        ),
        (
            "Flate with the script compressed again after its end",
            filtered("FlateDecode", &[&zlib(b"hello"), &zlib(script.as_bytes())]),
        ),
        (
            "LZW with the script compressed again after its end",
            filtered("LZWDecode", &[&lzw(b"hello"), &lzw(script.as_bytes())]),
        ),
        (
            "ASCII85 with the word after its end",
            filtered("ASCII85Decode", &[b"87cURDZ~>", word]),
        ),
        (
            "RunLength with the word after its end",
            filtered("RunLengthDecode", &[&[4], b"hello", &[128], word]),
        ),
    ];
    for (label, stream) in cases {
        if label.contains("compressed again") {
            assert!(
                !contains_any(&stream.content, &encodings(SECRET)),
                "{label}: only the leftover check finds the copy"
            );
        }
        assert_fails_closed(
            redact_pure(&script_pdf(stream), &[top_band()]),
            "could not decode",
            label,
        );
    }

    // The stored bytes are searched too. These fourteen ASCII85 digits spell
    // the word; they decode to eleven bytes, too few to hold it.
    assert_fails_closed(
        redact_pure(
            &script_pdf(filtered("ASCII85Decode", &[word, b"~>"])),
            &[top_band()],
        ),
        "redacted text",
        "ASCII85 digits that spell the word",
    );

    // White space after the end is no leftover.
    for (label, stream) in [
        (
            "Flate",
            filtered("FlateDecode", &[&zlib(b"var shown = 1;"), b"\r\n"]),
        ),
        (
            "ASCIIHex",
            filtered("ASCIIHexDecode", &[b"76 61 72\n3B> \n"]),
        ),
        (
            "LZW",
            filtered("LZWDecode", &[&lzw(b"var shown = 1;"), b"\n"]),
        ),
    ] {
        redact_pure(&script_pdf(stream), &[top_band()])
            .unwrap_or_else(|error| panic!("{label} then white space: refused: {error:?}"));
    }
}

#[test]
fn file_attachment_annotations_no_page_lists_are_removed_too() {
    // Reachable only through the structure tree, the annotation and its file
    // must still go.
    let input = custom_pdf(
        secret_page(SECRET.as_bytes()),
        |doc, page_id, _, catalog| {
            let file = doc.add_object(Stream::new(
                dictionary! { "Type" => "EmbeddedFile" },
                format!("notes about {SECRET}").into_bytes(),
            ));
            let annotation = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "FileAttachment",
                "Rect" => vec![400.into(), 40.into(), 420.into(), 60.into()],
                "P" => page_id,
                "Contents" => Object::string_literal(SECRET),
                "FS" => dictionary! {
                    "Type" => "Filespec",
                    "F" => Object::string_literal("notes.txt"),
                    "EF" => dictionary! { "F" => file },
                },
            });
            let element = doc.add_object(dictionary! {
                "Type" => "StructElem",
                "S" => "Annot",
                "K" => dictionary! { "Type" => "OBJR", "Obj" => annotation, "Pg" => page_id },
            });
            catalog.set(
                "StructTreeRoot",
                dictionary! { "Type" => "StructTreeRoot", "K" => element },
            );
        },
    );
    assert!(!leaks(&input, SECRET).is_empty());
    let output = redact_pure(&input, &[top_band()]).expect("redact unlisted attachment");
    assert_eq!(
        warning_codes(&output),
        ["attachments_removed", "tags_removed"]
    );
    assert_eq!(leaks(&output.pdf, SECRET), Vec::<String>::new());
}

/// A Form XObject that shows `text` in the lower half of the page, clear of
/// the top band, with `resources` as its own resources.
fn text_form(doc: &mut Document, text: &[u8], resources: Dictionary) -> ObjectId {
    doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 612.into(), 400.into()],
            "Resources" => resources,
        },
        Content {
            operations: show_line(text, 12, 72, 300),
        }
        .encode()
        .expect("encode form content"),
    ))
}

#[test]
fn undrawn_form_with_the_redacted_text_does_not_stay() {
    // A form the page lists but never draws is not page content, so a copy
    // of the redacted text in it is a hidden copy. Drawn, it is page content.
    // The output lists only what its content draws, on every page and in every
    // form.
    #[derive(Clone, Copy, Debug)]
    enum Case {
        Drawn,
        Undrawn,
        UndrawnInsideDrawn,
        InsideUndrawn,
    }
    let build = |case: Case| {
        let mut operations = secret_page(SECRET.as_bytes());
        if matches!(case, Case::Drawn | Case::UndrawnInsideDrawn) {
            operations.push(Operation::new("Do", vec!["Fm1".into()]));
        }
        custom_pdf(operations, move |doc, _, page, _| {
            let resources = page
                .get_mut(b"Resources")
                .and_then(Object::as_dict_mut)
                .expect("page resources");
            let fonts = resources.get(b"Font").expect("page fonts").clone();
            let font_resources = dictionary! { "Font" => fonts.clone() };
            let form = match case {
                Case::Drawn | Case::Undrawn => text_form(doc, SECRET.as_bytes(), font_resources),
                Case::UndrawnInsideDrawn | Case::InsideUndrawn => {
                    let inner = text_form(doc, SECRET.as_bytes(), font_resources);
                    let outer_resources = dictionary! {
                        "Font" => fonts,
                        "XObject" => dictionary! { "Fm2" => inner },
                    };
                    text_form(doc, b"Outer form text", outer_resources)
                }
            };
            resources.set("XObject", dictionary! { "Fm1" => form });
        })
    };
    let drawn =
        redact_pure(&build(Case::Drawn), &[top_band()]).expect("a drawn form is page content");
    assert!(
        warning_codes(&drawn).is_empty(),
        "the drawn form lies outside the area and stays: {:?}",
        warning_codes(&drawn)
    );
    for (case, in_front) in [
        (Case::Undrawn, false),
        (Case::Undrawn, true),
        (Case::InsideUndrawn, false),
        (Case::InsideUndrawn, true),
        (Case::UndrawnInsideDrawn, false),
    ] {
        let mut input = build(case);
        if in_front {
            input = with_first_page_in_front(&input);
        }
        let output =
            redact_pure(&input, &[top_band()]).unwrap_or_else(|error| panic!("{case:?}: {error}"));
        assert_eq!(leaks(&output.pdf, SECRET), Vec::<String>::new(), "{case:?}");
    }
}

/// Lists `value` as `/{category} /{name}` in the page's own resources.
fn list_resource(page: &mut Dictionary, category: &str, name: &str, value: Object) {
    let resources = page
        .get_mut(b"Resources")
        .and_then(Object::as_dict_mut)
        .expect("page resources");
    let mut entries = resources
        .get(category.as_bytes())
        .and_then(Object::as_dict)
        .cloned()
        .unwrap_or_default();
    entries.set(name, value);
    resources.set(category, entries);
}

/// Resources holding the page's fonts, for a stream that shows text.
fn page_fonts(page: &Dictionary) -> Dictionary {
    let fonts = page
        .get(b"Resources")
        .and_then(Object::as_dict)
        .and_then(|resources| resources.get(b"Font"))
        .expect("page fonts")
        .clone();
    dictionary! { "Font" => fonts }
}

/// A tiling pattern whose cell shows `text`.
fn text_pattern(doc: &mut Document, text: &[u8], resources: Dictionary) -> ObjectId {
    doc.add_object(Stream::new(
        dictionary! {
            "Type" => "Pattern",
            "PatternType" => 1,
            "PaintType" => 1,
            "TilingType" => 1,
            "BBox" => vec![0.into(), 0.into(), 300.into(), 40.into()],
            "XStep" => 300,
            "YStep" => 40,
            "Resources" => resources,
        },
        Content {
            operations: show_line(text, 12, 10, 10),
        }
        .encode()
        .expect("encode pattern cell"),
    ))
}

/// A mesh shading stream whose data holds `data`.
fn mesh_shading(doc: &mut Document, data: &[u8]) -> ObjectId {
    doc.add_object(Stream::new(
        dictionary! {
            "ShadingType" => 4,
            "ColorSpace" => "DeviceGray",
            "BitsPerCoordinate" => 8,
            "BitsPerComponent" => 8,
            "BitsPerFlag" => 8,
            "Decode" => vec![0.into(), 612.into(), 0.into(), 792.into(), 0.into(), 1.into()],
        },
        data.to_vec(),
    ))
}

#[test]
fn resources_no_page_content_uses_do_not_keep_the_text() {
    // A resource the page lists but that no content, form, pattern, glyph,
    // soft mask or appearance uses is not page content, so a copy of the
    // redacted text in it is a hidden copy, like a form nothing draws. Every
    // page of the output lists only what it uses.
    let cases: Vec<(&str, Customize)> = vec![
        (
            "unused tiling pattern",
            Box::new(|doc, _, page, _| {
                let pattern = text_pattern(doc, SECRET.as_bytes(), page_fonts(page));
                list_resource(page, "Pattern", "P0", pattern.into());
            }),
        ),
        (
            "unused shading",
            Box::new(|doc, _, page, _| {
                let shading = mesh_shading(doc, SECRET.as_bytes());
                list_resource(page, "Shading", "Sh0", shading.into());
            }),
        ),
        (
            "shading of an unused shading pattern",
            Box::new(|doc, _, page, _| {
                let shading = mesh_shading(doc, SECRET.as_bytes());
                let pattern = doc.add_object(dictionary! {
                    "Type" => "Pattern",
                    "PatternType" => 2,
                    "Shading" => shading,
                });
                list_resource(page, "Pattern", "P1", pattern.into());
            }),
        ),
        (
            "unused property list",
            Box::new(|doc, _, page, _| {
                let properties =
                    doc.add_object(dictionary! { "ActualText" => Object::string_literal(SECRET) });
                list_resource(page, "Properties", "MC0", properties.into());
            }),
        ),
        (
            "unused property list held in the page",
            Box::new(|_, _, page, _| {
                list_resource(
                    page,
                    "Properties",
                    "MC0",
                    dictionary! { "ActualText" => Object::string_literal(SECRET) }.into(),
                );
            }),
        ),
        (
            "soft mask of an unused graphics state",
            Box::new(|doc, _, page, _| {
                let group = text_form(doc, SECRET.as_bytes(), page_fonts(page));
                list_resource(
                    page,
                    "ExtGState",
                    "GS0",
                    dictionary! {
                        "Type" => "ExtGState",
                        "SMask" => dictionary! { "Type" => "Mask", "S" => "Luminosity", "G" => group },
                    }
                    .into(),
                );
            }),
        ),
        (
            "glyphs of an unused Type 3 font",
            Box::new(|doc, _, page, _| {
                let mut operations = vec![Operation::new("d0", vec![1000.into(), 0.into()])];
                operations.extend(show_line(SECRET.as_bytes(), 12, 0, 0));
                let glyph = doc.add_object(Stream::new(
                    dictionary! {},
                    Content { operations }.encode().expect("encode glyph"),
                ));
                let font = doc.add_object(dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type3",
                    "FontBBox" => vec![0.into(), 0.into(), 1000.into(), 1000.into()],
                    "FontMatrix" => vec![0.001.into(), 0.into(), 0.into(), 0.001.into(), 0.into(), 0.into()],
                    "CharProcs" => dictionary! { "a" => glyph },
                    "Encoding" => dictionary! {
                        "Type" => "Encoding",
                        "Differences" => vec![97.into(), "a".into()],
                    },
                    "FirstChar" => 97,
                    "LastChar" => 97,
                    "Widths" => vec![1000.into()],
                    "Resources" => page_fonts(page),
                });
                list_resource(page, "Font", "T3", font.into());
            }),
        ),
    ];
    for (label, customize) in cases {
        let input = custom_pdf(
            secret_page(SECRET.as_bytes()),
            |doc, page_id, page, catalog| customize(doc, page_id, page, catalog),
        );
        for input in [with_first_page_in_front(&input), input] {
            let output = redact_pure(&input, &[top_band()])
                .unwrap_or_else(|error| panic!("{label}: {error}"));
            assert_eq!(leaks(&output.pdf, SECRET), Vec::<String>::new(), "{label}");
        }
    }
}

/// `pdf` with a page in front that shows the redacted line and nothing else.
fn with_first_page_in_front(pdf: &[u8]) -> Vec<u8> {
    let mut document = Document::load_mem(pdf).expect("load the fixture");
    let second = document.get_pages()[&1];
    let mut page = document.get_dictionary(second).expect("page").clone();
    // The other page keeps its list of resources but not the line.
    let content = Content {
        operations: show_line(b"Kept line outside the redaction", 12, 72, 100),
    };
    let content = document.add_object(Stream::new(
        dictionary! {},
        content.encode().expect("encode content"),
    ));
    document
        .get_dictionary_mut(second)
        .expect("page")
        .set("Contents", content);
    let font = dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" };
    page.set(
        "Resources",
        dictionary! { "Font" => dictionary! { "F1" => font } },
    );
    let parent = page
        .get(b"Parent")
        .and_then(Object::as_reference)
        .expect("page tree");
    let first = document.add_object(page);
    let tree = document.get_dictionary_mut(parent).expect("page tree");
    tree.set("Kids", vec![first.into(), second.into()]);
    tree.set("Count", 2);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).expect("save the fixture");
    bytes
}

#[test]
fn resources_page_content_uses_are_page_content() {
    // Marked content outside the area names the property list, and a kept
    // annotation's appearance paints with the pattern the page also lists:
    // both are page content, like a drawn form.
    let mut operations = show_line(SECRET.as_bytes(), 24, 72, 720);
    operations.push(Operation::new("BDC", vec!["Span".into(), "MC0".into()]));
    operations.extend(show_line(b"Kept line outside the redaction", 12, 72, 100));
    operations.push(Operation::new("EMC", vec![]));
    let input = custom_pdf(operations, |doc, _, page, _| {
        let properties =
            doc.add_object(dictionary! { "ActualText" => Object::string_literal(SECRET) });
        list_resource(page, "Properties", "MC0", properties.into());
        let pattern = text_pattern(doc, SECRET.as_bytes(), page_fonts(page));
        list_resource(page, "Pattern", "P0", pattern.into());
        let appearance = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 20.into()],
                "Resources" => dictionary! { "Pattern" => dictionary! { "P0" => pattern } },
            },
            b"/Pattern cs /P0 scn 0 0 100 20 re f".to_vec(),
        ));
        let stamp = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => vec![400.into(), 40.into(), 500.into(), 60.into()],
            "AP" => dictionary! { "N" => appearance },
        });
        page.set("Annots", vec![stamp.into()]);
    });
    let output = redact_pure(&input, &[top_band()]).expect("used resources are page content");
    assert!(!page_content_text(&output.pdf, 0).contains(SECRET));
}

#[test]
fn same_text_in_other_page_content_is_allowed() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let form_content = Content {
        operations: show_line(SECRET.as_bytes(), 18, 10, 10),
    }
    .encode()
    .expect("encode form");
    let form_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 300.into(), 40.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        },
        form_content,
    ));
    let mut kids = Vec::new();
    for page_index in 0..2 {
        let mut operations = show_line(SECRET.as_bytes(), 24, 72, 720);
        if page_index == 1 {
            operations.extend([
                Operation::new("q", vec![]),
                Operation::new(
                    "cm",
                    vec![
                        1.into(),
                        0.into(),
                        0.into(),
                        1.into(),
                        72.into(),
                        300.into(),
                    ],
                ),
                Operation::new("Do", vec!["Fm1".into()]),
                Operation::new("Q", vec![]),
            ]);
        }
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations }.encode().expect("encode page"),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font_id },
                "XObject" => dictionary! { "Fm1" => form_id },
            },
        });
        kids.push(page_id.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2 }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut input = Vec::new();
    doc.save_to(&mut input).expect("serialize two-page fixture");

    let output = redact_pure(&input, &[top_band()]).expect("visible copies are not hidden data");
    assert!(!page_content_text(&output.pdf, 0).contains(SECRET));
    assert!(page_content_text(&output.pdf, 1).contains(SECRET));
}

#[test]
fn redacted_text_shorter_than_four_characters_is_not_searched() {
    let input = custom_pdf(secret_page(b"ABC"), |doc, _, page, _| {
        hide_in_note(doc, page, Object::string_literal("ABC"));
    });
    redact_pure(&input, &[top_band()]).expect("three characters are below the search threshold");

    let input = custom_pdf(secret_page(b"ABCD"), |doc, _, page, _| {
        hide_in_note(doc, page, Object::string_literal("ABCD"));
    });
    assert_fails_closed(
        redact_pure(&input, &[top_band()]),
        "redacted text",
        "four characters",
    );
}

#[test]
fn identity_h_text_is_named_through_its_to_unicode_map() {
    let secret = "CIDSECRET-77";
    let mut codes = Vec::new();
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def \
         /CMapName /Test-UCS def /CMapType 2 def \
         1 begincodespacerange <0000> <FFFF> endcodespacerange\n",
    );
    cmap.push_str(&format!("{} beginbfchar\n", secret.len()));
    for (index, character) in secret.chars().enumerate() {
        let code = u16::try_from(index + 1).expect("small code");
        codes.extend_from_slice(&code.to_be_bytes());
        cmap.push_str(&format!("<{code:04X}> <{:04X}>\n", u32::from(character)));
    }
    cmap.push_str("endbfchar endcmap CMapName currentdict /CMap defineresource pop end end");
    let operations = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F2".into(), 24.into()]),
        Operation::new("Td", vec![72.into(), 720.into()]),
        Operation::new(
            "Tj",
            vec![Object::String(codes, lopdf::StringFormat::Hexadecimal)],
        ),
        Operation::new("ET", vec![]),
    ];
    let build = |hide: bool| {
        custom_pdf(operations.clone(), |doc, _, page, _| {
            let to_unicode = doc.add_object(Stream::new(dictionary! {}, cmap.clone().into_bytes()));
            let descendant = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "CIDFontType2",
                "BaseFont" => "DocYantraTestCID",
                "CIDSystemInfo" => dictionary! {
                    "Registry" => Object::string_literal("Adobe"),
                    "Ordering" => Object::string_literal("Identity"),
                    "Supplement" => 0,
                },
                "DW" => 600,
            });
            let font = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type0",
                "BaseFont" => "DocYantraTestCID",
                "Encoding" => "Identity-H",
                "DescendantFonts" => vec![descendant.into()],
                "ToUnicode" => to_unicode,
            });
            page.set(
                "Resources",
                dictionary! { "Font" => dictionary! { "F2" => font } },
            );
            if hide {
                hide_in_note(doc, page, utf16_text(secret));
            }
        })
    };
    redact_pure(&build(false), &[top_band()]).expect("CID text without a hidden copy");
    assert_fails_closed(
        redact_pure(&build(true), &[top_band()]),
        "redacted text",
        "Identity-H",
    );
}

#[test]
fn kerned_words_and_separate_lines_are_searched_as_written() {
    let operations = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 24.into()]),
        Operation::new("TL", vec![28.into()]),
        Operation::new("Td", vec![72.into(), 740.into()]),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![
                Object::string_literal("JOHN"),
                (-400).into(),
                Object::string_literal("SMITH"),
            ])],
        ),
        Operation::new("T*", vec![]),
        Operation::new("Tj", vec![Object::string_literal("SECOND-LINE-22")]),
        Operation::new("ET", vec![]),
    ];
    for (label, copy) in [
        ("kerned words", "JOHN SMITH"),
        ("second line", "SECOND-LINE-22"),
    ] {
        let input = custom_pdf(operations.clone(), |doc, _, page, _| {
            hide_in_note(doc, page, Object::string_literal(copy));
        });
        assert_fails_closed(redact_pure(&input, &[top_band()]), "redacted text", label);
    }
    let input = custom_pdf(operations, |doc, _, page, _| {
        hide_in_note(doc, page, Object::string_literal("JOHNSMITH"));
    });
    redact_pure(&input, &[top_band()])
        .expect("a copy without the visible word gap is not the redacted text");
}

#[test]
fn text_in_separate_columns_is_searched_separately() {
    // Two table cells on one line, two ems apart: each is its own redacted
    // text, so a copy of either one alone is found.
    let operations = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 24.into()]),
        Operation::new("Td", vec![72.into(), 740.into()]),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![
                Object::string_literal("LEFT-CELL"),
                (-2000).into(),
                Object::string_literal("RIGHT-CELL"),
            ])],
        ),
        Operation::new("ET", vec![]),
    ];
    for copy in ["LEFT-CELL", "RIGHT-CELL"] {
        let input = custom_pdf(operations.clone(), |doc, _, page, _| {
            hide_in_note(doc, page, Object::string_literal(copy));
        });
        assert_fails_closed(redact_pure(&input, &[top_band()]), "redacted text", copy);
    }
}

#[test]
fn removed_field_value_copied_into_xfa_goes_too() {
    let build = |with_xfa: bool| {
        custom_pdf(Vec::new(), |doc, page_id, page, catalog| {
            let appearance = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 228.into(), 40.into()],
                    "Resources" => dictionary! {},
                },
                b"q Q".to_vec(),
            ));
            let widget = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Widget",
                "FT" => "Tx",
                "T" => Object::string_literal("account"),
                "V" => Object::string_literal(SECRET),
                "Rect" => vec![72.into(), 700.into(), 300.into(), 740.into()],
                "P" => page_id,
                "F" => 4,
                "AP" => dictionary! { "N" => appearance },
            });
            page.set("Annots", vec![widget.into()]);
            let mut acroform = dictionary! { "Fields" => vec![widget.into()] };
            if with_xfa {
                let xfa = doc.add_object(Stream::new(
                    dictionary! {},
                    format!("<xfa:datasets><account>{SECRET}</account></xfa:datasets>")
                        .into_bytes(),
                ));
                acroform.set("XFA", xfa);
            }
            catalog.set("AcroForm", acroform);
        })
    };
    for with_xfa in [false, true] {
        let output = redact_pure(&build(with_xfa), &[top_band()]).expect("redact the field");
        assert_eq!(leaks(&output.pdf, SECRET), Vec::<String>::new());
        let expected: &[&str] = if with_xfa {
            &["form_data_removed"]
        } else {
            &[]
        };
        assert_eq!(warning_codes(&output), expected);
    }
}

#[test]
fn sample_documents_still_redact_and_report_their_document_data() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/samples");
    let mut reported = BTreeMap::new();
    for relative in [
        "pdf/file1.pdf",
        "pdf/file2.pdf",
        "pdf/pdf.pdf",
        "pdf_ppt/file1.pdf",
        "pdf_ppt/file2.pdf",
    ] {
        let input = std::fs::read(root.join(relative)).expect("read sample PDF");
        for area in [full_page(0), top_band()] {
            let output = redact_pure(&input, &[area])
                .unwrap_or_else(|error| panic!("{relative}: sample redaction failed: {error}"));
            let mut codes: Vec<&str> = document_warnings(&output)
                .iter()
                .map(|warning| warning.code.as_str())
                .collect();
            codes.sort_unstable();
            reported.insert(relative, codes);
        }
    }
    for (relative, codes) in reported {
        assert_eq!(
            codes,
            vec![
                "bookmarks_removed",
                "document_info_removed",
                "tags_removed",
                "xmp_metadata_removed"
            ],
            "{relative}: these samples carry Info, XMP, bookmarks and tags"
        );
    }
}
