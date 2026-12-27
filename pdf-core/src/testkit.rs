//! Fixture builders shared by unit and integration tests. Compiled into the
//! library so `tests/*.rs` can use them; not part of the stable public API.

use std::io::Write;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, StringFormat, dictionary};

use crate::redact_pure::TestHooks;
use crate::redact_types::{RedactArea, RedactOutput, RedactionWarning};

pub mod fonts;
pub mod layouts;
pub mod mistakes;

/// Builds a minimal valid PDF (US Letter, 612x792) with one page per entry in
/// `page_texts`, each drawing its text in Helvetica 24pt at (72, 720).
pub fn sample_pdf(page_texts: &[&str]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });

    let mut kids: Vec<Object> = Vec::new();
    for text in page_texts {
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 24.into()]),
                Operation::new("Td", vec![72.into(), 720.into()]),
                Operation::new("Tj", vec![Object::string_literal(*text)]),
                Operation::new("ET", vec![]),
            ],
        };
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            content.encode().expect("encode content"),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font_id },
            },
        });
        kids.push(page_id.into());
    }

    let count = kids.len() as i64;
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => count,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut buf = Vec::new();
    doc.save_to(&mut buf).expect("serialize sample pdf");
    buf
}

/// Warning codes of the hidden-document-data carriers that
/// [`hidden_copies_pdf`] can add, one per carrier type.
pub const HIDDEN_COPY_CARRIERS: [&str; 12] = [
    "document_info_removed",
    "xmp_metadata_removed",
    "attachments_removed",
    "bookmarks_removed",
    "named_destinations_removed",
    "page_labels_removed",
    "thumbnails_removed",
    "piece_info_removed",
    "tags_removed",
    "scripts_removed",
    "form_data_removed",
    "hidden_pages_removed",
];

/// The redaction area over the secret line of [`hidden_copies_pdf`]: the top
/// 15% of the page. The kept line, the links and the attachment annotation lie
/// outside it.
pub fn hidden_copies_area() -> RedactArea {
    RedactArea {
        page_index: 0,
        left: 0.0,
        top: 0.0,
        width: 100.0,
        height: 15.0,
    }
}

/// Builds a one-page US Letter PDF that draws `secret` in Helvetica 24pt at
/// (72, 720), inside [`hidden_copies_area`], and a kept line at (72, 100). It
/// also hides copies of `secret` in every carrier named in `carriers` (codes
/// from [`HIDDEN_COPY_CARRIERS`]):
///
/// - `document_info_removed`: Info `/Title` (UTF-16BE) and `/Author`.
/// - `xmp_metadata_removed`: catalog XMP (plain) and page XMP (Flate).
/// - `attachments_removed`: a plain and a Flate embedded file in
///   `/Names /EmbeddedFiles`, the catalog `/AF`, and a file-attachment
///   annotation with a popup.
/// - `bookmarks_removed`: an outline item titled with the secret.
/// - `named_destinations_removed`: a `/Names /Dests` entry and a catalog
///   `/Dests` entry named with the secret, used by two kept links.
/// - `page_labels_removed`: a page-label prefix.
/// - `thumbnails_removed`: a page thumbnail whose samples are the secret.
/// - `piece_info_removed`: page `/PieceInfo` private data (string and Flate
///   stream).
/// - `tags_removed`: a structure element with a title and replacement text.
/// - `scripts_removed`: a document script, run when the file and the page are
///   opened, and one in a link.
/// - `form_data_removed`: XFA data beside a kept form field.
/// - `hidden_pages_removed`: a page template, and a page that only a link
///   leads to.
pub fn hidden_copies_pdf(secret: &str, carriers: &[&str]) -> Vec<u8> {
    let has = |code: &str| carriers.contains(&code);
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 24.into()]),
            Operation::new("Td", vec![72.into(), 720.into()]),
            Operation::new("Tj", vec![Object::string_literal(secret)]),
            Operation::new("ET", vec![]),
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new("Td", vec![72.into(), 100.into()]),
            Operation::new(
                "Tj",
                vec![Object::string_literal("Kept line outside the redaction")],
            ),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        content.encode().expect("encode content"),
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
    let mut names = Dictionary::new();
    let mut annots: Vec<Object> = Vec::new();

    if has("document_info_removed") {
        let info_id = doc.add_object(dictionary! {
            "Title" => utf16_text(secret),
            "Author" => Object::string_literal(secret),
            "Producer" => Object::string_literal("DocYantra testkit"),
        });
        doc.trailer.set("Info", info_id);
    }
    if has("xmp_metadata_removed") {
        let xmp = format!(
            "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\
             <x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF \
             xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
             <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\
             <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{secret}</rdf:li></rdf:Alt>\
             </dc:title></rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>"
        );
        let catalog_xmp = doc.add_object(Stream::new(
            dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
            xmp.clone().into_bytes(),
        ));
        catalog.set("Metadata", catalog_xmp);
        let page_xmp = doc.add_object(flate_stream(
            dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
            xmp.as_bytes(),
        ));
        page.set("Metadata", page_xmp);
    }
    if has("attachments_removed") {
        let plain = doc.add_object(Stream::new(
            dictionary! { "Type" => "EmbeddedFile" },
            format!("plain attachment: {secret}").into_bytes(),
        ));
        let compressed = doc.add_object(flate_stream(
            dictionary! { "Type" => "EmbeddedFile" },
            format!("compressed attachment: {secret}").as_bytes(),
        ));
        let file_name = format!("{secret}.txt");
        let plain_spec = doc.add_object(dictionary! {
            "Type" => "Filespec",
            "F" => Object::string_literal(file_name.as_str()),
            "UF" => utf16_text(&file_name),
            "EF" => dictionary! { "F" => plain },
        });
        let compressed_spec = doc.add_object(dictionary! {
            "Type" => "Filespec",
            "F" => Object::string_literal("notes.txt"),
            "Desc" => Object::string_literal(secret),
            "EF" => dictionary! { "F" => compressed },
        });
        names.set(
            "EmbeddedFiles",
            dictionary! {
                "Names" => vec![
                    Object::string_literal(file_name.as_str()),
                    plain_spec.into(),
                    Object::string_literal("notes.txt"),
                    compressed_spec.into(),
                ],
            },
        );
        catalog.set("AF", vec![plain_spec.into()]);

        let note = doc.add_object(flate_stream(
            dictionary! { "Type" => "EmbeddedFile" },
            format!("annotation attachment: {secret}").as_bytes(),
        ));
        let note_spec = doc.add_object(dictionary! {
            "Type" => "Filespec",
            "F" => Object::string_literal("note.txt"),
            "EF" => dictionary! { "F" => note },
        });
        let attachment_id = doc.new_object_id();
        let popup_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Popup",
            "Rect" => vec![430.into(), 40.into(), 560.into(), 120.into()],
            "Parent" => attachment_id,
        });
        doc.objects.insert(
            attachment_id,
            Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "FileAttachment",
                "Rect" => vec![400.into(), 40.into(), 420.into(), 60.into()],
                "FS" => note_spec,
                "Contents" => Object::string_literal(secret),
                "Popup" => popup_id,
            }),
        );
        annots.push(attachment_id.into());
        annots.push(popup_id.into());
    }
    if has("bookmarks_removed") {
        let outlines_id = doc.new_object_id();
        let item_id = doc.add_object(dictionary! {
            "Title" => utf16_text(secret),
            "Parent" => outlines_id,
            "Dest" => vec![page_id.into(), "Fit".into()],
        });
        doc.objects.insert(
            outlines_id,
            Object::Dictionary(dictionary! {
                "Type" => "Outlines",
                "First" => item_id,
                "Last" => item_id,
                "Count" => 1,
            }),
        );
        catalog.set("Outlines", outlines_id);
    }
    if has("named_destinations_removed") {
        names.set(
            "Dests",
            dictionary! {
                "Names" => vec![
                    Object::string_literal(secret),
                    vec![page_id.into(), "XYZ".into(), 0.into(), 792.into(), 0.into()].into(),
                ],
            },
        );
        let mut dests = Dictionary::new();
        dests.set(
            secret.as_bytes().to_vec(),
            vec![page_id.into(), "Fit".into()],
        );
        catalog.set("Dests", dests);
        let string_link = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![72.into(), 95.into(), 300.into(), 115.into()],
            "Border" => vec![0.into(), 0.into(), 0.into()],
            "Dest" => Object::string_literal(secret),
        });
        let action_link = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![320.into(), 95.into(), 400.into(), 115.into()],
            "Border" => vec![0.into(), 0.into(), 0.into()],
            "A" => dictionary! {
                "S" => "GoTo",
                "D" => Object::Name(secret.as_bytes().to_vec()),
            },
        });
        annots.push(string_link.into());
        annots.push(action_link.into());
    }
    if has("page_labels_removed") {
        catalog.set(
            "PageLabels",
            dictionary! {
                "Nums" => vec![
                    0.into(),
                    dictionary! {
                        "S" => "D",
                        "P" => Object::string_literal(format!("{secret}-")),
                    }
                    .into(),
                ],
            },
        );
    }
    if has("thumbnails_removed") {
        let samples = secret.as_bytes().to_vec();
        let thumbnail = doc.add_object(Stream::new(
            dictionary! {
                "Width" => samples.len() as i64,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            samples,
        ));
        page.set("Thumb", thumbnail);
    }
    if has("piece_info_removed") {
        let private = doc.add_object(flate_stream(
            dictionary! {},
            format!("private data: {secret}").as_bytes(),
        ));
        page.set(
            "PieceInfo",
            dictionary! {
                "DocYantraTest" => dictionary! {
                    "LastModified" => Object::string_literal("D:20260101000000Z"),
                    "Private" => dictionary! {
                        "Note" => Object::string_literal(secret),
                        "Data" => private,
                    },
                },
            },
        );
        page.set("LastModified", Object::string_literal("D:20260101000000Z"));
    }

    if has("tags_removed") {
        let element = doc.add_object(dictionary! {
            "Type" => "StructElem",
            "S" => "P",
            "Pg" => page_id,
            "T" => utf16_text(secret),
            "ActualText" => Object::string_literal(secret),
        });
        let tree = doc.add_object(dictionary! { "Type" => "StructTreeRoot", "K" => element });
        catalog.set("StructTreeRoot", tree);
        catalog.set("MarkInfo", dictionary! { "Marked" => true });
        page.set("StructParents", 0);
    }
    if has("scripts_removed") {
        let code = doc.add_object(flate_stream(
            dictionary! {},
            format!("var hidden = '{secret}';").as_bytes(),
        ));
        let script = doc.add_object(dictionary! { "S" => "JavaScript", "JS" => code });
        names.set(
            "JavaScript",
            dictionary! { "Names" => vec![Object::string_literal(secret), script.into()] },
        );
        catalog.set("OpenAction", script);
        page.set("AA", dictionary! { "O" => script });
        let link = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![72.into(), 65.into(), 300.into(), 85.into()],
            "A" => dictionary! {
                "S" => "JavaScript",
                "JS" => Object::string_literal(format!("app.alert('{secret}')")),
            },
        });
        annots.push(link.into());
    }
    if has("form_data_removed") {
        let data = doc.add_object(flate_stream(
            dictionary! {},
            format!("<xfa:datasets><name>{secret}</name></xfa:datasets>").as_bytes(),
        ));
        let field = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Tx",
            "T" => Object::string_literal("city"),
            "V" => Object::string_literal("Pune"),
            "Rect" => vec![72.into(), 40.into(), 300.into(), 60.into()],
        });
        annots.push(field.into());
        catalog.set(
            "AcroForm",
            dictionary! {
                "Fields" => vec![field.into()],
                "XFA" => vec![Object::string_literal("datasets"), data.into()],
            },
        );
    }
    if has("hidden_pages_removed") {
        let content = doc.add_object(flate_stream(
            dictionary! {},
            format!("BT /F1 12 Tf 72 720 Td ({secret}) Tj ET").as_bytes(),
        ));
        let mut hidden = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        };
        let outside = doc.add_object(hidden.clone());
        hidden.set("Type", "Template");
        let template = doc.add_object(hidden);
        names.set(
            "Templates",
            dictionary! { "Names" => vec![Object::string_literal(secret), template.into()] },
        );
        let link = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![320.into(), 65.into(), 400.into(), 85.into()],
            "Dest" => vec![outside.into(), "Fit".into()],
        });
        annots.push(link.into());
    }

    if !annots.is_empty() {
        page.set("Annots", annots);
    }
    if !names.is_empty() {
        catalog.set("Names", names);
    }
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

    let mut buf = Vec::new();
    doc.save_to(&mut buf).expect("serialize hidden-copies pdf");
    buf
}

/// Runs pure redaction with the removal of one hidden-document-data carrier
/// skipped, named by its warning code from [`HIDDEN_COPY_CARRIERS`]. The
/// output re-check must then refuse the result; tests use this to prove it.
/// The hook can only make redaction remove less, never skip the re-check, so
/// it returns either an error or an output that passed verification.
pub fn redact_pure_skipping_removal(
    pdf: &[u8],
    areas: &[RedactArea],
    warning_code: &str,
) -> crate::Result<RedactOutput> {
    let carrier = crate::redact_document::DocumentData::from_warning_code(warning_code)
        .ok_or_else(|| {
            crate::PdfCoreError::InvalidInput(format!(
                "{warning_code:?} is not a document-data warning code"
            ))
        })?;
    let hooks = TestHooks {
        skip: Some(carrier),
        change: None,
    };
    crate::redact_pure::redact_pure_inner(pdf, areas, &hooks)
}

/// The check of redacted files on its own: whether `output` is what is left of
/// `source` without `areas`.
pub fn audit_redaction(
    source: &[u8],
    output: &[u8],
    areas: &[RedactArea],
    warnings: &[RedactionWarning],
) -> crate::Result<()> {
    crate::redact_audit::audit(source, output, areas, warnings)
}

/// Reads every page into the list that redaction works on and writes it again
/// with nothing removed. With `rewrite_forms` every form that can be read is
/// written again too; otherwise forms stay as they are where they can.
pub fn rewrite_pages(pdf: &[u8], rewrite_forms: bool) -> crate::Result<Vec<u8>> {
    let mut document = Document::load_mem(pdf)?;
    let mut masks = crate::redact_write::Masks::default();
    for (index, page_id) in (0u32..).zip(document.get_pages().into_values()) {
        let mut content = crate::redact_ir::read_page(&document, page_id, index)?;
        if rewrite_forms {
            content.rewrite_forms();
        }
        crate::redact_write::write_page(&mut document, page_id, index, &content, &[], &mut masks)?;
    }
    document.prune_objects();
    document.renumber_objects();
    let mut output = Vec::new();
    document.save_to(&mut output)?;
    Ok(output)
}

/// A letter as the page-text reader finds it, hidden ones included.
#[derive(Debug, Clone, PartialEq)]
pub struct PageLetter {
    pub text: Option<String>,
    /// Where it stands on its baseline, text rise included.
    pub origin: (f64, f64),
    /// From there to one font size above it.
    pub up: (f64, f64),
    /// Its box on the page.
    pub bounds: crate::redact_types::BoxPts,
}

/// Every letter of a page in painting order.
pub fn page_letters(pdf: &[u8], page_index: u32) -> crate::Result<Vec<PageLetter>> {
    let scan = crate::page_text::LoadedPdf::load(pdf)?.scan_page(page_index)?;
    Ok(scan
        .letters()
        .map(|(glyph, text)| PageLetter {
            text: text.map(str::to_string),
            origin: glyph.baseline,
            up: glyph.up,
            bounds: glyph.bounds,
        })
        .collect())
}

/// A PDF text string in UTF-16BE with a byte-order mark.
pub fn utf16_text(text: &str) -> Object {
    let mut bytes = vec![0xFE, 0xFF];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_be_bytes());
    }
    Object::String(bytes, StringFormat::Hexadecimal)
}

/// A stream whose `data` is stored Flate-compressed.
pub fn flate_stream(mut dict: Dictionary, data: &[u8]) -> Stream {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).expect("compress stream");
    dict.set("Filter", "FlateDecode");
    Stream::new(dict, encoder.finish().expect("finish compressed stream"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_pdf_is_loadable() {
        let bytes = sample_pdf(&["Page one", "Page two"]);
        let doc = Document::load_mem(&bytes).expect("load sample");
        assert_eq!(doc.get_pages().len(), 2);
    }
}
