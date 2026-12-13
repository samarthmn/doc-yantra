//! DK-23: metadata read and write keep the Info dictionary and XMP in step.

use lopdf::{Document, Object, Stream, dictionary};
use pdf_core::meta::{self, FieldUpdate, MetadataUpdate, PdfMetadata};
use pdf_core::testkit::sample_pdf;

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const DC: &str = "http://purl.org/dc/elements/1.1/";
const PDF: &str = "http://ns.adobe.com/pdf/1.3/";
const XMP: &str = "http://ns.adobe.com/xap/1.0/";
const PDFAID: &str = "http://www.aiim.org/pdfa/ns/id/";

/// A packet in the shape real producers write: element and attribute forms,
/// plus a PDF/A identification that must survive edits.
const PACKET: &str = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
  <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
    <rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/">
      <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Old title</rdf:li></rdf:Alt></dc:title>
      <dc:creator><rdf:Seq><rdf:li>Old author</rdf:li></rdf:Seq></dc:creator>
    </rdf:Description>
    <rdf:Description rdf:about="" xmlns:pdf="http://ns.adobe.com/pdf/1.3/" pdf:Producer="Old producer"/>
    <rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/">
      <pdfaid:part>2</pdfaid:part>
      <pdfaid:conformance>B</pdfaid:conformance>
    </rdf:Description>
  </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

fn pdf_with_xmp() -> Vec<u8> {
    let src = sample_pdf(&["metadata page"]);
    let mut doc = Document::load_mem(&src).expect("load sample");
    let metadata = doc.add_object(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        PACKET.as_bytes().to_vec(),
    ));
    let info = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Old title"),
        "Author" => Object::string_literal("Old author"),
        "Producer" => Object::string_literal("Old producer"),
    });
    doc.trailer.set("Info", info);
    let root = doc
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .expect("root");
    doc.get_dictionary_mut(root)
        .expect("catalog")
        .set("Metadata", metadata);
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save");
    out
}

fn packet(bytes: &[u8]) -> Option<String> {
    let doc = Document::load_mem(bytes).expect("load");
    let catalog = doc.catalog().expect("catalog");
    let id = catalog
        .get(b"Metadata")
        .ok()?
        .as_reference()
        .expect("metadata reference");
    let stream = doc
        .get_object(id)
        .expect("metadata")
        .as_stream()
        .expect("stream");
    let content = stream
        .decompressed_content()
        .unwrap_or_else(|_| stream.content.clone());
    Some(String::from_utf8(content).expect("UTF-8 packet"))
}

/// Every value of one XMP property, element or attribute form.
fn xmp_values(packet: &str, namespace: &str, name: &str) -> Vec<String> {
    let doc = roxmltree::Document::parse(packet).expect("packet parses");
    let mut values = Vec::new();
    for description in doc
        .descendants()
        .filter(|node| node.has_tag_name((RDF, "Description")))
    {
        if let Some(value) = description.attribute((namespace, name)) {
            values.push(value.to_string());
        }
        for property in description
            .children()
            .filter(|node| node.has_tag_name((namespace, name)))
        {
            let items: Vec<String> = property
                .descendants()
                .filter(|node| node.has_tag_name((RDF, "li")))
                .map(|node| node.text().unwrap_or_default().to_string())
                .collect();
            if items.is_empty() {
                values.push(property.text().unwrap_or_default().to_string());
            } else {
                values.extend(items);
            }
        }
    }
    values
}

fn set(value: &str) -> FieldUpdate {
    FieldUpdate::Set(value.to_string())
}

#[test]
fn metadata_round_trip() {
    let src = pdf_with_xmp();
    let before = meta::read_metadata(&src).expect("read");
    assert!(before.has_xmp);
    assert_eq!(before.metadata.title.as_deref(), Some("Old title"));

    let update = MetadataUpdate {
        title: set("Rapport – été <draft> & \"final\""),
        author: set("Asha Rao"),
        subject: set("Quarterly results"),
        keywords: set("finance, q3; board"),
        creator: set("DocKosha"),
        producer: set("DocYantra"),
    };
    let out = meta::update_metadata(&src, &update).expect("update");
    let report = meta::read_metadata(&out).expect("read back");
    assert!(report.has_xmp);
    let expected = PdfMetadata {
        title: Some("Rapport – été <draft> & \"final\"".into()),
        author: Some("Asha Rao".into()),
        subject: Some("Quarterly results".into()),
        keywords: Some("finance, q3; board".into()),
        creator: Some("DocKosha".into()),
        producer: Some("DocYantra".into()),
    };
    assert_eq!(report.metadata, expected);

    let xmp = packet(&out).expect("XMP packet kept");
    assert_eq!(
        xmp_values(&xmp, DC, "title"),
        vec![expected.title.clone().unwrap()]
    );
    assert_eq!(
        xmp_values(&xmp, DC, "creator"),
        vec!["Asha Rao".to_string()]
    );
    assert_eq!(
        xmp_values(&xmp, DC, "description"),
        vec!["Quarterly results".to_string()]
    );
    assert_eq!(
        xmp_values(&xmp, PDF, "Keywords"),
        vec!["finance, q3; board".to_string()]
    );
    assert_eq!(
        xmp_values(&xmp, DC, "subject"),
        vec!["finance", "q3", "board"]
    );
    assert_eq!(
        xmp_values(&xmp, XMP, "CreatorTool"),
        vec!["DocKosha".to_string()]
    );
    assert_eq!(
        xmp_values(&xmp, PDF, "Producer"),
        vec!["DocYantra".to_string()]
    );
    assert_eq!(
        xmp_values(&xmp, PDFAID, "part"),
        vec!["2".to_string()],
        "other XMP stays"
    );
    assert!(
        xmp.starts_with("<?xpacket begin="),
        "the packet wrapper stays"
    );

    // Clearing removes the field from both places; untouched fields stay.
    let cleared = meta::update_metadata(
        &out,
        &MetadataUpdate {
            title: FieldUpdate::Clear,
            ..MetadataUpdate::default()
        },
    )
    .expect("clear title");
    let report = meta::read_metadata(&cleared).expect("read cleared");
    assert_eq!(report.metadata.title, None);
    assert_eq!(report.metadata.author.as_deref(), Some("Asha Rao"));
    let xmp = packet(&cleared).expect("packet");
    assert!(xmp_values(&xmp, DC, "title").is_empty());
    assert_eq!(
        xmp_values(&xmp, DC, "creator"),
        vec!["Asha Rao".to_string()]
    );
}

#[test]
fn set_metadata_syncs_xmp_and_files_without_xmp_stay_without() {
    let out = meta::set_metadata(
        &pdf_with_xmp(),
        &PdfMetadata {
            title: Some("New".into()),
            ..PdfMetadata::default()
        },
    )
    .expect("set");
    let xmp = packet(&out).expect("packet");
    assert_eq!(xmp_values(&xmp, DC, "title"), vec!["New".to_string()]);
    assert!(
        xmp_values(&xmp, DC, "creator").is_empty(),
        "None clears in set_metadata"
    );
    assert!(xmp_values(&xmp, PDF, "Producer").is_empty());

    let plain = sample_pdf(&["no xmp"]);
    let out = meta::update_metadata(
        &plain,
        &MetadataUpdate {
            title: set("T"),
            ..MetadataUpdate::default()
        },
    )
    .expect("update plain");
    let report = meta::read_metadata(&out).expect("read");
    assert!(!report.has_xmp, "no packet is invented");
    assert_eq!(report.metadata.title.as_deref(), Some("T"));
}

#[test]
fn broken_xmp_is_replaced_with_a_fresh_packet() {
    let src = pdf_with_xmp();
    let mut doc = Document::load_mem(&src).expect("load");
    let id = doc
        .catalog()
        .expect("catalog")
        .get(b"Metadata")
        .and_then(Object::as_reference)
        .expect("id");
    doc.get_object_mut(id)
        .expect("stream")
        .as_stream_mut()
        .expect("stream")
        .set_content(b"<x:xmpmeta><unclosed>".to_vec());
    let mut broken = Vec::new();
    doc.save_to(&mut broken).expect("save");

    let out = meta::update_metadata(
        &broken,
        &MetadataUpdate {
            title: set("Fresh"),
            ..MetadataUpdate::default()
        },
    )
    .expect("update");
    let xmp = packet(&out).expect("packet");
    assert_eq!(xmp_values(&xmp, DC, "title"), vec!["Fresh".to_string()]);
    assert_eq!(
        xmp_values(&xmp, DC, "creator"),
        vec!["Old author".to_string()],
        "Info values fill the new packet"
    );
}

#[test]
fn metadata_guards_protected_files() {
    let src = sample_pdf(&["one"]);
    let protected = meta::encrypt(&src, "user-secret", "owner-secret").expect("encrypt");
    let owner_only = meta::encrypt(&src, "", "owner-secret").expect("encrypt owner only");
    for bytes in [&protected, &owner_only] {
        let error = meta::update_metadata(
            bytes,
            &MetadataUpdate {
                title: set("x"),
                ..MetadataUpdate::default()
            },
        )
        .expect_err("protected files are not rewritten");
        assert_eq!(error.stable_code(), "password_protected");
    }
    let error = meta::read_metadata(&protected).expect_err("cannot open without the password");
    assert_eq!(error.stable_code(), "password_protected");
    let report = meta::read_metadata(&owner_only).expect("opens without a password");
    assert!(!report.has_xmp);
    let error = meta::read_metadata(b"not a pdf").expect_err("not a PDF");
    assert_eq!(error.stable_code(), "invalid_input");
}
