//! Fixture builders shared by unit and integration tests. Compiled into the
//! library so `tests/*.rs` can use them; not part of the stable public API.
//!
//! Fixtures are assembled as real OPC (ZIP) packages so they exercise the same
//! [`crate::opc`] path production files take.

use std::io::{Cursor, Write};
use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

// A tiny project-authored image keeps this test-only helper self-contained.
// Fixture-dependent integration corpora remain private and are not needed by
// the public library or its generated package.
const SYNTHETIC_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31, 0,
    5, 0, 1, 255, 137, 153, 61, 29, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

/// The namespace declarations placed on the root of every generated
/// `document.xml` so fixtures can use any common OOXML prefix.
pub const DOC_NAMESPACES: &str = concat!(
    r#" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#,
    r#" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#,
    r#" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006""#,
    r#" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math""#,
    r#" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing""#,
    r#" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main""#,
    r#" xmlns:v="urn:schemas-microsoft-com:vml""#,
);

/// Zips the given `(part_name, bytes)` entries into an OPC package (Deflate).
pub fn zip_package(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut zw = ZipWriter::new(Cursor::new(&mut buf));
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, data) in parts {
            zw.start_file(*name, opts).expect("start_file");
            zw.write_all(data).expect("write part");
        }
        zw.finish().expect("finish zip");
    }
    buf
}

/// The same package with its one picture, `…/media/image1.png`, replaced by
/// `picture` stored as `image1.{extension}` under `content_type`; the
/// relationships that pointed at the PNG point at the new part (DK-22: the
/// same file with a GIF or TIFF in place of the PNG).
pub fn with_picture(
    package: &[u8],
    picture: &[u8],
    extension: &str,
    content_type: &str,
) -> Vec<u8> {
    let source = crate::opc::Package::open(package).expect("open package");
    let renamed = format!("media/image1.{extension}");
    let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
    for name in source.part_names() {
        let bytes = source.part(name).expect("listed part");
        let part = if name.ends_with("media/image1.png") {
            (name.replace("media/image1.png", &renamed), picture.to_vec())
        } else if name.ends_with(".rels") {
            let text = std::str::from_utf8(bytes).expect("UTF-8 relationships");
            (
                name.to_string(),
                text.replace("media/image1.png", &renamed).into_bytes(),
            )
        } else if name == "[content_types].xml" {
            let text = std::str::from_utf8(bytes).expect("UTF-8 content types");
            let default = format!(
                r#"<Default Extension="{extension}" ContentType="{content_type}"/></Types>"#
            );
            (
                name.to_string(),
                text.replace("</Types>", &default).into_bytes(),
            )
        } else {
            (name.to_string(), bytes.to_vec())
        };
        parts.push(part);
    }
    let parts: Vec<(&str, &[u8])> = parts
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
        .collect();
    zip_package(&parts)
}

/// The same package with the one occurrence of `from` in the text part
/// `part` replaced by `to`.
pub fn replace_in_part(package: &[u8], part: &str, from: &str, to: &str) -> Vec<u8> {
    let source = crate::opc::Package::open(package).expect("open package");
    let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
    for name in source.part_names() {
        let bytes = source.part(name).expect("listed part");
        if name == part {
            let text = std::str::from_utf8(bytes).expect("UTF-8 part");
            assert_eq!(text.matches(from).count(), 1, "{from} in {part}");
            parts.push((name.to_string(), text.replace(from, to).into_bytes()));
        } else {
            parts.push((name.to_string(), bytes.to_vec()));
        }
    }
    let parts: Vec<(&str, &[u8])> = parts
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
        .collect();
    zip_package(&parts)
}

/// A picture a laid-out page draws, for placement tests (DK-22).
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedPicture {
    /// x, y, width and height in points, the offsets of any clips and
    /// styled groups around the picture added in.
    pub rect: [f64; 4],
    /// The transforms around the picture, outermost first.
    pub transforms: Vec<[f64; 6]>,
    /// The source crop of a cropped picture.
    pub crop: Option<[f64; 4]>,
    /// The decoded image the picture draws.
    pub image: crate::layout::ImageId,
}

/// Every picture in `items`, in drawing order, however deeply nested.
pub fn placed_pictures(items: &[crate::layout::Positioned]) -> Vec<PlacedPicture> {
    use crate::layout::Item;

    fn walk(
        item: &Item,
        origin: (f64, f64),
        transforms: &mut Vec<[f64; 6]>,
        out: &mut Vec<PlacedPicture>,
    ) {
        match item {
            Item::Image {
                w_pt,
                h_pt,
                image_id,
            } => out.push(PlacedPicture {
                rect: [origin.0, origin.1, *w_pt, *h_pt],
                transforms: transforms.clone(),
                crop: None,
                image: *image_id,
            }),
            Item::CroppedImage {
                w_pt,
                h_pt,
                image_id,
                crop,
            } => out.push(PlacedPicture {
                rect: [origin.0, origin.1, *w_pt, *h_pt],
                transforms: transforms.clone(),
                crop: Some(*crop),
                image: *image_id,
            }),
            Item::Transform { matrix, item } => {
                transforms.push(*matrix);
                walk(item, origin, transforms, out);
                transforms.pop();
            }
            Item::Clip { items, .. } | Item::Styled { items, .. } => {
                for child in items {
                    let origin = (origin.0 + child.x_pt, origin.1 + child.y_pt);
                    walk(&child.item, origin, transforms, out);
                }
            }
            _ => {}
        }
    }

    let mut out = Vec::new();
    for positioned in items {
        walk(
            &positioned.item,
            (positioned.x_pt, positioned.y_pt),
            &mut Vec::new(),
            &mut out,
        );
    }
    out
}

/// Wraps body-level XML in a complete `word/document.xml` (with a final section).
pub fn wrap_document(body_inner: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document{ns}><w:body>{body}</w:body></w:document>"#,
        ns = DOC_NAMESPACES,
        body = body_inner,
    )
}

/// Wraps run/paragraph XML in a complete `word/styles.xml` document.
pub fn wrap_styles(inner: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles{ns}>{inner}</w:styles>"#,
        ns = DOC_NAMESPACES,
    )
}

/// Wraps level XML in a complete `word/numbering.xml` document.
pub fn wrap_numbering(inner: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering{ns}>{inner}</w:numbering>"#,
        ns = DOC_NAMESPACES,
    )
}

const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;

const ROOT_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

/// Builds a complete, openable minimal `.docx` package around body XML.
pub fn minimal_docx(body_inner: &str) -> Vec<u8> {
    let document = wrap_document(body_inner);
    zip_package(&[
        ("[Content_Types].xml", CONTENT_TYPES.as_bytes()),
        ("_rels/.rels", ROOT_RELS.as_bytes()),
        ("word/document.xml", document.as_bytes()),
    ])
}

const IMAGE_CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;

const IMAGE_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdImg" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/>
</Relationships>"#;

fn image_docx(body_inner: &str) -> Vec<u8> {
    let document = wrap_document(body_inner);
    zip_package(&[
        ("[Content_Types].xml", IMAGE_CONTENT_TYPES.as_bytes()),
        ("_rels/.rels", ROOT_RELS.as_bytes()),
        ("word/document.xml", document.as_bytes()),
        ("word/_rels/document.xml.rels", IMAGE_RELS.as_bytes()),
        ("word/media/image1.png", SYNTHETIC_PNG),
    ])
}

#[allow(clippy::too_many_arguments)]
fn picture_anchor(
    horizontal_origin: &str,
    horizontal_position: &str,
    vertical_origin: &str,
    vertical_position: &str,
    width_emu: i64,
    height_emu: i64,
    wrap: &str,
    relative_height: u32,
) -> String {
    format!(
        r#"<w:drawing><wp:anchor simplePos="0" relativeHeight="{relative_height}" behindDoc="0" allowOverlap="1" distT="0" distB="114300" distL="114300" distR="114300"><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="{horizontal_origin}">{horizontal_position}</wp:positionH><wp:positionV relativeFrom="{vertical_origin}">{vertical_position}</wp:positionV><wp:extent cx="{width_emu}" cy="{height_emu}"/>{wrap}<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><a:blip r:embed="rIdImg"/></a:graphicData></a:graphic></wp:anchor></w:drawing>"#
    )
}

/// Margin/top-left page float with enough body text to exercise wrap release.
pub fn margin_top_left_float_docx() -> Vec<u8> {
    let anchor = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        977_900,
        977_900,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        1,
    );
    let lead = (0..9)
        .map(|index| {
            format!(
                "<w:p><w:r><w:t>Wrapped body line {index} with enough words to expose its text window.</w:t></w:r></w:p>"
            )
        })
        .collect::<String>();
    image_docx(&format!(
        "{lead}<w:p><w:r>{anchor}</w:r></w:p><w:p><w:r><w:t>Below float band</w:t></w:r></w:p>"
    ))
}

/// Simultaneous left and right page floats carried by one paragraph.
pub fn opposite_page_floats_docx() -> Vec<u8> {
    let left = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        977_900,
        977_900,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        1,
    );
    let right = picture_anchor(
        "margin",
        "<wp:align>right</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        977_900,
        977_900,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        2,
    );
    image_docx(&format!(
        "<w:p><w:r><w:t>Text in the middle window between simultaneous page floats.</w:t></w:r></w:p><w:p><w:r>{left}{right}</w:r></w:p>"
    ))
}

/// Two same-side page-float exclusions that overlap vertically.
pub fn overlapping_page_floats_docx() -> Vec<u8> {
    let left = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        977_900,
        977_900,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        1,
    );
    image_docx(&format!("<w:p><w:r>{left}{left}</w:r></w:p>"))
}

/// Opposite-side page floats whose combined bands leave under 36pt for text.
pub fn page_floats_without_text_window_docx() -> Vec<u8> {
    let left = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        2_921_000,
        977_900,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        1,
    );
    let right = picture_anchor(
        "margin",
        "<wp:align>right</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        2_921_000,
        977_900,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        2,
    );
    image_docx(&format!("<w:p><w:r>{left}{right}</w:r></w:p>"))
}

/// Full-width top-and-bottom page band overlapping a side band.
pub fn full_and_side_page_floats_docx() -> Vec<u8> {
    let full = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        254_000,
        977_900,
        "<wp:wrapTopAndBottom/>",
        1,
    );
    let side = picture_anchor(
        "margin",
        "<wp:align>right</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        977_900,
        977_900,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        2,
    );
    image_docx(&format!("<w:p><w:r>{full}{side}</w:r></w:p>"))
}

/// A page-scoped top-and-bottom float that moves all intersecting body text below it.
pub fn page_top_bottom_float_docx() -> Vec<u8> {
    let full = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        254_000,
        914_400,
        "<wp:wrapTopAndBottom/>",
        1,
    );
    image_docx(&format!(
        "<w:p><w:r><w:t>Body below page band</w:t></w:r></w:p><w:p><w:r>{full}</w:r></w:p>"
    ))
}

/// Page-relative centered positioning on both axes.
pub fn page_center_float_docx() -> Vec<u8> {
    let centered = picture_anchor(
        "page",
        "<wp:align>center</wp:align>",
        "page",
        "<wp:align>center</wp:align>",
        254_000,
        254_000,
        "<wp:wrapNone/>",
        1,
    );
    image_docx(&format!("<w:p><w:r>{centered}</w:r></w:p>"))
}

/// Column-offset, paragraph-relative top-and-bottom float (file-1 anchor C shape).
pub fn paragraph_column_top_bottom_float_docx() -> Vec<u8> {
    let anchor = picture_anchor(
        "column",
        "<wp:posOffset>1931670</wp:posOffset>",
        "paragraph",
        "<wp:posOffset>6985</wp:posOffset>",
        254_000,
        241_300,
        "<wp:wrapTopAndBottom/>",
        1,
    );
    image_docx(&format!(
        "<w:p><w:r>{anchor}</w:r></w:p><w:p><w:r><w:t>Text below top-and-bottom band</w:t></w:r></w:p>"
    ))
}

/// Paragraph-relative top-and-bottom anchor authored after visible wrapped text.
pub fn paragraph_top_bottom_anchor_after_text_docx() -> Vec<u8> {
    let anchor = picture_anchor(
        "column",
        "<wp:posOffset>0</wp:posOffset>",
        "paragraph",
        "<wp:posOffset>0</wp:posOffset>",
        254_000,
        914_400,
        "<wp:wrapTopAndBottom/>",
        1,
    );
    let text =
        "Visible text in this anchored paragraph must begin below the full-width image band. "
            .repeat(12);
    image_docx(&format!(
        "<w:p><w:r><w:t xml:space=\"preserve\">{text}</w:t>{anchor}</w:r></w:p>"
    ))
}

/// Paragraph-relative top-and-bottom anchor with controllable source order and
/// authored y offset. This keeps the visual inputs identical while tests prove
/// that wrap geometry, rather than the drawing's XML position, drives layout.
pub fn paragraph_top_bottom_anchor_order_docx(
    anchor_after_text: bool,
    y_emu: i64,
    text: &str,
    trailing_paragraph: Option<&str>,
) -> Vec<u8> {
    let anchor = picture_anchor(
        "column",
        "<wp:posOffset>0</wp:posOffset>",
        "paragraph",
        &format!("<wp:posOffset>{y_emu}</wp:posOffset>"),
        254_000,
        254_000,
        "<wp:wrapTopAndBottom/>",
        1,
    );
    let text_run = format!("<w:r><w:t xml:space=\"preserve\">{text}</w:t></w:r>");
    let paragraph = if anchor_after_text {
        format!("<w:p>{text_run}<w:r>{anchor}</w:r></w:p>")
    } else {
        format!("<w:p><w:r>{anchor}</w:r>{text_run}</w:p>")
    };
    let trailing = trailing_paragraph
        .map(|text| format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>"))
        .unwrap_or_default();
    image_docx(&format!("{paragraph}{trailing}"))
}

/// Paragraph-relative top-and-bottom anchor with explicit paragraph after-spacing.
pub fn paragraph_top_bottom_anchor_with_after_spacing_docx(after_twips: u32) -> Vec<u8> {
    let anchor = picture_anchor(
        "column",
        "<wp:posOffset>0</wp:posOffset>",
        "paragraph",
        "<wp:posOffset>0</wp:posOffset>",
        254_000,
        254_000,
        "<wp:wrapTopAndBottom/>",
        1,
    );
    image_docx(&format!(
        r#"<w:p><w:pPr><w:spacing w:after="{after_twips}"/></w:pPr><w:r>{anchor}</w:r></w:p><w:p><w:r><w:t>After spaced band</w:t></w:r></w:p>"#
    ))
}

/// Two paragraph-relative floats in one paragraph, outside the bounded envelope.
pub fn two_paragraph_floats_docx() -> Vec<u8> {
    let anchor = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "paragraph",
        "<wp:posOffset>0</wp:posOffset>",
        254_000,
        254_000,
        "<wp:wrapNone/>",
        1,
    );
    image_docx(&format!("<w:p><w:r>{anchor}{anchor}</w:r></w:p>"))
}

/// An anchored drawing governed by a two-column final section.
pub fn multicolumn_anchor_docx() -> Vec<u8> {
    let anchor = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "paragraph",
        "<wp:posOffset>0</wp:posOffset>",
        254_000,
        254_000,
        "<wp:wrapNone/>",
        1,
    );
    image_docx(&format!(
        "<w:p><w:r>{anchor}</w:r></w:p><w:sectPr><w:cols w:num=\"2\"/></w:sectPr>"
    ))
}

/// Text-relative left floating table with file-1's 187-twip right clearance.
pub fn floating_table_side_wrap_docx(table_width_twips: u32) -> Vec<u8> {
    let filler = "side wrapped words ".repeat(30);
    minimal_docx(&format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="{table_width_twips}" w:type="dxa"/><w:tblpPr w:vertAnchor="text" w:horzAnchor="text" w:tblpX="0" w:tblpY="1" w:rightFromText="187"/></w:tblPr><w:tblGrid><w:gridCol w:w="{table_width_twips}"/></w:tblGrid><w:tr><w:tc><w:p><w:r><w:t>Floating table</w:t></w:r></w:p><w:p><w:r><w:t>Second table row</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>{filler}</w:t></w:r></w:p><w:p><w:r><w:t>Below floating table</w:t></w:r></w:p>"#
    ))
}

/// A page float near a pagination boundary whose page assignment oscillates.
pub fn non_convergent_page_float_docx() -> Vec<u8> {
    let anchor = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        3_810_000,
        5_080_000,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        1,
    );
    let lead = (0..20)
        .map(|index| {
            format!(
                "<w:p><w:r><w:t>Boundary {index} {}</w:t></w:r></w:p>",
                "boundary words ".repeat(10)
            )
        })
        .collect::<String>();
    image_docx(&format!("{lead}<w:p><w:r>{anchor}</w:r></w:p>"))
}

/// A page float where reflow grows the first paragraph past the band bottom.
/// The sentinel paragraph must use its new Y, not the previous pass's stale Y.
pub fn stale_page_band_schedule_docx() -> Vec<u8> {
    let anchor = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        2_921_000,
        698_500,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        1,
    );
    let growing = "Growing paragraph words for the page band fixpoint. ".repeat(5);
    image_docx(&format!(
        "<w:p><w:r><w:t>{growing}</w:t></w:r></w:p><w:p><w:r><w:t>Schedule sentinel</w:t></w:r></w:p><w:p><w:r>{anchor}</w:r></w:p>"
    ))
}

/// Two vertically disjoint left page-float bands crossed by one long paragraph.
pub fn disjoint_left_page_floats_docx() -> Vec<u8> {
    let upper = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:posOffset>0</wp:posOffset>",
        977_900,
        635_000,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        1,
    );
    let lower = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:posOffset>2540000</wp:posOffset>",
        977_900,
        635_000,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        2,
    );
    let body =
        "Disjoint band paragraph words keep flowing across both separated exclusion regions. "
            .repeat(25);
    image_docx(&format!(
        "<w:p><w:r><w:t>{body}</w:t></w:r></w:p><w:p><w:r>{upper}{lower}</w:r></w:p>"
    ))
}

/// A continuous two-column boundary carried by the anchored paragraph itself.
pub fn continuous_multicolumn_anchor_docx() -> Vec<u8> {
    let anchor = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "paragraph",
        "<wp:posOffset>0</wp:posOffset>",
        254_000,
        254_000,
        "<wp:wrapNone/>",
        1,
    );
    image_docx(&format!(
        r#"<w:p><w:r><w:t>Single-column lead</w:t></w:r></w:p><w:p><w:pPr><w:sectPr><w:type w:val="continuous"/><w:cols w:num="2"/></w:sectPr></w:pPr><w:r>{anchor}</w:r></w:p><w:sectPr><w:cols w:num="1"/></w:sectPr>"#
    ))
}

/// Paragraph-relative vertical anchor whose horizontal origin is the page box.
pub fn paragraph_float_with_page_horizontal_origin_docx(aligned: bool) -> Vec<u8> {
    let horizontal = if aligned {
        "<wp:align>right</wp:align>"
    } else {
        "<wp:posOffset>228600</wp:posOffset>"
    };
    let anchor = picture_anchor(
        "page",
        horizontal,
        "paragraph",
        "<wp:posOffset>0</wp:posOffset>",
        254_000,
        254_000,
        "<wp:wrapNone/>",
        1,
    );
    image_docx(&format!("<w:p><w:r>{anchor}</w:r></w:p>"))
}

/// Page float in a vertically centered or bottom-aligned body section.
pub fn vertically_aligned_body_page_float_docx(alignment: &str) -> Vec<u8> {
    let anchor = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        977_900,
        977_900,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        1,
    );
    image_docx(&format!(
        r#"<w:p><w:r><w:t>Vertically aligned body text</w:t></w:r></w:p><w:p><w:r>{anchor}</w:r></w:p><w:sectPr><w:vAlign w:val="{alignment}"/></w:sectPr>"#
    ))
}

/// A page float carried by a continuous, vertically aligned section boundary.
/// The final top-aligned section would otherwise swallow this unsupported span.
pub fn continuous_vertically_aligned_page_float_docx(alignment: &str) -> Vec<u8> {
    let anchor = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        977_900,
        977_900,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        1,
    );
    image_docx(&format!(
        r#"<w:p><w:pPr><w:sectPr><w:type w:val="continuous"/><w:vAlign w:val="{alignment}"/></w:sectPr></w:pPr><w:r><w:t>Continuous vertically aligned text</w:t>{anchor}</w:r></w:p><w:sectPr><w:vAlign w:val="top"/></w:sectPr>"#
    ))
}

/// A long paragraph begins near the bottom of page one under a lower side
/// band, then continues onto page two where that page-one band must not apply.
pub fn cross_page_page_float_band_docx() -> Vec<u8> {
    let anchor = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:posOffset>7315200</wp:posOffset>",
        977_900,
        914_400,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        1,
    );
    let lead = (0..43)
        .map(|index| format!("<w:p><w:r><w:t>Cross-page lead {index}</w:t></w:r></w:p>"))
        .collect::<String>();
    let body = "Continuation words must use only the bands on their physical page. ".repeat(90);
    image_docx(&format!(
        "<w:p><w:r>{anchor}</w:r></w:p>{lead}<w:p><w:r><w:t>{body}</w:t></w:r></w:p>"
    ))
}

/// A full-width band ends exactly where a left-side band begins. Lines moved
/// below the first exclusion must be rebroken against the second exclusion.
pub fn stacked_full_then_side_page_floats_docx() -> Vec<u8> {
    let full = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        254_000,
        762_000,
        r#"<wp:wrapTopAndBottom/>"#,
        1,
    );
    let side = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:posOffset>876300</wp:posOffset>",
        977_900,
        1_016_000,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        2,
    );
    let body = "Shifted side-band text must be narrowed after full-band clearance. ".repeat(8);
    image_docx(&format!(
        "<w:p><w:r><w:t>{body}</w:t></w:r></w:p><w:p><w:r>{full}{side}</w:r></w:p>"
    ))
}

/// Floating table with independently authored horizontal origin and offset.
pub fn floating_table_origin_docx(horizontal_anchor: &str, x_twips: i32) -> Vec<u8> {
    let filler = "Resolved-origin following words ".repeat(20);
    minimal_docx(&format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="2880" w:type="dxa"/><w:tblpPr w:vertAnchor="text" w:horzAnchor="{horizontal_anchor}" w:tblpX="{x_twips}" w:tblpY="0" w:rightFromText="187"/></w:tblPr><w:tblGrid><w:gridCol w:w="2880"/></w:tblGrid><w:tr><w:tc><w:p><w:r><w:t>Resolved origin table</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>{filler}</w:t></w:r></w:p>"#
    ))
}

/// Floating table with independently authored left/right/bottom text distances.
pub fn floating_table_distances_docx(
    side: &str,
    left_twips: u32,
    right_twips: u32,
    bottom_twips: u32,
) -> Vec<u8> {
    let x_twips = if side == "right" { 6480 } else { 0 };
    let filler = "distance flow words ".repeat(90);
    minimal_docx(&format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="2880" w:type="dxa"/><w:tblpPr w:vertAnchor="text" w:horzAnchor="text" w:tblpX="{x_twips}" w:tblpY="0" w:leftFromText="{left_twips}" w:rightFromText="{right_twips}" w:bottomFromText="{bottom_twips}"/></w:tblPr><w:tblGrid><w:gridCol w:w="2880"/></w:tblGrid><w:tr><w:tc><w:p><w:r><w:t>Distance table</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>{filler}</w:t></w:r></w:p>"#
    ))
}

/// Left-hugging floating table followed by a first-line-indented paragraph.
pub fn floating_table_first_line_indent_docx() -> Vec<u8> {
    let filler = "first-line indent beside a floating table ".repeat(30);
    minimal_docx(&format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="2880" w:type="dxa"/><w:tblpPr w:vertAnchor="text" w:horzAnchor="text" w:tblpX="0" w:tblpY="0" w:rightFromText="180"/></w:tblPr><w:tblGrid><w:gridCol w:w="2880"/></w:tblGrid><w:tr><w:trPr><w:trHeight w:val="1440" w:hRule="exact"/></w:trPr><w:tc><w:p><w:r><w:t>Indent table</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:pPr><w:ind w:firstLine="432"/></w:pPr><w:r><w:t>{filler}</w:t></w:r></w:p>"#
    ))
}

/// One left page band with less than 36pt remaining; no opposite band exists.
pub fn single_narrow_page_float_docx() -> Vec<u8> {
    let anchor = picture_anchor(
        "margin",
        "<wp:align>left</wp:align>",
        "margin",
        "<wp:align>top</wp:align>",
        5_715_000,
        635_000,
        r#"<wp:wrapSquare wrapText="bothSides"/>"#,
        1,
    );
    image_docx(&format!(
        "<w:p><w:r><w:t>Narrow surviving text window</w:t></w:r></w:p><w:p><w:r>{anchor}</w:r></w:p>"
    ))
}

/// Floating table used to freeze legacy block-flow height semantics.
pub fn floating_table_block_flow_docx(
    table_width_twips: u32,
    vertical_anchor: &str,
    side_clearance_twips: u32,
) -> Vec<u8> {
    minimal_docx(&format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="{table_width_twips}" w:type="dxa"/><w:tblpPr w:vertAnchor="{vertical_anchor}" w:horzAnchor="text" w:tblpX="0" w:tblpY="1" w:leftFromText="{side_clearance_twips}" w:rightFromText="0"/></w:tblPr><w:tblGrid><w:gridCol w:w="{table_width_twips}"/></w:tblGrid><w:tr><w:tc><w:p><w:r><w:t>Legacy block table</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:t>Legacy next paragraph</w:t></w:r></w:p>"#
    ))
}

/// Builds a compact Google-Docs-style DOCX conformance fixture.
///
/// The package intentionally combines producer idioms that are individually
/// invisible or supported in final view, so parser regressions cannot silently
/// shrink the profile envelope again.
pub fn gdocs_paragraph_docx() -> Vec<u8> {
    let document = wrap_document(
        r#"
        <w:p><w:pPr><w:rPr/></w:pPr><w:r><w:t>GDocs paragraph probe</w:t></w:r></w:p>
        <w:p>
          <w:pPr>
            <w:jc w:val="left"/>
            <w:ind w:firstLine="192.00000000000003"/>
            <w:rPr><w:color w:val="336699"/><w:sz w:val="22.0"/><w:vertAlign w:val="baseline"/></w:rPr>
          </w:pPr>
          <w:r>
            <w:rPr>
              <w:b w:val="0"/><w:i w:val="0"/><w:smallCaps w:val="0"/>
              <w:strike w:val="0"/><w:u w:val="none"/><w:rtl w:val="0"/>
            </w:rPr>
            <w:t>GDocs toggles probe</w:t>
          </w:r>
        </w:p>
        <w:tbl>
          <w:tblPr><w:tblInd w:w="-108.0" w:type="dxa"/></w:tblPr>
          <w:tblGrid>
            <w:gridCol w:w="2400.5"/>
            <w:tblGridChange w:id="1"><w:tblGrid><w:gridCol w:w="2400"/></w:tblGrid></w:tblGridChange>
          </w:tblGrid>
          <w:tr>
            <w:trPr><w:tblHeader w:val="0"/><w:cantSplit w:val="0"/></w:trPr>
            <w:tc><w:tcPr/><w:p><w:r><w:t>GDocs table probe</w:t></w:r></w:p></w:tc>
          </w:tr>
        </w:tbl>
        <w:sectPr>
          <w:footerReference w:type="default" r:id="rIdFooter"/>
          <w:pgNumType w:start="1" w:fmt="decimal"/>
        </w:sectPr>
        "#,
    );
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/footer1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/>
</Types>"#;
    let document_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdFooter" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" Target="footer1.xml"/>
</Relationships>"#;
    let footer = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:ftr{ns}><w:p><w:r><w:t>GDocs footer probe</w:t></w:r></w:p></w:ftr>"#,
        ns = DOC_NAMESPACES,
    );
    zip_package(&[
        ("[Content_Types].xml", content_types),
        ("_rels/.rels", ROOT_RELS.as_bytes()),
        ("word/document.xml", document.as_bytes()),
        ("word/_rels/document.xml.rels", document_rels),
        ("word/footer1.xml", footer.as_bytes()),
    ])
}

/// Namespace declarations placed on every generated PowerPoint slide.
pub const SLIDE_NAMESPACES: &str = concat!(
    r#" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main""#,
    r#" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main""#,
    r#" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#,
);

/// An Office-style theme: the Office colors and fonts, and a format scheme
/// whose styles `p:style` references resolve against (three solid fills,
/// lines of 0.5, 1 and 1.5 pt, and an outer shadow as effect style 3).
pub const PPTX_THEME: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme"><a:themeElements>
<a:clrScheme name="Office"><a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1><a:lt1><a:sysClr val="window" lastClr="FFFFFF"/></a:lt1><a:dk2><a:srgbClr val="44546A"/></a:dk2><a:lt2><a:srgbClr val="E7E6E6"/></a:lt2><a:accent1><a:srgbClr val="4472C4"/></a:accent1><a:accent2><a:srgbClr val="ED7D31"/></a:accent2><a:accent3><a:srgbClr val="A5A5A5"/></a:accent3><a:accent4><a:srgbClr val="FFC000"/></a:accent4><a:accent5><a:srgbClr val="5B9BD5"/></a:accent5><a:accent6><a:srgbClr val="70AD47"/></a:accent6><a:hlink><a:srgbClr val="0563C1"/></a:hlink><a:folHlink><a:srgbClr val="954F72"/></a:folHlink></a:clrScheme>
<a:fontScheme name="Office"><a:majorFont><a:latin typeface="Calibri Light"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont><a:minorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont></a:fontScheme>
<a:fmtScheme name="Office">
<a:fillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"><a:tint val="50000"/></a:schemeClr></a:solidFill><a:solidFill><a:schemeClr val="phClr"><a:shade val="80000"/></a:schemeClr></a:solidFill></a:fillStyleLst>
<a:lnStyleLst><a:ln w="6350" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:prstDash val="solid"/><a:miter lim="800000"/></a:ln><a:ln w="12700" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:prstDash val="solid"/><a:miter lim="800000"/></a:ln><a:ln w="19050" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:prstDash val="solid"/><a:miter lim="800000"/></a:ln></a:lnStyleLst>
<a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst><a:outerShdw blurRad="57150" dist="19050" dir="5400000" algn="ctr" rotWithShape="0"><a:srgbClr val="000000"><a:alpha val="63000"/></a:srgbClr></a:outerShdw></a:effectLst></a:effectStyle></a:effectStyleLst>
<a:bgFillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"><a:tint val="95000"/></a:schemeClr></a:solidFill><a:solidFill><a:schemeClr val="phClr"><a:shade val="80000"/></a:schemeClr></a:solidFill></a:bgFillStyleLst>
</a:fmtScheme></a:themeElements></a:theme>"#;

/// A one-slide deck whose slide shape tree holds `shapes`, with the Office
/// theme of [`PPTX_THEME`].
pub fn one_shape_pptx(shapes: &str) -> Vec<u8> {
    one_shape_pptx_with(shapes, None, &[])
}

/// [`one_shape_pptx`] with the slide's relationships (`Relationship`
/// elements, e.g. `rIdImg` for `media/image1.png`, which is always included)
/// and any extra package parts.
pub fn one_shape_pptx_with(
    shapes: &str,
    slide_relationships: Option<&str>,
    extra_parts: &[(&str, &[u8])],
) -> Vec<u8> {
    pptx_package(shapes, slide_relationships, extra_parts, "")
}

/// [`one_shape_pptx_with`] plus content-type `Override` elements.
fn pptx_package(
    shapes: &str,
    slide_relationships: Option<&str>,
    extra_parts: &[(&str, &[u8])],
    extra_overrides: &str,
) -> Vec<u8> {
    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/><Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/><Override PartName="/ppt/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>{extra_overrides}</Types>"#
    );
    const ROOT_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#;
    const PRESENTATION: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/></p:presentation>"#;
    const PRESENTATION_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/></Relationships>"#;
    let slide = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld{SLIDE_NAMESPACES}><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{shapes}</p:spTree></p:cSld></p:sld>"#
    );
    let slide_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdImg" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/image1.png"/>{}</Relationships>"#,
        slide_relationships.unwrap_or("")
    );
    let mut parts: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", ROOT_RELS.as_bytes()),
        ("ppt/presentation.xml", PRESENTATION.as_bytes()),
        (
            "ppt/_rels/presentation.xml.rels",
            PRESENTATION_RELS.as_bytes(),
        ),
        ("ppt/slides/slide1.xml", slide.as_bytes()),
        ("ppt/slides/_rels/slide1.xml.rels", slide_rels.as_bytes()),
        ("ppt/theme/theme1.xml", PPTX_THEME.as_bytes()),
        ("ppt/media/image1.png", SYNTHETIC_PNG),
    ];
    parts.extend_from_slice(extra_parts);
    zip_package(&parts)
}

/// The width and height, in EMU, of the chart that [`chart_package`] places
/// (432 × 252 pt).
pub const CHART_EXTENT_EMU: (i64, i64) = (5_486_400, 3_200_400);

const CHART_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.drawingml.chart+xml";
const CHART_RELATIONSHIP: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart";

/// A file of `format` holding one chart whose part is `chart_xml`, sized
/// [`CHART_EXTENT_EMU`], with the Office theme of [`PPTX_THEME`]: a Word
/// document with the paragraph "Chart:" and the chart inline in the next
/// paragraph, a one-slide deck with a chart frame, or a workbook whose sheet
/// holds 1 in A1 and anchors the chart at A3 (clear of that cell's text).
pub fn chart_package(format: crate::OfficeFormat, chart_xml: &str) -> Vec<u8> {
    let (cx, cy) = CHART_EXTENT_EMU;
    let chart_ref = r#"<a:graphic xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:id="rIdChart"/></a:graphicData></a:graphic>"#;
    match format {
        crate::OfficeFormat::Pptx => {
            let frame = format!(
                r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="2" name="Chart 1"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="914400" y="914400"/><a:ext cx="{cx}" cy="{cy}"/></p:xfrm>{chart_ref}</p:graphicFrame>"#
            );
            let relationship = format!(
                r#"<Relationship Id="rIdChart" Type="{CHART_RELATIONSHIP}" Target="../charts/chart1.xml"/>"#
            );
            pptx_package(
                &frame,
                Some(&relationship),
                &[("ppt/charts/chart1.xml", chart_xml.as_bytes())],
                &format!(
                    r#"<Override PartName="/ppt/charts/chart1.xml" ContentType="{CHART_CONTENT_TYPE}"/>"#
                ),
            )
        }
        crate::OfficeFormat::Docx => {
            let document = wrap_document(&format!(
                r#"<w:p><w:r><w:t>Chart:</w:t></w:r></w:p><w:p><w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="{cx}" cy="{cy}"/><wp:docPr id="1" name="Chart 1"/>{chart_ref}</wp:inline></w:drawing></w:r></w:p>"#
            ));
            let content_types = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/><Override PartName="/word/charts/chart1.xml" ContentType="{CHART_CONTENT_TYPE}"/></Types>"#
            );
            let document_rels = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdTheme" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/><Relationship Id="rIdChart" Type="{CHART_RELATIONSHIP}" Target="charts/chart1.xml"/></Relationships>"#
            );
            zip_package(&[
                ("[Content_Types].xml", content_types.as_bytes()),
                ("_rels/.rels", ROOT_RELS.as_bytes()),
                ("word/document.xml", document.as_bytes()),
                ("word/_rels/document.xml.rels", document_rels.as_bytes()),
                ("word/theme/theme1.xml", PPTX_THEME.as_bytes()),
                ("word/charts/chart1.xml", chart_xml.as_bytes()),
            ])
        }
        crate::OfficeFormat::Xlsx => {
            const SHEET_NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
            const REL_NS: &str =
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
            let content_types = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/><Override PartName="/xl/drawings/drawing1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawing+xml"/><Override PartName="/xl/charts/chart1.xml" ContentType="{CHART_CONTENT_TYPE}"/></Types>"#
            );
            let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
            let workbook = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="{SHEET_NS}" xmlns:r="{REL_NS}"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#
            );
            let workbook_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/></Relationships>"#;
            let sheet = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="{SHEET_NS}" xmlns:r="{REL_NS}"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData><drawing r:id="rIdDrawing"/></worksheet>"#
            );
            let sheet_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdDrawing" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing" Target="../drawings/drawing1.xml"/></Relationships>"#;
            let drawing = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><xdr:oneCellAnchor><xdr:from><xdr:col>0</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>2</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from><xdr:ext cx="{cx}" cy="{cy}"/><xdr:graphicFrame macro=""><xdr:nvGraphicFramePr><xdr:cNvPr id="2" name="Chart 1"/><xdr:cNvGraphicFramePr/></xdr:nvGraphicFramePr><xdr:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/></xdr:xfrm>{chart_ref}</xdr:graphicFrame><xdr:clientData/></xdr:oneCellAnchor></xdr:wsDr>"#
            );
            let drawing_rels = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdChart" Type="{CHART_RELATIONSHIP}" Target="../charts/chart1.xml"/></Relationships>"#
            );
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
                ("xl/charts/chart1.xml", chart_xml.as_bytes()),
            ])
        }
    }
}

/// Where a SmartArt file made by [`smartart_package`] keeps the relationship
/// that `dsp:dataModelExt/@relId` names (the link to the saved drawing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartArtLink {
    /// In the host part's relationships: the slide, or the Word document or
    /// header part that holds the SmartArt frame.
    Host,
    /// In the data part's own relationships (`diagrams/_rels/data1.xml.rels`).
    Data,
    /// Nowhere: the data part names no saved drawing and none is stored.
    None,
}

/// The width and height, in EMU, of the SmartArt frame that
/// [`smartart_package`] places (432 × 252 pt). In a deck the frame's top-left
/// corner is at 72 pt, 72 pt.
pub const SMARTART_EXTENT_EMU: (i64, i64) = (5_486_400, 3_200_400);

/// The relationship id `dsp:dataModelExt/@relId` names in
/// [`smartart_package`] files.
pub const SMARTART_DRAWING_REL_ID: &str = "rId6";

const DGM_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/diagram";
const DSP_NS: &str = "http://schemas.microsoft.com/office/drawing/2008/diagram";
const DIAGRAM_REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const DIAGRAM_DRAWING_REL: &str =
    "http://schemas.microsoft.com/office/2007/relationships/diagramDrawing";

/// A saved SmartArt drawing part (`diagrams/drawing1.xml`) whose `dsp:spTree`
/// holds `shapes` (`dsp:sp` and `dsp:grpSp` elements), with the namespaces
/// Office declares (`dgm`, `dsp`, `a`, `r`).
pub fn smartart_drawing(shapes: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<dsp:drawing xmlns:dgm="{DGM_NS}" xmlns:dsp="{DSP_NS}" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><dsp:spTree><dsp:nvGrpSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvGrpSpPr/></dsp:nvGrpSpPr><dsp:grpSpPr/>{shapes}</dsp:spTree></dsp:drawing>"#
    )
}

/// The four SmartArt definition parts and the saved drawing, under `folder`
/// (`ppt`, `word` or `xl`), with their content-type overrides.
fn smartart_parts(
    folder: &str,
    drawing_xml: &str,
    link: SmartArtLink,
) -> (Vec<(String, Vec<u8>)>, String) {
    let extension = if link == SmartArtLink::None {
        String::new()
    } else {
        format!(
            r#"<dgm:extLst><a:ext uri="http://schemas.microsoft.com/office/drawing/2008/diagram"><dsp:dataModelExt xmlns:dsp="{DSP_NS}" relId="{SMARTART_DRAWING_REL_ID}" minVer="http://schemas.openxmlformats.org/drawingml/2006/diagram"/></a:ext></dgm:extLst>"#
        )
    };
    let data = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<dgm:dataModel xmlns:dgm="{DGM_NS}" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><dgm:ptLst><dgm:pt modelId="{{5A2D6B31-0D6E-4C55-9C40-000000000000}}" type="doc"><dgm:prSet loTypeId="urn:microsoft.com/office/officeart/2005/8/layout/default" loCatId="list" qsTypeId="urn:microsoft.com/office/officeart/2005/8/quickstyle/simple1" qsCatId="simple" csTypeId="urn:microsoft.com/office/officeart/2005/8/colors/accent1_2" csCatId="accent1"/><dgm:spPr/><dgm:t><a:bodyPr/><a:lstStyle/><a:p><a:endParaRPr lang="en-US"/></a:p></dgm:t></dgm:pt></dgm:ptLst><dgm:cxnLst/><dgm:bg/><dgm:whole/>{extension}</dgm:dataModel>"#
    );
    let layout = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<dgm:layoutDef xmlns:dgm="{DGM_NS}" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" uniqueId="urn:microsoft.com/office/officeart/2005/8/layout/default"><dgm:title val=""/><dgm:desc val=""/><dgm:layoutNode name="diagram"/></dgm:layoutDef>"#
    );
    let style = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<dgm:styleDef xmlns:dgm="{DGM_NS}" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" uniqueId="urn:microsoft.com/office/officeart/2005/8/quickstyle/simple1"><dgm:title val=""/><dgm:desc val=""/></dgm:styleDef>"#
    );
    let colors = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<dgm:colorsDef xmlns:dgm="{DGM_NS}" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" uniqueId="urn:microsoft.com/office/officeart/2005/8/colors/accent1_2"><dgm:title val=""/><dgm:desc val=""/></dgm:colorsDef>"#
    );
    let mut parts = vec![
        (format!("{folder}/diagrams/data1.xml"), data.into_bytes()),
        (
            format!("{folder}/diagrams/layout1.xml"),
            layout.into_bytes(),
        ),
        (
            format!("{folder}/diagrams/quickStyle1.xml"),
            style.into_bytes(),
        ),
        (
            format!("{folder}/diagrams/colors1.xml"),
            colors.into_bytes(),
        ),
    ];
    let mut overrides = format!(
        r#"<Override PartName="/{folder}/diagrams/data1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawingml.diagramData+xml"/><Override PartName="/{folder}/diagrams/layout1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawingml.diagramLayout+xml"/><Override PartName="/{folder}/diagrams/quickStyle1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawingml.diagramStyle+xml"/><Override PartName="/{folder}/diagrams/colors1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawingml.diagramColors+xml"/>"#
    );
    if link != SmartArtLink::None {
        parts.push((
            format!("{folder}/diagrams/drawing1.xml"),
            drawing_xml.as_bytes().to_vec(),
        ));
        overrides.push_str(&format!(
            r#"<Override PartName="/{folder}/diagrams/drawing1.xml" ContentType="application/vnd.ms-office.drawingml.diagramDrawing+xml"/>"#
        ));
    }
    if link == SmartArtLink::Data {
        parts.push((
            format!("{folder}/diagrams/_rels/data1.xml.rels"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="{SMARTART_DRAWING_REL_ID}" Type="{DIAGRAM_DRAWING_REL}" Target="drawing1.xml"/></Relationships>"#
            )
            .into_bytes(),
        ));
    }
    (parts, overrides)
}

/// The relationships from a host part to the SmartArt parts (`rId2` to
/// `rId5`, as Office numbers them, and `rId6` to the drawing when `link` is
/// [`SmartArtLink::Host`]), with targets under `prefix` (`../diagrams/` or
/// `diagrams/`).
fn smartart_host_relationships(prefix: &str, link: SmartArtLink) -> String {
    let mut relationships = format!(
        r#"<Relationship Id="rId2" Type="{DIAGRAM_REL}/diagramData" Target="{prefix}data1.xml"/><Relationship Id="rId3" Type="{DIAGRAM_REL}/diagramLayout" Target="{prefix}layout1.xml"/><Relationship Id="rId4" Type="{DIAGRAM_REL}/diagramQuickStyle" Target="{prefix}quickStyle1.xml"/><Relationship Id="rId5" Type="{DIAGRAM_REL}/diagramColors" Target="{prefix}colors1.xml"/>"#
    );
    if link == SmartArtLink::Host {
        relationships.push_str(&format!(
            r#"<Relationship Id="{SMARTART_DRAWING_REL_ID}" Type="{DIAGRAM_DRAWING_REL}" Target="{prefix}drawing1.xml"/>"#
        ));
    }
    relationships
}

/// The `a:graphic` of a SmartArt frame, naming the four definition parts.
const SMARTART_GRAPHIC: &str = r#"<a:graphic xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/diagram"><dgm:relIds xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:dm="rId2" r:lo="rId3" r:qs="rId4" r:cs="rId5"/></a:graphicData></a:graphic>"#;

/// A Word paragraph holding the SmartArt frame inline, sized
/// [`SMARTART_EXTENT_EMU`], as Word writes it.
fn smartart_word_paragraph() -> String {
    let (cx, cy) = SMARTART_EXTENT_EMU;
    format!(
        r#"<w:p><w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="{cx}" cy="{cy}"/><wp:effectExtent l="0" t="0" r="0" b="0"/><wp:docPr id="1" name="Diagram 1"/><wp:cNvGraphicFramePr/>{SMARTART_GRAPHIC}</wp:inline></w:drawing></w:r></w:p>"#
    )
}

/// A file of `format` holding one SmartArt frame whose saved drawing part is
/// `drawing_xml` (see [`smartart_drawing`]), sized [`SMARTART_EXTENT_EMU`],
/// with the Office theme of [`PPTX_THEME`] and the drawing relationship
/// where `link` says: a one-slide deck with the frame at 72 pt, 72 pt; a
/// Word document whose only paragraph holds the frame inline; or a workbook
/// whose sheet anchors the frame at A1.
pub fn smartart_package(
    format: crate::OfficeFormat,
    drawing_xml: &str,
    link: SmartArtLink,
) -> Vec<u8> {
    let (cx, cy) = SMARTART_EXTENT_EMU;
    match format {
        crate::OfficeFormat::Pptx => {
            let (parts, overrides) = smartart_parts("ppt", drawing_xml, link);
            let frame = format!(
                r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="4" name="Diagram 3"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="914400" y="914400"/><a:ext cx="{cx}" cy="{cy}"/></p:xfrm>{SMARTART_GRAPHIC}</p:graphicFrame>"#
            );
            let relationships = smartart_host_relationships("../diagrams/", link);
            let refs: Vec<(&str, &[u8])> = parts
                .iter()
                .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
                .collect();
            pptx_package(&frame, Some(&relationships), &refs, &overrides)
        }
        crate::OfficeFormat::Docx => {
            let (parts, overrides) = smartart_parts("word", drawing_xml, link);
            let document = wrap_document(&smartart_word_paragraph());
            let content_types = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>{overrides}</Types>"#
            );
            let document_rels = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdTheme" Type="{DIAGRAM_REL}/theme" Target="theme/theme1.xml"/>{}</Relationships>"#,
                smartart_host_relationships("diagrams/", link)
            );
            let mut entries: Vec<(&str, &[u8])> = vec![
                ("[Content_Types].xml", content_types.as_bytes()),
                ("_rels/.rels", ROOT_RELS.as_bytes()),
                ("word/document.xml", document.as_bytes()),
                ("word/_rels/document.xml.rels", document_rels.as_bytes()),
                ("word/theme/theme1.xml", PPTX_THEME.as_bytes()),
            ];
            entries.extend(
                parts
                    .iter()
                    .map(|(name, bytes)| (name.as_str(), bytes.as_slice())),
            );
            zip_package(&entries)
        }
        crate::OfficeFormat::Xlsx => {
            const SHEET_NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
            let (parts, overrides) = smartart_parts("xl", drawing_xml, link);
            let content_types = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/><Override PartName="/xl/drawings/drawing1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawing+xml"/>{overrides}</Types>"#
            );
            let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
            let workbook = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="{SHEET_NS}" xmlns:r="{DIAGRAM_REL}"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#
            );
            let workbook_rels = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{DIAGRAM_REL}/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="{DIAGRAM_REL}/theme" Target="theme/theme1.xml"/></Relationships>"#
            );
            let sheet = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="{SHEET_NS}" xmlns:r="{DIAGRAM_REL}"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData><drawing r:id="rIdDrawing"/></worksheet>"#
            );
            let sheet_rels = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdDrawing" Type="{DIAGRAM_REL}/drawing" Target="../drawings/drawing1.xml"/></Relationships>"#
            );
            let drawing = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><xdr:oneCellAnchor><xdr:from><xdr:col>0</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>2</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from><xdr:ext cx="{cx}" cy="{cy}"/><xdr:graphicFrame macro=""><xdr:nvGraphicFramePr><xdr:cNvPr id="2" name="Diagram 1"/><xdr:cNvGraphicFramePr/></xdr:nvGraphicFramePr><xdr:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/></xdr:xfrm>{SMARTART_GRAPHIC}</xdr:graphicFrame><xdr:clientData/></xdr:oneCellAnchor></xdr:wsDr>"#
            );
            let drawing_rels = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{}</Relationships>"#,
                smartart_host_relationships("../diagrams/", link)
            );
            let mut entries: Vec<(&str, &[u8])> = vec![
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
            ];
            entries.extend(
                parts
                    .iter()
                    .map(|(name, bytes)| (name.as_str(), bytes.as_slice())),
            );
            zip_package(&entries)
        }
    }
}

/// A Word document whose default header holds the SmartArt frame of
/// [`smartart_package`] inline (the drawing relationship, for
/// [`SmartArtLink::Host`], in the header part's relationships), and whose
/// body is the one paragraph "Body".
pub fn smartart_header_docx(drawing_xml: &str, link: SmartArtLink) -> Vec<u8> {
    let (parts, overrides) = smartart_parts("word", drawing_xml, link);
    let document = wrap_document(
        r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p><w:sectPr><w:headerReference w:type="default" r:id="rIdHeader"/><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#,
    );
    let header = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr{DOC_NAMESPACES}>{}</w:hdr>"#,
        smartart_word_paragraph()
    );
    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/><Override PartName="/word/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>{overrides}</Types>"#
    );
    let document_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdTheme" Type="{DIAGRAM_REL}/theme" Target="theme/theme1.xml"/><Relationship Id="rIdHeader" Type="{DIAGRAM_REL}/header" Target="header1.xml"/></Relationships>"#
    );
    let header_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{}</Relationships>"#,
        smartart_host_relationships("diagrams/", link)
    );
    let mut entries: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", ROOT_RELS.as_bytes()),
        ("word/document.xml", document.as_bytes()),
        ("word/_rels/document.xml.rels", document_rels.as_bytes()),
        ("word/header1.xml", header.as_bytes()),
        ("word/_rels/header1.xml.rels", header_rels.as_bytes()),
        ("word/theme/theme1.xml", PPTX_THEME.as_bytes()),
    ];
    entries.extend(
        parts
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice())),
    );
    zip_package(&entries)
}

/// A `p:sp` with an id, name, preset geometry and box (in EMU), plus extra
/// `p:spPr` children after the geometry, an optional `p:style` and an
/// optional text body.
pub fn preset_sp(
    id: u32,
    preset: &str,
    (x, y, cx, cy): (i64, i64, i64, i64),
    sp_pr_extra: &str,
    style: &str,
    text: &str,
) -> String {
    let body = if text.is_empty() {
        String::new()
    } else {
        format!(
            r#"<p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US" sz="1800"/><a:t>{text}</a:t></a:r></a:p></p:txBody>"#
        )
    };
    format!(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Shape {id}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="{preset}"><a:avLst/></a:prstGeom>{sp_pr_extra}</p:spPr>{style}{body}</p:sp>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opc::Package;

    #[test]
    fn minimal_docx_opens_and_finds_main_part() {
        let bytes = minimal_docx(r#"<w:p><w:r><w:t>Hi</w:t></w:r></w:p>"#);
        let pkg = Package::open(&bytes).expect("open");
        assert_eq!(pkg.main_part().unwrap(), "word/document.xml");
        assert!(pkg.part("word/document.xml").is_some());
    }
}
