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

/// Changes a test PDF before it is saved, given the document and its catalog.
type CustomizeCatalog = Box<dyn Fn(&mut Document, &mut Dictionary)>;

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
        operations.push(Operation::new(
            "re",
            vec![0.into(), y.into(), 612.into(), 0.3.into()],
        ));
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
            "custom catalog string",
            Box::new(|_, _, _, catalog| {
                catalog.set("DocYantraHidden", Object::string_literal(SECRET));
            }),
        ),
        (
            "custom UTF-16 string",
            Box::new(|_, _, page, _| {
                page.set("DocYantraHidden", utf16_text(&format!("copy: {SECRET}")));
            }),
        ),
        (
            "custom compressed stream",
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
fn hidden_copies_are_found_in_utf8_utf16_and_pdfdocencoding() {
    // "Zürich" is one byte per letter in WinAnsi and PDFDocEncoding, two in
    // UTF-8, so each copy below only matches through its own encoding.
    let secret = "Zürich-Geheim-7";
    let win_ansi: Vec<u8> = secret.chars().map(|character| character as u8).collect();
    let cases: Vec<(&str, CustomizeCatalog)> = vec![
        (
            "PDFDocEncoding string",
            Box::new({
                let bytes = win_ansi.clone();
                move |_, catalog| {
                    catalog.set(
                        "DocYantraHidden",
                        Object::String(bytes.clone(), lopdf::StringFormat::Literal),
                    );
                }
            }),
        ),
        (
            "UTF-16BE string",
            Box::new(move |_, catalog| {
                catalog.set("DocYantraHidden", utf16_text(secret));
            }),
        ),
        (
            "UTF-8 stream",
            Box::new(move |doc, catalog| {
                let stream = doc.add_object(flate_stream(
                    dictionary! {},
                    format!("<note>{secret}</note>").as_bytes(),
                ));
                catalog.set("DocYantraHidden", stream);
            }),
        ),
    ];
    for (label, customize) in cases {
        let input = custom_pdf(secret_page(&win_ansi), |doc, _, _, catalog| {
            customize(doc, catalog)
        });
        assert_fails_closed(redact_pure(&input, &[top_band()]), "redacted text", label);
    }
    let clean = custom_pdf(secret_page(&win_ansi), |_, _, _, _| {});
    redact_pure(&clean, &[top_band()]).expect("no hidden copy, no refusal");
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
    assert_eq!(warning_codes(&output), ["attachments_removed"]);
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
fn undrawn_form_with_the_redacted_text_fails_closed() {
    // A form the page lists but never draws is not page content, so a copy
    // of the redacted text in it is a hidden copy. Drawn, it is page content.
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
    for case in [Case::Undrawn, Case::UndrawnInsideDrawn, Case::InsideUndrawn] {
        assert_fails_closed(
            redact_pure(&build(case), &[top_band()]),
            "redacted text",
            &format!("{case:?}"),
        );
    }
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
    let input = custom_pdf(secret_page(b"ABC"), |_, _, _, catalog| {
        catalog.set("DocYantraHidden", Object::string_literal("ABC"));
    });
    redact_pure(&input, &[top_band()]).expect("three characters are below the search threshold");

    let input = custom_pdf(secret_page(b"ABCD"), |_, _, _, catalog| {
        catalog.set("DocYantraHidden", Object::string_literal("ABCD"));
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
        custom_pdf(operations.clone(), |doc, _, page, catalog| {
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
                catalog.set("DocYantraHidden", utf16_text(secret));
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
        let input = custom_pdf(operations.clone(), |_, _, _, catalog| {
            catalog.set("DocYantraHidden", Object::string_literal(copy));
        });
        assert_fails_closed(redact_pure(&input, &[top_band()]), "redacted text", label);
    }
    let input = custom_pdf(operations, |_, _, _, catalog| {
        catalog.set("DocYantraHidden", Object::string_literal("JOHNSMITH"));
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
        let input = custom_pdf(operations.clone(), |_, _, _, catalog| {
            catalog.set("DocYantraHidden", Object::string_literal(copy));
        });
        assert_fails_closed(redact_pure(&input, &[top_band()]), "redacted text", copy);
    }
}

#[test]
fn removed_field_value_copied_into_xfa_fails_closed() {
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
    let output = redact_pure(&build(false), &[top_band()]).expect("redact the field");
    assert_eq!(leaks(&output.pdf, SECRET), Vec::<String>::new());
    assert_fails_closed(
        redact_pure(&build(true), &[top_band()]),
        "redacted text",
        "XFA copy",
    );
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
                "xmp_metadata_removed"
            ],
            "{relative}: these samples carry Info, XMP and bookmarks"
        );
    }
}
