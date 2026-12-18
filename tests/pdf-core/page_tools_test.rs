//! DK-23: page tools (extract, delete, reorder, rotate, split).
//!
//! Outputs that drop pages are rebuilt from the kept pages only. Every page of
//! the fixture below carries `PAGE-<n>-SECRET` in its content, in a form
//! XObject that sits in one resource dictionary shared by all pages, in an
//! annotation, a form field value, an outline title, a named destination, a
//! page label and a structure element. After extract, delete and split none of
//! a dropped page's markers may survive anywhere in the output, compressed
//! streams included, and no outline or link may point at a dropped page.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::PathBuf;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use pdf_core::assembly::{
    delete_pages, extract_pages, reorder_pages, rotate_pages, split, split_limited,
};
use pdf_core::meta;
use pdf_core::testkit::sample_pdf;

const PAGES: u32 = 4;

fn marker(n: u32) -> String {
    format!("PAGE-{n}-SECRET")
}

fn flate_stream(dict: Dictionary, content: &[u8]) -> Stream {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(content).expect("deflate");
    let mut dict = dict;
    dict.set("Filter", "FlateDecode");
    Stream::new(dict, encoder.finish().expect("finish deflate")).with_compression(false)
}

fn text(value: &str) -> Object {
    Object::string_literal(value)
}

/// Four pages; see the module comment for where the markers live.
fn marked_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });

    // One resource dictionary shared by every page, holding every page's form.
    let mut xobjects = Dictionary::new();
    for n in 1..=PAGES {
        let content = format!("BT /F1 10 Tf 72 600 Td (FORM-{}) Tj ET", marker(n));
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        };
        // The last form has no resources of its own and borrows the page's.
        if n != PAGES {
            dict.set(
                "Resources",
                dictionary! { "Font" => dictionary! { "F1" => font_id } },
            );
        }
        let id = doc.add_object(flate_stream(dict, content.as_bytes()));
        xobjects.set(format!("Fm{n}"), id);
    }
    let shared_resources = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
        "XObject" => xobjects,
    });

    let page_ids: Vec<ObjectId> = (1..=PAGES).map(|_| doc.new_object_id()).collect();
    let page = |n: u32| page_ids[(n - 1) as usize];

    let mut fields = Vec::new();
    for n in 1..=PAGES {
        let content = format!("BT /F1 24 Tf 72 720 Td ({}) Tj ET /Fm{n} Do", marker(n));
        let content_id = doc.add_object(flate_stream(Dictionary::new(), content.as_bytes()));

        let mut annots: Vec<Object> = Vec::new();
        annots.push(
            doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "Rect" => vec![72.into(), 500.into(), 300.into(), 540.into()],
                "Contents" => text(&format!("note {}", marker(n))),
                "DA" => text("/Helv 10 Tf 0 g"),
                "P" => page(n),
            })
            .into(),
        );
        let widget = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Tx",
            "T" => text(&format!("field{n}")),
            "V" => text(&format!("value {}", marker(n))),
            "Rect" => vec![72.into(), 400.into(), 300.into(), 420.into()],
            "P" => page(n),
        });
        annots.push(widget.into());
        fields.push(Object::Reference(widget));
        match n {
            1 => {
                annots.push(
                    doc.add_object(dictionary! {
                        "Type" => "Annot",
                        "Subtype" => "Link",
                        "Rect" => vec![72.into(), 300.into(), 200.into(), 320.into()],
                        "Dest" => vec![page(3).into(), "Fit".into()],
                    })
                    .into(),
                );
                annots.push(
                    doc.add_object(dictionary! {
                        "Type" => "Annot",
                        "Subtype" => "Link",
                        "Rect" => vec![72.into(), 260.into(), 200.into(), 280.into()],
                        "A" => dictionary! { "S" => "GoTo", "D" => text("dest-4") },
                    })
                    .into(),
                );
                annots.push(
                    doc.add_object(dictionary! {
                        "Type" => "Annot",
                        "Subtype" => "Link",
                        "Rect" => vec![72.into(), 220.into(), 200.into(), 240.into()],
                        "A" => dictionary! { "S" => "URI", "URI" => text("https://example.com/") },
                    })
                    .into(),
                );
            }
            2 => {
                annots.push(
                    doc.add_object(dictionary! {
                        "Type" => "Annot",
                        "Subtype" => "Link",
                        "Rect" => vec![72.into(), 300.into(), 200.into(), 320.into()],
                        "Dest" => vec![page(1).into(), "Fit".into()],
                    })
                    .into(),
                );
            }
            _ => {}
        }

        doc.objects.insert(
            page(n),
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Contents" => content_id,
                "Resources" => shared_resources,
                "Annots" => annots,
                "StructParents" => i64::from(n - 1),
            }),
        );
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
            "Count" => i64::from(PAGES),
        }),
    );

    // Outline: one item per page; item 2 holds a child pointing at page 3.
    let outline_root = doc.new_object_id();
    let items: Vec<ObjectId> = (1..=PAGES).map(|_| doc.new_object_id()).collect();
    let child = doc.new_object_id();
    doc.objects.insert(
        child,
        Object::Dictionary(dictionary! {
            "Title" => text(&format!("Child {}", marker(3))),
            "Parent" => items[1],
            "Dest" => vec![page(3).into(), "Fit".into()],
        }),
    );
    for (index, id) in items.iter().enumerate() {
        let n = index as u32 + 1;
        let mut item = dictionary! {
            "Title" => text(&format!("Go {}", marker(n))),
            "Parent" => outline_root,
            "Dest" => vec![page(n).into(), "XYZ".into(), 0.into(), 792.into(), Object::Null],
        };
        if index > 0 {
            item.set("Prev", items[index - 1]);
        }
        if index + 1 < items.len() {
            item.set("Next", items[index + 1]);
        }
        if n == 2 {
            item.set("First", child);
            item.set("Last", child);
            item.set("Count", 1);
        }
        doc.objects.insert(*id, Object::Dictionary(item));
    }
    doc.objects.insert(
        outline_root,
        Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => items[0],
            "Last" => items[items.len() - 1],
            "Count" => i64::from(PAGES + 1),
        }),
    );

    // Named destinations: plain names and names that carry the marker.
    let mut names: Vec<Object> = Vec::new();
    for n in 1..=PAGES {
        names.push(text(&format!("dest-{n}")));
        names.push(vec![page(n).into(), "Fit".into()].into());
    }
    for n in 1..=PAGES {
        names.push(text(&format!("secret-{}", marker(n))));
        names.push(vec![page(n).into(), "Fit".into()].into());
    }
    let dests = doc.add_object(dictionary! { "Names" => names });

    // Page labels with a marker prefix per page.
    let mut nums: Vec<Object> = Vec::new();
    for n in 1..=PAGES {
        nums.push(i64::from(n - 1).into());
        nums.push(dictionary! { "S" => "D", "P" => text(&format!("{}-", marker(n))) }.into());
    }

    // A structure tree whose elements quote each page.
    let struct_root = doc.new_object_id();
    let mut elements: Vec<Object> = Vec::new();
    for n in 1..=PAGES {
        elements.push(
            doc.add_object(dictionary! {
                "Type" => "StructElem",
                "S" => "P",
                "P" => struct_root,
                "Pg" => page(n),
                "ActualText" => text(&marker(n)),
                "K" => 0,
            })
            .into(),
        );
    }
    doc.objects.insert(
        struct_root,
        Object::Dictionary(dictionary! { "Type" => "StructTreeRoot", "K" => elements }),
    );

    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => outline_root,
        "PageMode" => "UseOutlines",
        "Names" => dictionary! { "Dests" => dests },
        "PageLabels" => dictionary! { "Nums" => nums },
        "AcroForm" => dictionary! { "Fields" => fields, "DA" => text("/Helv 0 Tf 0 g") },
        "StructTreeRoot" => struct_root,
        "MarkInfo" => dictionary! { "Marked" => true },
        "OpenAction" => vec![page(4).into(), "Fit".into()],
    });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save marked fixture");
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Every byte run a reader could recover: the file itself, every string and
/// name, and every stream body both as stored and decompressed.
fn recoverable_bytes(bytes: &[u8]) -> Vec<Vec<u8>> {
    fn visit(object: &Object, out: &mut Vec<Vec<u8>>) {
        match object {
            Object::String(value, _) | Object::Name(value) => out.push(value.clone()),
            Object::Array(items) => items.iter().for_each(|item| visit(item, out)),
            Object::Dictionary(dict) => dict.iter().for_each(|(key, value)| {
                out.push(key.clone());
                visit(value, out);
            }),
            Object::Stream(stream) => {
                stream.dict.iter().for_each(|(key, value)| {
                    out.push(key.clone());
                    visit(value, out);
                });
                out.push(stream.content.clone());
                if let Ok(decoded) = stream.decompressed_content() {
                    out.push(decoded);
                }
            }
            _ => {}
        }
    }
    let doc = Document::load_mem(bytes).expect("output must load");
    let mut out = vec![bytes.to_vec()];
    for object in doc.objects.values() {
        visit(object, &mut out);
    }
    visit(&Object::Dictionary(doc.trailer.clone()), &mut out);
    out
}

fn assert_markers(bytes: &[u8], kept: &[u32], dropped: &[u32], operation: &str) {
    let recoverable = recoverable_bytes(bytes);
    for n in dropped {
        let needle = marker(*n);
        assert!(
            !recoverable
                .iter()
                .any(|run| contains(run, needle.as_bytes())),
            "{operation}: marker of dropped page {n} survived"
        );
    }
    for n in kept {
        let needle = format!("({})", marker(*n));
        assert!(
            recoverable
                .iter()
                .any(|run| contains(run, needle.as_bytes())),
            "{operation}: kept page {n} lost its own content"
        );
    }
}

fn resolve<'a>(doc: &'a Document, object: &'a Object) -> &'a Object {
    match object {
        Object::Reference(id) => doc.get_object(*id).expect("reference resolves"),
        other => other,
    }
}

fn named_destinations(doc: &Document) -> Vec<(Vec<u8>, Object)> {
    let catalog = doc.catalog().expect("catalog");
    let Ok(names) = catalog.get(b"Names") else {
        return Vec::new();
    };
    let names = resolve(doc, names).as_dict().expect("Names dict");
    let Ok(dests) = names.get(b"Dests") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack = vec![resolve(doc, dests).as_dict().expect("Dests tree").clone()];
    while let Some(node) = stack.pop() {
        if let Ok(kids) = node.get(b"Kids") {
            for kid in resolve(doc, kids).as_array().expect("Kids") {
                stack.push(resolve(doc, kid).as_dict().expect("kid").clone());
            }
        }
        if let Ok(pairs) = node.get(b"Names") {
            for pair in resolve(doc, pairs).as_array().expect("Names").chunks(2) {
                let name = pair[0].as_str().expect("name string").to_vec();
                out.push((name, resolve(doc, &pair[1]).clone()));
            }
        }
    }
    out
}

/// The page a destination (explicit array, dict with /D, or name) targets.
fn destination_page(doc: &Document, dest: &Object) -> ObjectId {
    match resolve(doc, dest) {
        Object::Array(items) => items[0].as_reference().expect("dest page reference"),
        Object::Dictionary(dict) => destination_page(doc, dict.get(b"D").expect("/D")),
        Object::String(name, _) | Object::Name(name) => {
            let (_, target) = named_destinations(doc)
                .into_iter()
                .find(|(candidate, _)| candidate == name)
                .unwrap_or_else(|| {
                    panic!(
                        "named destination {} is missing",
                        String::from_utf8_lossy(name)
                    )
                });
            destination_page(doc, &target)
        }
        other => panic!("unexpected destination {other:?}"),
    }
}

fn outline_targets(doc: &Document) -> Vec<(String, ObjectId)> {
    let catalog = doc.catalog().expect("catalog");
    let Ok(root) = catalog.get(b"Outlines") else {
        return Vec::new();
    };
    let root = resolve(doc, root).as_dict().expect("Outlines");
    let mut out = Vec::new();
    let mut stack: Vec<ObjectId> = root
        .get(b"First")
        .ok()
        .map(|first| first.as_reference().expect("First"))
        .into_iter()
        .collect();
    let mut seen = BTreeSet::new();
    while let Some(id) = stack.pop() {
        assert!(seen.insert(id), "outline items must form a tree");
        let item = doc.get_dictionary(id).expect("outline item");
        let title =
            String::from_utf8_lossy(item.get(b"Title").expect("Title").as_str().expect("title"))
                .into_owned();
        if let Ok(dest) = item.get(b"Dest") {
            out.push((title, destination_page(doc, dest)));
        } else if let Ok(action) = item.get(b"A") {
            let action = resolve(doc, action).as_dict().expect("action");
            out.push((
                title,
                destination_page(doc, action.get(b"D").expect("GoTo /D")),
            ));
        }
        if let Ok(next) = item.get(b"Next") {
            stack.push(next.as_reference().expect("Next"));
        }
        if let Ok(first) = item.get(b"First") {
            stack.push(first.as_reference().expect("First"));
        }
    }
    out
}

fn assert_navigation_targets_kept_pages(bytes: &[u8], operation: &str) -> Document {
    let doc = Document::load_mem(bytes).expect("output loads");
    let pages: BTreeSet<ObjectId> = doc.get_pages().values().copied().collect();
    for (title, target) in outline_targets(&doc) {
        assert!(
            pages.contains(&target),
            "{operation}: outline {title} points at a dropped page"
        );
    }
    for (name, dest) in named_destinations(&doc) {
        let target = destination_page(&doc, &dest);
        assert!(
            pages.contains(&target),
            "{operation}: named destination {} points at a dropped page",
            String::from_utf8_lossy(&name)
        );
    }
    for page_id in &pages {
        let page = doc.get_dictionary(*page_id).expect("page");
        let Ok(annots) = page.get(b"Annots") else {
            continue;
        };
        for annot in resolve(&doc, annots).as_array().expect("Annots") {
            let annot = resolve(&doc, annot).as_dict().expect("annotation");
            if annot.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Link".as_slice()) {
                continue;
            }
            if let Ok(dest) = annot.get(b"Dest") {
                let target = destination_page(&doc, dest);
                assert!(
                    pages.contains(&target),
                    "{operation}: link points at a dropped page"
                );
            }
            if let Ok(action) = annot.get(b"A") {
                let action = resolve(&doc, action).as_dict().expect("action");
                if action.get(b"S").and_then(Object::as_name).ok() == Some(b"GoTo".as_slice()) {
                    let target = destination_page(&doc, action.get(b"D").expect("/D"));
                    assert!(
                        pages.contains(&target),
                        "{operation}: GoTo link points at a dropped page"
                    );
                }
            }
        }
    }
    if let Ok(open) = doc.catalog().expect("catalog").get(b"OpenAction") {
        let target = destination_page(&doc, open);
        assert!(
            pages.contains(&target),
            "{operation}: OpenAction points at a dropped page"
        );
    }
    doc
}

fn page_content(doc: &Document, page: u32) -> Vec<u8> {
    let page_id = doc.get_pages()[&page];
    doc.get_page_content(page_id).expect("page content")
}

#[test]
fn removed_page_text_is_gone() {
    let src = marked_pdf();

    let extracted = extract_pages(&src, &[1, 3]).expect("extract 1 and 3");
    assert_markers(&extracted, &[1, 3], &[2, 4], "extract");
    let doc = assert_navigation_targets_kept_pages(&extracted, "extract");
    assert_eq!(doc.get_pages().len(), 2);
    assert!(contains(&page_content(&doc, 1), marker(1).as_bytes()));
    assert!(contains(&page_content(&doc, 2), marker(3).as_bytes()));
    let titles: Vec<String> = outline_targets(&doc)
        .into_iter()
        .map(|(title, _)| title)
        .collect();
    assert!(
        titles.contains(&format!("Go {}", marker(1))),
        "kept outline items stay: {titles:?}"
    );
    assert!(
        titles.contains(&format!("Child {}", marker(3))),
        "a kept child is promoted: {titles:?}"
    );

    let deleted = delete_pages(&src, &[2, 4]).expect("delete 2 and 4");
    assert_markers(&deleted, &[1, 3], &[2, 4], "delete");
    let doc = assert_navigation_targets_kept_pages(&deleted, "delete");
    assert_eq!(doc.get_pages().len(), 2);

    let deleted_one = delete_pages(&src, &[3]).expect("delete 3");
    assert_markers(&deleted_one, &[1, 2, 4], &[3], "delete one");
    assert_navigation_targets_kept_pages(&deleted_one, "delete one");

    let parts = split(&src).expect("split");
    assert_eq!(parts.len(), PAGES as usize);
    for (index, part) in parts.iter().enumerate() {
        let n = index as u32 + 1;
        let dropped: Vec<u32> = (1..=PAGES).filter(|other| *other != n).collect();
        assert_markers(part, &[n], &dropped, &format!("split part {n}"));
        assert_navigation_targets_kept_pages(part, &format!("split part {n}"));
    }
}

#[test]
fn kept_pages_keep_their_fields_links_and_labels() {
    let src = marked_pdf();
    let out = extract_pages(&src, &[1, 3]).expect("extract");
    let doc = Document::load_mem(&out).expect("load");
    let catalog = doc.catalog().expect("catalog");

    let form = resolve(&doc, catalog.get(b"AcroForm").expect("AcroForm kept"))
        .as_dict()
        .expect("form");
    let fields = resolve(&doc, form.get(b"Fields").expect("Fields"))
        .as_array()
        .expect("array");
    assert_eq!(fields.len(), 2, "only the kept pages' fields remain");

    let first = doc.get_dictionary(doc.get_pages()[&1]).expect("page 1");
    let annots = resolve(&doc, first.get(b"Annots").expect("annots"))
        .as_array()
        .expect("array");
    let links: Vec<&Dictionary> = annots
        .iter()
        .map(|annot| resolve(&doc, annot).as_dict().expect("annot"))
        .filter(|annot| {
            annot.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Link".as_slice())
        })
        .collect();
    assert_eq!(
        links.len(),
        2,
        "the link to kept page 3 and the web link stay"
    );

    let labels = resolve(&doc, catalog.get(b"PageLabels").expect("labels kept"))
        .as_dict()
        .expect("labels");
    let nums = resolve(&doc, labels.get(b"Nums").expect("Nums"))
        .as_array()
        .expect("array");
    assert_eq!(nums.len(), 4, "one label run per kept page");
    assert!(
        catalog.get(b"StructTreeRoot").is_err(),
        "the structure tree is not carried over"
    );
}

#[test]
fn extract_duplicates_and_reorder_still_work() {
    let src = marked_pdf();
    let out = extract_pages(&src, &[2, 2]).expect("extract [2,2]");
    let doc = Document::load_mem(&out).expect("load");
    let ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(
        ids[0], ids[1],
        "a repeated page becomes a distinct page object"
    );
    assert_markers(&out, &[2], &[1, 3, 4], "extract duplicate");

    let reordered = reorder_pages(&src, &[4, 3, 2, 1]).expect("reorder");
    let doc = Document::load_mem(&reordered).expect("load");
    assert!(contains(&page_content(&doc, 1), marker(4).as_bytes()));
    assert!(contains(&page_content(&doc, 4), marker(1).as_bytes()));
    assert!(
        reorder_pages(&src, &[1, 1, 2, 3]).is_err(),
        "a repeated page is refused"
    );
}

#[test]
fn split_refuses_more_parts_or_bytes_than_allowed() {
    let src = sample_pdf(&["one", "two", "three"]);
    let error = split_limited(&src, 2, usize::MAX).expect_err("three pages over a two-part limit");
    assert_eq!(error.stable_code(), "resource_limit");
    let error = split_limited(&src, 1_000, 64).expect_err("parts over a 64-byte budget");
    assert_eq!(error.stable_code(), "resource_limit");
    assert_eq!(
        split_limited(&src, 3, usize::MAX)
            .expect("within limits")
            .len(),
        3
    );
}

#[test]
fn page_tools_refuse_bad_input_with_invalid_input() {
    let src = sample_pdf(&["one", "two"]);
    for result in [
        extract_pages(b"plain text, not a PDF", &[1]),
        extract_pages(&src, &[]),
        extract_pages(&src, &[0]),
        extract_pages(&src, &[3]),
        delete_pages(&src, &[1, 2]),
        reorder_pages(&src, &[1]),
        reorder_pages(&src, &[2, 2]),
        rotate_pages(&src, Some(&[1]), 45),
        rotate_pages(&src, Some(&[5]), 90),
    ] {
        let error = result.expect_err("bad input must fail");
        assert_eq!(error.stable_code(), "invalid_input", "{error}");
    }
    let error = split(b"%%EOF only").expect_err("not a PDF");
    assert_eq!(error.stable_code(), "invalid_input", "{error}");
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/pdf-core")
        .join(name)
}

const OWNER_LOCKED: &[u8] =
    include_bytes!("../../tests/fixtures/samples/pdf/owner-locked-empty-user-pw.pdf");

/// `user-password.pdf` is made here, from the engine's own test sample, with
/// the engine's own RC4 encryption (user password `user-secret`, owner
/// password `owner-secret`). Regenerate with
/// `DY_REGENERATE_FIXTURES=1 cargo test --test page_tools_test user_password_fixture`.
#[test]
fn user_password_fixture_opens_only_with_its_password() {
    let path = fixture("user-password.pdf");
    if std::env::var_os("DY_REGENERATE_FIXTURES").is_some() {
        let plain = sample_pdf(&["PROTECTED-PAGE-1", "PROTECTED-PAGE-2"]);
        let bytes = meta::encrypt(&plain, "user-secret", "owner-secret").expect("encrypt");
        std::fs::write(&path, bytes).expect("write fixture");
    }
    let bytes = std::fs::read(&path).expect("read user-password fixture");
    let opened =
        Document::load_mem_with_options(&bytes, lopdf::LoadOptions::with_password("user-secret"))
            .expect("opens with password");
    assert_eq!(opened.get_pages().len(), 2);
    assert!(
        meta::page_count(&bytes).is_err(),
        "no page count without the password"
    );
}

#[test]
fn page_tools_refuse_protected_files_with_password_protected() {
    let protected = std::fs::read(fixture("user-password.pdf")).expect("read fixture");
    for bytes in [protected.as_slice(), OWNER_LOCKED] {
        for result in [
            extract_pages(bytes, &[1]),
            delete_pages(bytes, &[1]),
            reorder_pages(bytes, &[1]),
            rotate_pages(bytes, Some(&[1]), 90),
        ] {
            let error = result.expect_err("protected input must be refused");
            assert_eq!(error.stable_code(), "password_protected", "{error}");
        }
        let error = split(bytes).expect_err("protected input must be refused");
        assert_eq!(error.stable_code(), "password_protected", "{error}");
    }
}

#[test]
fn rotate_pages_writes_rotation_and_validates_output() {
    let src = sample_pdf(&["one", "two"]);
    let out = rotate_pages(&src, Some(&[2]), 270).expect("rotate");
    let doc = Document::load_mem(&out).expect("load");
    let second = doc.get_dictionary(doc.get_pages()[&2]).expect("page 2");
    assert_eq!(
        second
            .get(b"Rotate")
            .and_then(Object::as_i64)
            .expect("Rotate"),
        270
    );
}

/// Changes a [`pages_pdf`] fixture before it is saved, given the document,
/// the page ids, the page dictionaries (both in page order) and the catalog.
type CustomizePages = Box<dyn Fn(&mut Document, &[ObjectId], &mut [Dictionary], &mut Dictionary)>;

/// `count` pages, page n showing `(PAGE-n-SECRET)` in Helvetica as `/F1`.
fn pages_pdf(
    count: u32,
    customize: impl FnOnce(&mut Document, &[ObjectId], &mut [Dictionary], &mut Dictionary),
) -> Vec<u8> {
    let mut doc = Document::with_version("2.0");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let page_ids: Vec<ObjectId> = (0..count).map(|_| doc.new_object_id()).collect();
    let mut pages: Vec<Dictionary> = (1..=count)
        .map(|n| {
            let content = format!("BT /F1 24 Tf 72 720 Td ({}) Tj ET", marker(n));
            let content_id = doc.add_object(flate_stream(Dictionary::new(), content.as_bytes()));
            dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Contents" => content_id,
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            }
        })
        .collect();
    let mut catalog = dictionary! { "Type" => "Catalog", "Pages" => pages_id };
    customize(&mut doc, &page_ids, &mut pages, &mut catalog);
    for (id, page) in page_ids.iter().zip(pages) {
        doc.objects.insert(*id, Object::Dictionary(page));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
            "Count" => i64::from(count),
        }),
    );
    let catalog = doc.add_object(catalog);
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save fixture");
    out
}

/// The page tools' outputs that keep only page 1 of a three-page file.
fn first_page_outputs(src: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("extract", extract_pages(src, &[1]).expect("extract page 1")),
        (
            "delete",
            delete_pages(src, &[2, 3]).expect("delete pages 2 and 3"),
        ),
        ("split", split(src).expect("split").remove(0)),
    ]
}

#[test]
fn kept_pages_carry_no_data_about_dropped_pages() {
    // Page entries are copied by allowlist and structure destinations are
    // dropped, so document parts, associated files, structure elements and
    // private entries cannot carry a dropped page's data into the output.
    let cases: Vec<(&str, CustomizePages)> = vec![
        (
            "document parts",
            Box::new(|doc, pages, dicts, catalog| {
                let root = doc.new_object_id();
                let node = doc.new_object_id();
                let parts: Vec<ObjectId> = (1..=3u32)
                    .map(|n| {
                        doc.add_object(dictionary! {
                            "Type" => "DPart",
                            "Parent" => node,
                            "Start" => pages[(n - 1) as usize],
                            "DPM" => dictionary! {
                                "Recipient" => text(&format!("recipient {}", marker(n))),
                            },
                        })
                    })
                    .collect();
                doc.objects.insert(
                    node,
                    Object::Dictionary(dictionary! {
                        "Type" => "DPart",
                        "Parent" => root,
                        "DParts" => vec![Object::Array(
                            parts.iter().map(|id| Object::Reference(*id)).collect(),
                        )],
                    }),
                );
                doc.objects.insert(
                    root,
                    Object::Dictionary(
                        dictionary! { "Type" => "DPartRoot", "DPartRootNode" => node },
                    ),
                );
                catalog.set("DPartRoot", root);
                for (dict, part) in dicts.iter_mut().zip(parts) {
                    dict.set("DPart", part);
                }
            }),
        ),
        (
            "associated files",
            Box::new(|doc, _, dicts, _| {
                let file = doc.add_object(flate_stream(
                    dictionary! { "Type" => "EmbeddedFile" },
                    format!("notes for {}", marker(2)).as_bytes(),
                ));
                let spec = doc.add_object(dictionary! {
                    "Type" => "Filespec",
                    "F" => text("notes.txt"),
                    "AFRelationship" => "Supplement",
                    "EF" => dictionary! { "F" => file },
                });
                dicts[0].set("AF", vec![spec.into()]);
                dicts[1].set("AF", vec![spec.into()]);
            }),
        ),
        (
            "structure destination",
            Box::new(|doc, pages, dicts, catalog| {
                let root = doc.new_object_id();
                let section = doc.new_object_id();
                let element = |n: u32| {
                    dictionary! {
                        "Type" => "StructElem",
                        "S" => "P",
                        "P" => section,
                        "Pg" => pages[(n - 1) as usize],
                        "K" => 0,
                        "ActualText" => text(&marker(n)),
                    }
                };
                let first = doc.add_object(element(1));
                let second = doc.add_object(element(2));
                doc.objects.insert(
                    section,
                    Object::Dictionary(dictionary! {
                        "Type" => "StructElem",
                        "S" => "Sect",
                        "P" => root,
                        "K" => vec![first.into(), second.into()],
                    }),
                );
                doc.objects.insert(
                    root,
                    Object::Dictionary(dictionary! { "Type" => "StructTreeRoot", "K" => section }),
                );
                catalog.set("StructTreeRoot", root);
                let link = doc.add_object(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Link",
                    "Rect" => vec![72.into(), 300.into(), 200.into(), 320.into()],
                    "A" => dictionary! {
                        "S" => "GoTo",
                        "D" => vec![pages[0].into(), "Fit".into()],
                        "SD" => vec![first.into(), "Fit".into()],
                    },
                });
                dicts[0].set("Annots", vec![link.into()]);
            }),
        ),
        (
            "private page entry",
            Box::new(|_, _, dicts, _| {
                dicts[0].set("DocYantraPrivate", text(&format!("about {}", marker(2))));
            }),
        ),
    ];
    for (label, customize) in cases {
        let src = pages_pdf(3, |doc, pages, dicts, catalog| {
            customize(doc, pages, dicts, catalog)
        });
        for (operation, output) in first_page_outputs(&src) {
            let operation = format!("{label}, {operation}");
            assert_markers(&output, &[1], &[2, 3], &operation);
            let doc = Document::load_mem(&output).expect("output loads");
            let page = doc.get_dictionary(doc.get_pages()[&1]).expect("page 1");
            for key in [b"DPart".as_slice(), b"AF", b"DocYantraPrivate"] {
                assert!(
                    !page.has(key),
                    "{operation}: /{} was copied",
                    String::from_utf8_lossy(key)
                );
            }
            if let Ok(annots) = page.get(b"Annots") {
                for annot in resolve(&doc, annots).as_array().expect("Annots") {
                    let annot = resolve(&doc, annot).as_dict().expect("annotation");
                    let action = resolve(&doc, annot.get(b"A").expect("link action"))
                        .as_dict()
                        .expect("action");
                    assert!(action.has(b"D"), "{operation}: the page destination stays");
                    assert!(!action.has(b"SD"), "{operation}: /SD was copied");
                }
            }
        }
    }
}

/// A file specification embedding `content` as `name`.
fn embedded_file(doc: &mut Document, name: &str, content: &str) -> ObjectId {
    let file = doc.add_object(flate_stream(
        dictionary! { "Type" => "EmbeddedFile" },
        content.as_bytes(),
    ));
    doc.add_object(dictionary! {
        "Type" => "Filespec",
        "F" => text(name),
        "UF" => text(name),
        "EF" => dictionary! { "F" => file },
    })
}

/// What the file specification `spec` embeds.
fn embedded_content(doc: &Document, spec: &Object) -> Vec<u8> {
    let spec = resolve(doc, spec).as_dict().expect("file specification");
    let files = resolve(doc, spec.get(b"EF").expect("/EF"))
        .as_dict()
        .expect("/EF");
    let file = resolve(doc, files.get(b"F").expect("/EF /F"));
    file.as_stream()
        .expect("embedded file stream")
        .decompressed_content()
        .expect("embedded file inflates")
}

#[test]
fn kept_pages_keep_their_own_attachments_and_nothing_else() {
    // A kept page keeps its own annotations: a file-attachment comment keeps
    // its file, and a comment's associated files (/AF) stay with it. The
    // document's attachment list (/EmbeddedFiles) and the catalog's /AF are
    // not carried over, nor is anything a dropped page had attached.
    let src = pages_pdf(3, |doc, pages, dicts, catalog| {
        for (index, dict) in dicts.iter_mut().enumerate().take(2) {
            let n = index as u32 + 1;
            let file = embedded_file(
                doc,
                &format!("page-{n}.txt"),
                &format!("attached to {}", marker(n)),
            );
            let attachment = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "FileAttachment",
                "Rect" => vec![72.into(), 600.into(), 92.into(), 620.into()],
                "P" => pages[index],
                "FS" => file,
            });
            let associated = embedded_file(
                doc,
                &format!("comment-{n}.txt"),
                &format!("associated with {}", marker(n)),
            );
            let comment = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => vec![72.into(), 500.into(), 92.into(), 520.into()],
                "P" => pages[index],
                "AF" => vec![associated.into()],
            });
            dict.set("Annots", vec![attachment.into(), comment.into()]);
        }
        let listed = embedded_file(doc, "document.txt", "DOCUMENT-ATTACHMENT");
        let associated = embedded_file(doc, "document-af.txt", "DOCUMENT-ASSOCIATED");
        catalog.set(
            "Names",
            dictionary! {
                "EmbeddedFiles" => dictionary! {
                    "Names" => vec![text("document.txt"), listed.into()],
                },
            },
        );
        catalog.set("AF", vec![associated.into()]);
    });
    for (operation, output) in first_page_outputs(&src) {
        assert_markers(&output, &[1], &[2, 3], operation);
        let recoverable = recoverable_bytes(&output);
        for document_file in ["DOCUMENT-ATTACHMENT", "DOCUMENT-ASSOCIATED"] {
            assert!(
                !recoverable
                    .iter()
                    .any(|run| contains(run, document_file.as_bytes())),
                "{operation}: {document_file} was carried over"
            );
        }
        let doc = Document::load_mem(&output).expect("output loads");
        let catalog = doc.catalog().expect("catalog");
        assert!(
            !catalog.has(b"AF"),
            "{operation}: the catalog's /AF was copied"
        );
        if let Ok(names) = catalog.get(b"Names") {
            let names = resolve(&doc, names).as_dict().expect("Names");
            assert!(
                !names.has(b"EmbeddedFiles"),
                "{operation}: the attachment list was copied"
            );
        }
        let page = doc.get_dictionary(doc.get_pages()[&1]).expect("page 1");
        let annots = resolve(
            &doc,
            page.get(b"Annots").expect("page 1 keeps its annotations"),
        )
        .as_array()
        .expect("Annots");
        let annotation = |subtype: &[u8]| {
            annots
                .iter()
                .map(|annot| resolve(&doc, annot).as_dict().expect("annotation"))
                .find(|annot| annot.get(b"Subtype").and_then(Object::as_name).ok() == Some(subtype))
                .unwrap_or_else(|| panic!("{operation}: page 1 lost an annotation"))
        };
        let attached = annotation(b"FileAttachment").get(b"FS").expect("/FS stays");
        assert_eq!(
            embedded_content(&doc, attached),
            format!("attached to {}", marker(1)).into_bytes(),
            "{operation}: the file-attachment comment keeps its file"
        );
        let associated = annotation(b"Text").get(b"AF").expect("/AF stays");
        let associated = resolve(&doc, associated).as_array().expect("/AF array");
        assert_eq!(
            embedded_content(&doc, &associated[0]),
            format!("associated with {}", marker(1)).into_bytes(),
            "{operation}: the comment keeps its associated file"
        );
    }
}

#[test]
fn page_entries_that_describe_the_page_stay() {
    let src = pages_pdf(3, |_, _, dicts, _| {
        let page = &mut dicts[0];
        page.set("UserUnit", 2);
        page.set("Tabs", "S");
        page.set("Dur", 3);
        page.set("Trans", dictionary! { "S" => "Dissolve" });
        page.set(
            "TrimBox",
            vec![10.into(), 10.into(), 602.into(), 782.into()],
        );
        page.set("Rotate", 90);
        page.set("LastModified", text("D:20261213000000Z"));
    });
    for (operation, output) in first_page_outputs(&src) {
        let doc = Document::load_mem(&output).expect("output loads");
        let page = doc.get_dictionary(doc.get_pages()[&1]).expect("page 1");
        for key in [
            b"Type".as_slice(),
            b"MediaBox",
            b"Contents",
            b"Resources",
            b"UserUnit",
            b"Tabs",
            b"Dur",
            b"Trans",
            b"TrimBox",
            b"Rotate",
            b"LastModified",
        ] {
            assert!(
                page.has(key),
                "{operation}: /{} was lost",
                String::from_utf8_lossy(key)
            );
        }
    }
}

#[test]
fn default_colour_spaces_stay_with_kept_pages() {
    // Device colours use /DefaultGray, /DefaultRGB and /DefaultCMYK without
    // naming them, so they stay in every kept resource dictionary.
    let src = pages_pdf(2, |doc, _, dicts, _| {
        let profile = |doc: &mut Document, components: i64| {
            let stream = doc.add_object(Stream::new(
                dictionary! { "N" => components },
                b"profile".to_vec(),
            ));
            Object::Array(vec!["ICCBased".into(), stream.into()])
        };
        let gray = profile(doc, 1);
        let rgb = profile(doc, 3);
        let cmyk = profile(doc, 4);
        let unused = profile(doc, 3);
        let form = doc.add_object(flate_stream(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! {
                    "ColorSpace" => dictionary! { "DefaultGray" => gray, "CSUnused" => unused.clone() },
                },
            },
            b"0.5 g 0 0 50 50 re f",
        ));
        let pattern = doc.add_object(flate_stream(
            dictionary! {
                "Type" => "Pattern",
                "PatternType" => 1,
                "PaintType" => 1,
                "TilingType" => 1,
                "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                "XStep" => 10,
                "YStep" => 10,
                "Resources" => dictionary! { "ColorSpace" => dictionary! { "DefaultCMYK" => cmyk } },
            },
            b"0 0 1 0 k 0 0 5 5 re f",
        ));
        let content = format!(
            "BT /F1 24 Tf 72 720 Td ({}) Tj ET 1 0 0 rg 0 0 10 10 re f /Fm1 Do \
             /Pattern cs /P0 scn 20 20 10 10 re f",
            marker(1)
        );
        let content = doc.add_object(flate_stream(Dictionary::new(), content.as_bytes()));
        let page = &mut dicts[0];
        page.set("Contents", content);
        let resources = page
            .get_mut(b"Resources")
            .and_then(Object::as_dict_mut)
            .expect("page resources");
        resources.set(
            "ColorSpace",
            dictionary! { "DefaultRGB" => rgb, "CSUnused" => unused },
        );
        resources.set("XObject", dictionary! { "Fm1" => form });
        resources.set("Pattern", dictionary! { "P0" => pattern });
    });
    let color_spaces = |doc: &Document, holder: &Dictionary| -> Vec<Vec<u8>> {
        let resources = resolve(doc, holder.get(b"Resources").expect("resources"))
            .as_dict()
            .expect("resources dict");
        resolve(
            doc,
            resources.get(b"ColorSpace").expect("colour spaces kept"),
        )
        .as_dict()
        .expect("ColorSpace dict")
        .iter()
        .map(|(name, _)| name.clone())
        .collect()
    };
    for (operation, output) in [
        (
            "extract",
            extract_pages(&src, &[1]).expect("extract page 1"),
        ),
        ("delete", delete_pages(&src, &[2]).expect("delete page 2")),
        ("split", split(&src).expect("split").remove(0)),
    ] {
        let doc = Document::load_mem(&output).expect("output loads");
        let page = doc.get_dictionary(doc.get_pages()[&1]).expect("page 1");
        assert_eq!(
            color_spaces(&doc, page),
            [b"DefaultRGB".to_vec()],
            "{operation}: page"
        );
        let resources = resolve(&doc, page.get(b"Resources").expect("resources"))
            .as_dict()
            .expect("resources dict");
        let entry = |category: &[u8], name: &[u8]| -> Dictionary {
            let category = resolve(&doc, resources.get(category).expect("category"))
                .as_dict()
                .expect("category dict");
            match resolve(&doc, category.get(name).expect("entry")) {
                Object::Stream(stream) => stream.dict.clone(),
                other => panic!("{operation}: expected a stream, got {other:?}"),
            }
        };
        assert_eq!(
            color_spaces(&doc, &entry(b"XObject", b"Fm1")),
            [b"DefaultGray".to_vec()],
            "{operation}: form"
        );
        assert_eq!(
            color_spaces(&doc, &entry(b"Pattern", b"P0")),
            [b"DefaultCMYK".to_vec()],
            "{operation}: pattern"
        );
    }
}

#[test]
fn content_with_parameters_in_their_own_object_keeps_its_resources() {
    // Page 1's content uses the PNG Sub predictor, and its /DecodeParms sit
    // in an object of their own: the page tools follow the reference, read
    // the names the content uses and keep the font it draws with.
    let src = pages_pdf(3, |doc, _, dicts, _| {
        let content = format!("BT /F1 24 Tf 72 720 Td ({}) Tj ET", marker(1));
        let mut predicted = Vec::new();
        for row in content.as_bytes().chunks(8) {
            predicted.push(1);
            let mut left = 0u8;
            for &byte in row {
                predicted.push(byte.wrapping_sub(left));
                left = byte;
            }
        }
        let params = doc.add_object(dictionary! { "Predictor" => 12, "Columns" => 8 });
        let content = doc.add_object(flate_stream(
            dictionary! { "DecodeParms" => params },
            &predicted,
        ));
        dicts[0].set("Contents", content);
    });
    for (operation, output) in first_page_outputs(&src) {
        let doc = Document::load_mem(&output).expect("output loads");
        let page = doc.get_dictionary(doc.get_pages()[&1]).expect("page 1");
        let resources = resolve(&doc, page.get(b"Resources").expect("resources"))
            .as_dict()
            .expect("resources dict");
        let fonts = resolve(&doc, resources.get(b"Font").expect("fonts kept"))
            .as_dict()
            .expect("font dict");
        assert!(fonts.has(b"F1"), "{operation}: /F1 kept");
    }
}

#[test]
fn name_destinations_keep_resolving_through_the_catalog() {
    // A name (not a string) destination is looked up in the catalog's
    // /Dests dictionary, so kept entries are written back there.
    let src = pages_pdf(3, |doc, pages, dicts, catalog| {
        let dests = doc.add_object(dictionary! {
            "Chapter2" => vec![pages[1].into(), "Fit".into()],
            "Chapter3" => vec![pages[2].into(), "Fit".into()],
        });
        catalog.set("Dests", dests);
        let link = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![72.into(), 300.into(), 200.into(), 320.into()],
            "Dest" => Object::Name(b"Chapter2".to_vec()),
        });
        let action = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![72.into(), 260.into(), 200.into(), 280.into()],
            "A" => dictionary! { "S" => "GoTo", "D" => Object::Name(b"Chapter2".to_vec()) },
        });
        dicts[0].set("Annots", vec![link.into(), action.into()]);
    });
    let out = extract_pages(&src, &[1, 2]).expect("extract pages 1 and 2");
    let doc = Document::load_mem(&out).expect("output loads");
    let dests = resolve(
        &doc,
        doc.catalog()
            .expect("catalog")
            .get(b"Dests")
            .expect("catalog /Dests kept"),
    )
    .as_dict()
    .expect("Dests dictionary");
    let target = dests.get(b"Chapter2").expect("Chapter2 kept");
    assert_eq!(destination_page(&doc, target), doc.get_pages()[&2]);
    assert!(
        !dests.has(b"Chapter3"),
        "a destination on a dropped page goes"
    );
    let page = doc.get_dictionary(doc.get_pages()[&1]).expect("page 1");
    let annots = resolve(&doc, page.get(b"Annots").expect("links kept"))
        .as_array()
        .expect("Annots");
    assert_eq!(annots.len(), 2, "both links lead to a kept page");
    let link = resolve(&doc, &annots[0]).as_dict().expect("link");
    assert_eq!(
        link.get(b"Dest").and_then(Object::as_name).ok(),
        Some(b"Chapter2".as_slice())
    );

    // Alone, page 1's links lead nowhere and no name survives.
    let part = split(&src).expect("split").remove(0);
    let doc = Document::load_mem(&part).expect("part loads");
    assert!(doc.catalog().expect("catalog").get(b"Dests").is_err());
    assert!(
        !recoverable_bytes(&part)
            .iter()
            .any(|run| contains(run, b"Chapter")),
        "no destination name survives in split part 1"
    );
}
