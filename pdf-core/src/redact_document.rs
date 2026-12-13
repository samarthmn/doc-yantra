//! Hidden document data for Zone 1 redaction (DK-24).
//!
//! A redacted PDF must not keep a copy of the removed text anywhere else in
//! the file. Before the pages are rewritten, redaction removes the
//! document-level places such copies hide in: the Info dictionary, every XMP
//! `/Metadata` stream, embedded files and `/AF` associated files,
//! file-attachment annotations, bookmarks, named destinations, page labels,
//! page thumbnails and `/PieceInfo`. Links and `GoTo` actions that used a
//! named destination are pointed at their page directly first. Portfolios
//! (`/Collection`) are refused: their content is the attached files.
//!
//! The saved output is then re-checked. None of those carriers may remain, and
//! every decoded string and stream outside the page content is searched for
//! each redacted text of four or more characters, in UTF-8, UTF-16 and
//! PDFDocEncoding. A hit fails closed. Page content — content streams, the
//! resources they draw with, annotation appearances and the form default
//! resources — is not searched: the same words may legitimately appear on
//! another page or outside the redacted areas. A Form XObject that resources
//! list but nothing draws is not page content, so its content is searched.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::error::{PdfCoreError, Result};
use crate::prune::{DecodeError, decode_bounded, scan_names};
use crate::redact_types::{RedactionObjectKind, RedactionWarning, RedactionWarningCode};

/// Deepest object nesting walked when removing or checking document data.
const MAX_NESTING: usize = 256;
/// Most entries read from one named-destination tree or dictionary.
const MAX_NAMED_DESTINATIONS: usize = 200_000;
/// Most distinct redacted texts searched for in one output.
const MAX_REDACTED_TEXTS: usize = 100_000;
/// Most bytes of redacted text (all encodings) searched for in one output.
const MAX_REDACTED_TEXT_BYTES: usize = 16 * 1024 * 1024;
/// Longest redacted text searched for, in characters; longer ones are cut.
const MAX_REDACTED_TEXT_CHARS: usize = 1024;
/// Fewest non-space characters a redacted text needs to be searched for.
const MIN_REDACTED_TEXT_CHARS: usize = 4;
/// Decoded stream bytes searched in one output before the re-check refuses.
const MAX_SEARCHED_STREAM_BYTES: usize = 512 * 1024 * 1024;
/// Decoded content bytes scanned to learn which forms are drawn.
const MAX_SCANNED_CONTENT_BYTES: usize = 512 * 1024 * 1024;
/// Most content streams, forms, patterns and glyph procedures scanned.
const MAX_SCANNED_STREAMS: usize = 1_000_000;

/// One kind of hidden document data that redaction removes. Each kind that
/// was present adds one warning with its own code, kind `document`, page `0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum DocumentData {
    Info,
    Xmp,
    Attachments,
    Bookmarks,
    NamedDestinations,
    PageLabels,
    Thumbnails,
    PieceInfo,
}

impl DocumentData {
    pub(crate) const ALL: [Self; 8] = [
        Self::Info,
        Self::Xmp,
        Self::Attachments,
        Self::Bookmarks,
        Self::NamedDestinations,
        Self::PageLabels,
        Self::Thumbnails,
        Self::PieceInfo,
    ];

    pub(crate) const fn warning_code(self) -> RedactionWarningCode {
        match self {
            Self::Info => RedactionWarningCode::DocumentInfoRemoved,
            Self::Xmp => RedactionWarningCode::XmpMetadataRemoved,
            Self::Attachments => RedactionWarningCode::AttachmentsRemoved,
            Self::Bookmarks => RedactionWarningCode::BookmarksRemoved,
            Self::NamedDestinations => RedactionWarningCode::NamedDestinationsRemoved,
            Self::PageLabels => RedactionWarningCode::PageLabelsRemoved,
            Self::Thumbnails => RedactionWarningCode::ThumbnailsRemoved,
            Self::PieceInfo => RedactionWarningCode::PieceInfoRemoved,
        }
    }

    /// The carrier whose warning has `code`, for the test hook.
    pub(crate) fn from_warning_code(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.warning_code().as_str() == code)
    }

    const fn message(self) -> &'static str {
        match self {
            Self::Info => {
                "document: redaction removed the document information (title, author, subject, keywords and other properties), which can hold a copy of the redacted text"
            }
            Self::Xmp => "document: redaction removed the XMP metadata streams",
            Self::Attachments => {
                "document: redaction removed the embedded and associated files and the file-attachment annotations"
            }
            Self::Bookmarks => "document: redaction removed the bookmarks (document outline)",
            Self::NamedDestinations => {
                "document: redaction removed the named destinations; links that used them now point at their page directly"
            }
            Self::PageLabels => "document: redaction removed the custom page labels",
            Self::Thumbnails => "document: redaction removed the embedded page thumbnails",
            Self::PieceInfo => {
                "document: redaction removed the private application data (/PieceInfo)"
            }
        }
    }
}

/// Dictionary keys removed wherever they appear, and the carrier each belongs to.
const SWEPT_KEYS: [(&[u8], DocumentData); 6] = [
    (b"Metadata", DocumentData::Xmp),
    (b"AF", DocumentData::Attachments),
    (b"EF", DocumentData::Attachments),
    (b"RF", DocumentData::Attachments),
    (b"Thumb", DocumentData::Thumbnails),
    (b"PieceInfo", DocumentData::PieceInfo),
];

fn too_deep() -> PdfCoreError {
    PdfCoreError::Unsupported(
        "PDF objects are nested too deeply to check for hidden document data".to_string(),
    )
}

fn catalog_error(error: lopdf::Error) -> PdfCoreError {
    PdfCoreError::Unsupported(format!(
        "PDF catalog cannot be read for document data removal: {error}"
    ))
}

/// Refuses PDF portfolios, whose real content is the attached files.
pub(crate) fn refuse_portfolio(document: &Document) -> Result<()> {
    if document
        .catalog()
        .is_ok_and(|catalog| catalog.has(b"Collection"))
    {
        return Err(PdfCoreError::Unsupported(
            "PDF portfolios (/Collection) cannot be redacted: their content is the attached files, which redaction removes".to_string(),
        ));
    }
    Ok(())
}

/// Removes every kind of hidden document data and returns the kinds that
/// were present. `skip` leaves one kind in place; only the test hook sets it.
pub(crate) fn remove_document_data(
    document: &mut Document,
    skip: Option<DocumentData>,
) -> Result<BTreeSet<DocumentData>> {
    let wanted = |kind: DocumentData| skip != Some(kind);
    let mut removed = BTreeSet::new();

    if wanted(DocumentData::NamedDestinations) && remove_named_destinations(document)? {
        removed.insert(DocumentData::NamedDestinations);
    }
    if wanted(DocumentData::Info) && remove_info(document) {
        removed.insert(DocumentData::Info);
    }
    for (key, kind) in [
        (b"Outlines".as_slice(), DocumentData::Bookmarks),
        (b"PageLabels", DocumentData::PageLabels),
    ] {
        if wanted(kind)
            && document
                .catalog_mut()
                .map_err(catalog_error)?
                .remove(key)
                .is_some()
        {
            removed.insert(kind);
        }
    }
    if wanted(DocumentData::Attachments) {
        let tree =
            with_names(document, |names| names.remove(b"EmbeddedFiles").is_some()).unwrap_or(false);
        let annotations = remove_file_attachment_annotations(document)?;
        if tree || annotations {
            removed.insert(DocumentData::Attachments);
        }
    }

    let keys: Vec<(&[u8], DocumentData)> = SWEPT_KEYS
        .into_iter()
        .filter(|(_, kind)| wanted(*kind))
        .collect();
    for object in document.objects.values_mut() {
        sweep_object(object, &keys, &mut removed, 0)?;
    }
    sweep_dict(&mut document.trailer, &keys, &mut removed, 0)?;

    if with_names(document, |names| names.is_empty()) == Some(true) {
        document
            .catalog_mut()
            .map_err(catalog_error)?
            .remove(b"Names");
    }
    Ok(removed)
}

/// One warning per removed kind of document data, kind `document`, page `0`.
pub(crate) fn document_data_warnings(removed: &BTreeSet<DocumentData>) -> Vec<RedactionWarning> {
    removed
        .iter()
        .map(|kind| RedactionWarning {
            code: kind.warning_code(),
            page: 0,
            kind: RedactionObjectKind::Document,
            message: kind.message().to_string(),
        })
        .collect()
}

fn remove_info(document: &mut Document) -> bool {
    let root = document
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .ok();
    match document.trailer.remove(b"Info") {
        None => false,
        Some(Object::Reference(id)) => {
            // Null the dictionary as well, so a stray second reference cannot
            // keep the title and author alive.
            if Some(id) != root && matches!(document.objects.get(&id), Some(Object::Dictionary(_)))
            {
                document.objects.insert(id, Object::Null);
            }
            true
        }
        Some(_) => true,
    }
}

/// Runs `edit` on the catalog's `/Names` dictionary, direct or indirect.
fn with_names<R>(document: &mut Document, edit: impl FnOnce(&mut Dictionary) -> R) -> Option<R> {
    let names = document.catalog().ok()?.get(b"Names").ok()?.clone();
    match names {
        Object::Reference(id) => document.get_dictionary_mut(id).ok().map(edit),
        Object::Dictionary(_) => document
            .catalog_mut()
            .ok()?
            .get_mut(b"Names")
            .ok()?
            .as_dict_mut()
            .ok()
            .map(edit),
        _ => None,
    }
}

fn resolve<'a>(document: &'a Document, object: &'a Object) -> &'a Object {
    let mut current = object;
    for _ in 0..32 {
        match current {
            Object::Reference(id) => match document.get_object(*id) {
                Ok(next) => current = next,
                Err(_) => return &Object::Null,
            },
            _ => return current,
        }
    }
    &Object::Null
}

fn names_dict(document: &Document) -> Option<&Dictionary> {
    let catalog = document.catalog().ok()?;
    resolve(document, catalog.get(b"Names").ok()?)
        .as_dict()
        .ok()
}

// ---------------------------------------------------------------------------
// Named destinations
// ---------------------------------------------------------------------------

#[derive(Default)]
struct DestinationMap {
    /// Catalog `/Dests` entries, referenced by name objects.
    by_name: BTreeMap<Vec<u8>, Object>,
    /// `/Names /Dests` tree entries, referenced by strings.
    by_string: BTreeMap<Vec<u8>, Object>,
}

impl DestinationMap {
    fn explicit(&self, reference: &Object) -> Option<&Object> {
        match reference {
            Object::Name(name) => self.by_name.get(name).or_else(|| self.by_string.get(name)),
            Object::String(name, _) => self.by_string.get(name).or_else(|| self.by_name.get(name)),
            _ => None,
        }
    }
}

/// The explicit destination array a named destination resolves to.
fn explicit_destination(document: &Document, value: &Object) -> Option<Object> {
    match resolve(document, value) {
        Object::Array(items) => Some(Object::Array(items.clone())),
        Object::Dictionary(dict) => match resolve(document, dict.get(b"D").ok()?) {
            Object::Array(items) => Some(Object::Array(items.clone())),
            _ => None,
        },
        _ => None,
    }
}

fn collect_name_tree(
    document: &Document,
    node: &Object,
    depth: usize,
    visited: &mut HashSet<ObjectId>,
    out: &mut BTreeMap<Vec<u8>, Object>,
) -> Result<()> {
    if depth > 64 {
        return Err(PdfCoreError::Unsupported(
            "named destination tree is nested too deeply to redirect safely".to_string(),
        ));
    }
    if let Object::Reference(id) = node
        && !visited.insert(*id)
    {
        return Ok(());
    }
    let Ok(dict) = resolve(document, node).as_dict() else {
        return Ok(());
    };
    if let Ok(names) = dict.get(b"Names")
        && let Ok(names) = resolve(document, names).as_array()
    {
        for pair in names.chunks(2) {
            if let [name, value] = pair
                && let Ok(name) = resolve(document, name).as_str()
                && let Some(explicit) = explicit_destination(document, value)
            {
                out.entry(name.to_vec()).or_insert(explicit);
            }
        }
    }
    if out.len() > MAX_NAMED_DESTINATIONS {
        return Err(PdfCoreError::Unsupported(
            "PDF has too many named destinations to redirect safely".to_string(),
        ));
    }
    if let Ok(kids) = dict.get(b"Kids")
        && let Ok(kids) = resolve(document, kids).as_array()
    {
        for kid in kids {
            collect_name_tree(document, kid, depth + 1, visited, out)?;
        }
    }
    Ok(())
}

/// Points every `/Dest` and `GoTo /D` that uses a named destination at its
/// explicit destination, then removes both named-destination stores. A name
/// that resolves nowhere is left as written; the output re-check still
/// searches it.
fn remove_named_destinations(document: &mut Document) -> Result<bool> {
    let catalog = document.catalog().map_err(catalog_error)?;
    let dests = catalog.get(b"Dests").ok().cloned();
    let tree = names_dict(document).and_then(|names| names.get(b"Dests").ok().cloned());
    if dests.is_none() && tree.is_none() {
        return Ok(false);
    }

    let mut map = DestinationMap::default();
    if let Some(dests) = &dests
        && let Ok(dests) = resolve(document, dests).as_dict()
    {
        if dests.len() > MAX_NAMED_DESTINATIONS {
            return Err(PdfCoreError::Unsupported(
                "PDF has too many named destinations to redirect safely".to_string(),
            ));
        }
        for (name, value) in dests.iter() {
            if let Some(explicit) = explicit_destination(document, value) {
                map.by_name.insert(name.clone(), explicit);
            }
        }
    }
    if let Some(tree) = &tree {
        collect_name_tree(document, tree, 0, &mut HashSet::new(), &mut map.by_string)?;
    }

    if !map.by_name.is_empty() || !map.by_string.is_empty() {
        for object in document.objects.values_mut() {
            redirect_named_references(object, &map, 0)?;
        }
    }
    document
        .catalog_mut()
        .map_err(catalog_error)?
        .remove(b"Dests");
    with_names(document, |names| names.remove(b"Dests"));
    Ok(true)
}

fn redirect_named_references(
    object: &mut Object,
    map: &DestinationMap,
    depth: usize,
) -> Result<()> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    let dict = match object {
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &mut stream.dict,
        Object::Array(items) => {
            for item in items {
                redirect_named_references(item, map, depth + 1)?;
            }
            return Ok(());
        }
        _ => return Ok(()),
    };
    let goto = dict.get(b"S").and_then(Object::as_name).ok() == Some(b"GoTo".as_slice());
    for key in [b"Dest".as_slice(), b"D"] {
        if key == b"D" && !goto {
            continue;
        }
        if let Ok(value) = dict.get_mut(key)
            && let Some(explicit) = map.explicit(value)
        {
            *value = explicit.clone();
        }
    }
    for (_, value) in dict.iter_mut() {
        redirect_named_references(value, map, depth + 1)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// File-attachment annotations
// ---------------------------------------------------------------------------

/// Removes every file-attachment annotation, with its popup and replies, from
/// every page. The removed objects are nulled so a structure-tree reference
/// cannot keep them alive.
fn remove_file_attachment_annotations(document: &mut Document) -> Result<bool> {
    struct Entry {
        page: ObjectId,
        index: usize,
        id: Option<ObjectId>,
        attachment: bool,
        /// The annotation's own popup.
        popup: Option<ObjectId>,
        /// The annotation it is a popup of (`/Parent`) or a reply to (`/IRT`).
        owners: Vec<ObjectId>,
    }

    let pages: Vec<ObjectId> = document.get_pages().values().copied().collect();
    let mut entries = Vec::new();
    for page_id in &pages {
        let Ok(page) = document.get_dictionary(*page_id) else {
            continue;
        };
        let Ok(annots) = page.get(b"Annots") else {
            continue;
        };
        let Ok(annots) = resolve(document, annots).as_array() else {
            continue;
        };
        for (index, entry) in annots.iter().enumerate() {
            let id = entry.as_reference().ok();
            let Ok(dict) = resolve(document, entry).as_dict() else {
                continue;
            };
            let attachment = resolve(document, dict.get(b"Subtype").unwrap_or(&Object::Null))
                .as_name()
                .ok()
                == Some(b"FileAttachment".as_slice());
            let popup = dict.get(b"Popup").and_then(Object::as_reference).ok();
            let owners = [b"Parent".as_slice(), b"IRT"]
                .iter()
                .filter_map(|key| dict.get(key).ok()?.as_reference().ok())
                .collect();
            entries.push(Entry {
                page: *page_id,
                index,
                id,
                attachment,
                popup,
                owners,
            });
        }
    }

    // File-attachment annotations that no page lists (reachable only through
    // the structure tree, say) go too, with the popups and replies that point
    // at them.
    let listed: HashSet<ObjectId> = entries.iter().filter_map(|entry| entry.id).collect();
    let mut orphans: BTreeSet<ObjectId> = BTreeSet::new();
    let mut orphan_popups: BTreeSet<ObjectId> = BTreeSet::new();
    for (id, object) in &document.objects {
        if listed.contains(id) {
            continue;
        }
        let Ok(dict) = object.as_dict() else {
            continue;
        };
        if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"FileAttachment".as_slice())
        {
            orphans.insert(*id);
            if let Ok(popup) = dict.get(b"Popup").and_then(Object::as_reference) {
                orphan_popups.insert(popup);
            }
        }
    }

    let mut doomed: BTreeSet<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.attachment)
        .map(|(index, _)| index)
        .collect();
    if doomed.is_empty() && orphans.is_empty() {
        return Ok(false);
    }
    // A removed annotation takes its popup, and every popup or reply that
    // points back at it, with it. The note an attachment replies to stays.
    let doomed_ids_of = |doomed: &BTreeSet<usize>| -> BTreeSet<ObjectId> {
        doomed
            .iter()
            .filter_map(|index| entries[*index].id)
            .chain(orphans.iter().copied())
            .collect()
    };
    loop {
        let doomed_ids = doomed_ids_of(&doomed);
        let doomed_popups: BTreeSet<ObjectId> = doomed
            .iter()
            .filter_map(|index| entries[*index].popup)
            .chain(orphan_popups.iter().copied())
            .collect();
        let more: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(index, entry)| {
                !doomed.contains(index)
                    && (entry.owners.iter().any(|id| doomed_ids.contains(id))
                        || entry.id.is_some_and(|id| doomed_popups.contains(&id)))
            })
            .map(|(index, _)| index)
            .collect();
        if more.is_empty() {
            break;
        }
        doomed.extend(more);
    }

    let doomed_ids = doomed_ids_of(&doomed);
    let doomed_slots: BTreeSet<(ObjectId, usize)> = doomed
        .iter()
        .map(|index| (entries[*index].page, entries[*index].index))
        .collect();
    for page_id in &pages {
        let Some(annots) = document
            .get_dictionary(*page_id)
            .ok()
            .and_then(|page| page.get(b"Annots").ok())
            .and_then(|annots| resolve(document, annots).as_array().ok())
            .cloned()
        else {
            continue;
        };
        let count = annots.len();
        let kept: Vec<Object> = annots
            .into_iter()
            .enumerate()
            .filter(|(index, entry)| {
                !doomed_slots.contains(&(*page_id, *index))
                    && !entry
                        .as_reference()
                        .is_ok_and(|id| doomed_ids.contains(&id))
            })
            .map(|(_, entry)| entry)
            .collect();
        if kept.len() == count {
            continue;
        }
        let page = document.get_dictionary_mut(*page_id).map_err(|error| {
            PdfCoreError::Unsupported(format!(
                "page dictionary cannot be updated for attachment removal: {error}"
            ))
        })?;
        if kept.is_empty() {
            page.remove(b"Annots");
        } else {
            page.set("Annots", Object::Array(kept));
        }
    }
    for id in doomed_ids {
        document.objects.insert(id, Object::Null);
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// Key sweep
// ---------------------------------------------------------------------------

fn sweep_object(
    object: &mut Object,
    keys: &[(&[u8], DocumentData)],
    removed: &mut BTreeSet<DocumentData>,
    depth: usize,
) -> Result<()> {
    match object {
        Object::Dictionary(dict) => sweep_dict(dict, keys, removed, depth),
        Object::Stream(stream) => sweep_dict(&mut stream.dict, keys, removed, depth),
        Object::Array(items) => {
            if depth > MAX_NESTING {
                return Err(too_deep());
            }
            for item in items {
                sweep_object(item, keys, removed, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn sweep_dict(
    dict: &mut Dictionary,
    keys: &[(&[u8], DocumentData)],
    removed: &mut BTreeSet<DocumentData>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    for (key, kind) in keys {
        if dict.remove(key).is_some() {
            removed.insert(*kind);
        }
    }
    for (_, value) in dict.iter_mut() {
        sweep_object(value, keys, removed, depth + 1)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Output re-check: no carrier remains
// ---------------------------------------------------------------------------

fn leftover(what: &str) -> PdfCoreError {
    PdfCoreError::Unsupported(format!(
        "redaction output verification found {what}, which redaction must remove"
    ))
}

/// Fails closed when any kind of hidden document data survived into `document`.
pub(crate) fn verify_document_data_removed(document: &Document) -> Result<()> {
    if document.trailer.has(b"Info") {
        return Err(leftover("the document information dictionary (/Info)"));
    }
    let catalog = document.catalog().map_err(|error| {
        PdfCoreError::Unsupported(format!(
            "redaction output verification could not read the catalog: {error}"
        ))
    })?;
    for (key, what) in [
        (b"Outlines".as_slice(), "bookmarks (/Outlines)"),
        (b"Dests", "named destinations (/Dests)"),
        (b"PageLabels", "page labels (/PageLabels)"),
        (b"Collection", "a portfolio (/Collection)"),
    ] {
        if catalog.has(key) {
            return Err(leftover(what));
        }
    }
    if let Some(names) = names_dict(document) {
        if names.has(b"EmbeddedFiles") {
            return Err(leftover("embedded files (/Names /EmbeddedFiles)"));
        }
        if names.has(b"Dests") {
            return Err(leftover("named destinations (/Names /Dests)"));
        }
    }
    check_object(&Object::Dictionary(document.trailer.clone()), 0)?;
    for object in document.objects.values() {
        check_object(object, 0)?;
    }
    Ok(())
}

fn check_object(object: &Object, depth: usize) -> Result<()> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    let dict = match object {
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &stream.dict,
        Object::Array(items) => {
            for item in items {
                check_object(item, depth + 1)?;
            }
            return Ok(());
        }
        _ => return Ok(()),
    };
    for (key, what) in [
        (b"Metadata".as_slice(), "XMP metadata (/Metadata)"),
        (b"AF", "associated files (/AF)"),
        (b"EF", "embedded files (/EF)"),
        (b"RF", "embedded files (/RF)"),
        (b"Thumb", "a page thumbnail (/Thumb)"),
        (b"PieceInfo", "private application data (/PieceInfo)"),
    ] {
        if dict.has(key) {
            return Err(leftover(what));
        }
    }
    let name = |key: &[u8]| dict.get(key).and_then(Object::as_name).ok();
    if name(b"Subtype") == Some(b"FileAttachment".as_slice()) {
        return Err(leftover("a file-attachment annotation"));
    }
    match name(b"Type") {
        Some(b"EmbeddedFile") => return Err(leftover("an embedded file stream")),
        Some(b"Metadata") => return Err(leftover("an XMP metadata stream")),
        Some(b"Outlines") => return Err(leftover("bookmarks (/Outlines)")),
        _ => {}
    }
    for (_, value) in dict.iter() {
        check_object(value, depth + 1)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Output re-check: no copy of the redacted text outside the page content
// ---------------------------------------------------------------------------

/// Turns raw redacted texts into the strings searched for: one per line,
/// whitespace collapsed, at least four non-space characters, at most 1,024
/// characters, no duplicates.
fn search_texts(redacted_text: &[String]) -> Result<BTreeSet<String>> {
    let mut texts = BTreeSet::new();
    for text in redacted_text {
        for line in text.split(['\r', '\n']) {
            let mut collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
            if collapsed.chars().filter(|c| !c.is_whitespace()).count() < MIN_REDACTED_TEXT_CHARS {
                continue;
            }
            if let Some((cut, _)) = collapsed.char_indices().nth(MAX_REDACTED_TEXT_CHARS) {
                collapsed.truncate(cut);
            }
            texts.insert(collapsed);
            if texts.len() > MAX_REDACTED_TEXTS {
                return Err(too_much_text());
            }
        }
    }
    Ok(texts)
}

fn too_much_text() -> PdfCoreError {
    PdfCoreError::Unsupported(
        "redaction removed too much text to re-check the output safely".to_string(),
    )
}

/// The byte forms a text takes inside a PDF: UTF-8, UTF-16 in both byte
/// orders, and PDFDocEncoding when every character has a PDFDocEncoding byte.
fn encodings(text: &str, pdf_doc: &HashMap<char, u8>) -> Vec<Vec<u8>> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut forms = vec![
        text.as_bytes().to_vec(),
        units.iter().flat_map(|unit| unit.to_be_bytes()).collect(),
        units.iter().flat_map(|unit| unit.to_le_bytes()).collect(),
    ];
    if let Some(bytes) = text
        .chars()
        .map(|character| pdf_doc.get(&character).copied())
        .collect::<Option<Vec<u8>>>()
    {
        forms.push(bytes);
    }
    forms
}

/// Multi-pattern byte search: a bitmap over the first two bytes skips most
/// positions, and a map on the first four bytes finds the candidates.
struct Matcher {
    patterns: Vec<Vec<u8>>,
    by_prefix: HashMap<[u8; 4], Vec<usize>>,
    first_pairs: Vec<u64>,
}

impl Matcher {
    fn new(redacted_text: &[String]) -> Result<Option<Self>> {
        let texts = search_texts(redacted_text)?;
        if texts.is_empty() {
            return Ok(None);
        }
        let pdf_doc: HashMap<char, u8> = (0..=255u8)
            .map(|byte| (crate::meta::pdf_doc_char(byte), byte))
            .collect();
        let mut unique = BTreeSet::new();
        let mut total = 0usize;
        for text in &texts {
            for form in encodings(text, &pdf_doc) {
                let length = form.len();
                if length >= 4 && unique.insert(form) {
                    total = total.saturating_add(length);
                }
            }
            if total > MAX_REDACTED_TEXT_BYTES {
                return Err(too_much_text());
            }
        }
        let patterns: Vec<Vec<u8>> = unique.into_iter().collect();
        let mut by_prefix: HashMap<[u8; 4], Vec<usize>> = HashMap::new();
        let mut first_pairs = vec![0u64; 1024];
        for (index, pattern) in patterns.iter().enumerate() {
            by_prefix
                .entry([pattern[0], pattern[1], pattern[2], pattern[3]])
                .or_default()
                .push(index);
            let pair = usize::from(u16::from_be_bytes([pattern[0], pattern[1]]));
            first_pairs[pair / 64] |= 1 << (pair % 64);
        }
        Ok(Some(Self {
            patterns,
            by_prefix,
            first_pairs,
        }))
    }

    fn found_in(&self, haystack: &[u8]) -> bool {
        if haystack.len() < 4 {
            return false;
        }
        for start in 0..=haystack.len() - 4 {
            let pair = usize::from(u16::from_be_bytes([haystack[start], haystack[start + 1]]));
            if (self.first_pairs[pair / 64] & (1 << (pair % 64))) == 0 {
                continue;
            }
            let prefix = [
                haystack[start],
                haystack[start + 1],
                haystack[start + 2],
                haystack[start + 3],
            ];
            if let Some(candidates) = self.by_prefix.get(&prefix)
                && candidates
                    .iter()
                    .any(|index| haystack[start..].starts_with(&self.patterns[*index]))
            {
                return true;
            }
        }
        false
    }
}

/// Fails closed when a redacted text of four or more characters appears in
/// any decoded string or stream of `document` outside the page content.
pub(crate) fn verify_no_hidden_copies(document: &Document, redacted_text: &[String]) -> Result<()> {
    let Some(matcher) = Matcher::new(redacted_text)? else {
        return Ok(());
    };
    let scope = PageScope::of(document)?;
    let mut search = Search {
        matcher,
        stream_budget: MAX_SEARCHED_STREAM_BYTES,
    };
    search.dict(&document.trailer, Place::Trailer, false, 0)?;
    for (id, object) in &document.objects {
        if scope.content.contains(id) {
            continue;
        }
        let page_node = scope.page_nodes.contains(id);
        search.object(object, Place::Object(*id), b"", page_node, 0)?;
    }
    // A form the pages list but never draw is not page content.
    for id in undrawn_forms(document)? {
        if let Ok(Object::Stream(stream)) = document.get_object(id) {
            search.stream_data(stream, Place::Object(id), b"")?;
        }
    }
    Ok(())
}

/// The resource dictionary an object names with `/Resources`, if any.
fn own_resources<'a>(document: &'a Document, dict: &'a Dictionary) -> Option<&'a Dictionary> {
    resolve(document, dict.get(b"Resources").ok()?)
        .as_dict()
        .ok()
}

/// One category (`/XObject`, `/Font`, ...) of a resource dictionary.
fn resource_category<'a>(
    document: &'a Document,
    resources: &'a Dictionary,
    category: &[u8],
) -> Option<&'a Dictionary> {
    resolve(document, resources.get(category).ok()?)
        .as_dict()
        .ok()
}

/// The page's `/Resources`, inherited from the page tree when it has none.
fn page_resources(document: &Document, page_id: ObjectId) -> Option<&Dictionary> {
    let mut node = Some(page_id);
    for _ in 0..64 {
        let dict = document.get_dictionary(node?).ok()?;
        if let Some(resources) = own_resources(document, dict) {
            return Some(resources);
        }
        node = dict.get(b"Parent").and_then(Object::as_reference).ok();
    }
    None
}

/// The content stream ids of a page's `/Contents`.
fn page_content_streams(document: &Document, page: &Dictionary) -> Vec<ObjectId> {
    let Ok(contents) = page.get(b"Contents") else {
        return Vec::new();
    };
    match contents {
        Object::Reference(id) => match document.get_object(*id) {
            Ok(Object::Array(items)) => items
                .iter()
                .filter_map(|item| item.as_reference().ok())
                .collect(),
            _ => vec![*id],
        },
        Object::Array(items) => items
            .iter()
            .filter_map(|item| item.as_reference().ok())
            .collect(),
        _ => Vec::new(),
    }
}

/// Form XObjects that a resource dictionary of the page content lists but
/// that no page, form, tiling pattern, Type 3 glyph, soft mask or annotation
/// appearance draws, and the forms listed only inside those. Their content
/// is not page content, so it is searched like any other data.
fn undrawn_forms(document: &Document) -> Result<Vec<ObjectId>> {
    struct Scan<'a> {
        stream: ObjectId,
        resources: Option<&'a Dictionary>,
    }
    fn is_form(stream: &Stream) -> bool {
        stream.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Form".as_slice())
    }
    let too_much = || {
        PdfCoreError::Unsupported(
            "redaction output has too much page content to re-check".to_string(),
        )
    };

    let mut queue: Vec<Scan<'_>> = Vec::new();
    let mut drawn: HashSet<ObjectId> = HashSet::new();
    for page_id in document.get_pages().into_values() {
        let Ok(page) = document.get_dictionary(page_id) else {
            continue;
        };
        let resources = page_resources(document, page_id);
        for stream in page_content_streams(document, page) {
            queue.push(Scan { stream, resources });
        }
        let Some(annots) = page
            .get(b"Annots")
            .ok()
            .and_then(|annots| resolve(document, annots).as_array().ok())
        else {
            continue;
        };
        for annot in annots {
            let Some(appearances) = resolve(document, annot)
                .as_dict()
                .ok()
                .and_then(|annot| annot.get(b"AP").ok())
                .and_then(|ap| resolve(document, ap).as_dict().ok())
            else {
                continue;
            };
            for (_, appearance) in appearances.iter() {
                let states: Vec<&Object> = match resolve(document, appearance) {
                    Object::Dictionary(states) => states.iter().map(|(_, state)| state).collect(),
                    _ => vec![appearance],
                };
                for state in states {
                    if let Ok(id) = state.as_reference()
                        && let Ok(Object::Stream(form)) = document.get_object(id)
                    {
                        drawn.insert(id);
                        queue.push(Scan {
                            stream: id,
                            resources: own_resources(document, &form.dict),
                        });
                    }
                }
            }
        }
    }

    // Follow every name a scanned stream uses into the resources it draws
    // with. A stream that cannot be decoded counts as using every name.
    let mut listed: BTreeMap<ObjectId, Option<&Dictionary>> = BTreeMap::new();
    let mut scanned: HashSet<ObjectId> = HashSet::new();
    let mut budget = MAX_SCANNED_CONTENT_BYTES;
    while let Some(Scan { stream, resources }) = queue.pop() {
        if !scanned.insert(stream) {
            continue;
        }
        if scanned.len() > MAX_SCANNED_STREAMS {
            return Err(too_much());
        }
        let Ok(Object::Stream(content)) = document.get_object(stream) else {
            continue;
        };
        let names = match decode_bounded(content) {
            Ok(data) => {
                budget = budget.checked_sub(data.len()).ok_or_else(too_much)?;
                Some(scan_names(&data))
            }
            Err(_) => None,
        };
        let Some(resources) = resources else {
            continue;
        };
        let used = |name: &[u8]| names.as_ref().is_none_or(|names| names.contains(name));
        if let Some(xobjects) = resource_category(document, resources, b"XObject") {
            for (name, value) in xobjects.iter() {
                let Ok(id) = value.as_reference() else {
                    continue;
                };
                let Ok(Object::Stream(form)) = document.get_object(id) else {
                    continue;
                };
                if !is_form(form) {
                    continue;
                }
                let form_resources = own_resources(document, &form.dict).or(Some(resources));
                listed.entry(id).or_insert(form_resources);
                if used(name) {
                    drawn.insert(id);
                    queue.push(Scan {
                        stream: id,
                        resources: form_resources,
                    });
                }
            }
        }
        if let Some(patterns) = resource_category(document, resources, b"Pattern") {
            for (name, value) in patterns.iter() {
                if used(name)
                    && let Ok(id) = value.as_reference()
                    && let Ok(Object::Stream(pattern)) = document.get_object(id)
                {
                    queue.push(Scan {
                        stream: id,
                        resources: own_resources(document, &pattern.dict).or(Some(resources)),
                    });
                }
            }
        }
        if let Some(fonts) = resource_category(document, resources, b"Font") {
            for (name, value) in fonts.iter() {
                let Ok(font) = resolve(document, value).as_dict() else {
                    continue;
                };
                if !used(name)
                    || font.get(b"Subtype").and_then(Object::as_name).ok()
                        != Some(b"Type3".as_slice())
                {
                    continue;
                }
                let font_resources = own_resources(document, font).or(Some(resources));
                let Some(procedures) = font
                    .get(b"CharProcs")
                    .ok()
                    .and_then(|procedures| resolve(document, procedures).as_dict().ok())
                else {
                    continue;
                };
                for (_, procedure) in procedures.iter() {
                    if let Ok(id) = procedure.as_reference() {
                        queue.push(Scan {
                            stream: id,
                            resources: font_resources,
                        });
                    }
                }
            }
        }
        if let Some(states) = resource_category(document, resources, b"ExtGState") {
            for (name, value) in states.iter() {
                if used(name)
                    && let Ok(state) = resolve(document, value).as_dict()
                    && let Ok(mask) = state.get(b"SMask")
                    && let Ok(mask) = resolve(document, mask).as_dict()
                    && let Ok(id) = mask.get(b"G").and_then(Object::as_reference)
                    && let Ok(Object::Stream(group)) = document.get_object(id)
                {
                    drawn.insert(id);
                    queue.push(Scan {
                        stream: id,
                        resources: own_resources(document, &group.dict).or(Some(resources)),
                    });
                }
            }
        }
    }

    // Forms listed only inside undrawn forms are undrawn too.
    let mut undrawn: BTreeSet<ObjectId> = listed
        .keys()
        .copied()
        .filter(|id| !drawn.contains(id))
        .collect();
    let mut pending: Vec<ObjectId> = undrawn.iter().copied().collect();
    while let Some(id) = pending.pop() {
        if undrawn.len() > MAX_SCANNED_STREAMS {
            return Err(too_much());
        }
        let Some(resources) = listed.get(&id).copied().flatten() else {
            continue;
        };
        let Some(xobjects) = resource_category(document, resources, b"XObject") else {
            continue;
        };
        for (_, value) in xobjects.iter() {
            if let Ok(inner) = value.as_reference()
                && !drawn.contains(&inner)
                && let Ok(Object::Stream(form)) = document.get_object(inner)
                && is_form(form)
                && undrawn.insert(inner)
            {
                listed
                    .entry(inner)
                    .or_insert(own_resources(document, &form.dict).or(Some(resources)));
                pending.push(inner);
            }
        }
    }
    Ok(undrawn.into_iter().collect())
}

/// The objects that make up the page content, which the search skips, and the
/// page-tree nodes whose `/Contents` and `/Resources` belong to it.
struct PageScope {
    content: HashSet<ObjectId>,
    page_nodes: HashSet<ObjectId>,
}

impl PageScope {
    fn of(document: &Document) -> Result<Self> {
        let mut roots: Vec<Object> = Vec::new();
        let mut page_nodes = HashSet::new();
        for page_id in document.get_pages().into_values() {
            let mut node = Some(page_id);
            let mut depth = 0;
            while let Some(id) = node {
                if depth > 64 || !page_nodes.insert(id) {
                    break;
                }
                depth += 1;
                let Ok(dict) = document.get_dictionary(id) else {
                    break;
                };
                for key in [b"Contents".as_slice(), b"Resources", b"Group"] {
                    if let Ok(value) = dict.get(key) {
                        roots.push(value.clone());
                    }
                }
                if id == page_id
                    && let Ok(annots) = dict.get(b"Annots")
                    && let Ok(annots) = resolve(document, annots).as_array()
                {
                    for annot in annots {
                        if let Ok(annot) = resolve(document, annot).as_dict()
                            && let Ok(appearance) = annot.get(b"AP")
                        {
                            roots.push(appearance.clone());
                        }
                    }
                }
                node = dict.get(b"Parent").and_then(Object::as_reference).ok();
            }
        }
        if let Ok(catalog) = document.catalog() {
            if let Ok(intents) = catalog.get(b"OutputIntents") {
                roots.push(intents.clone());
            }
            if let Ok(form) = catalog.get(b"AcroForm")
                && let Ok(form) = resolve(document, form).as_dict()
                && let Ok(resources) = form.get(b"DR")
            {
                roots.push(resources.clone());
            }
        }

        let mut content = HashSet::new();
        let mut pending = Vec::new();
        for root in &roots {
            collect_references(root, &mut pending, 0)?;
        }
        while let Some(id) = pending.pop() {
            if content.contains(&id) {
                continue;
            }
            let Ok(object) = document.get_object(id) else {
                continue;
            };
            let dict = match object {
                Object::Dictionary(dict) => Some(dict),
                Object::Stream(stream) => Some(&stream.dict),
                _ => None,
            };
            // Never pull document structure into the page content through a
            // stray back-reference.
            if dict.is_some_and(|dict| {
                matches!(
                    dict.get(b"Type").and_then(Object::as_name).ok(),
                    Some(b"Page" | b"Pages" | b"Catalog" | b"Annot")
                )
            }) {
                continue;
            }
            content.insert(id);
            collect_references(object, &mut pending, 0)?;
        }
        Ok(Self {
            content,
            page_nodes,
        })
    }
}

fn collect_references(object: &Object, out: &mut Vec<ObjectId>, depth: usize) -> Result<()> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    match object {
        Object::Reference(id) => out.push(*id),
        Object::Array(items) => {
            for item in items {
                collect_references(item, out, depth + 1)?;
            }
        }
        Object::Dictionary(dict) => collect_dict_references(dict, out, depth)?,
        Object::Stream(stream) => collect_dict_references(&stream.dict, out, depth)?,
        _ => {}
    }
    Ok(())
}

fn collect_dict_references(dict: &Dictionary, out: &mut Vec<ObjectId>, depth: usize) -> Result<()> {
    for (key, value) in dict.iter() {
        if matches!(key.as_slice(), b"Parent" | b"P") {
            continue;
        }
        collect_references(value, out, depth + 1)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Place {
    Trailer,
    Object(ObjectId),
}

struct Search {
    matcher: Matcher,
    stream_budget: usize,
}

impl Search {
    fn hit(place: Place, key: &[u8]) -> PdfCoreError {
        let place = match place {
            Place::Trailer => "the trailer".to_string(),
            Place::Object(id) => format!("object {} {}", id.0, id.1),
        };
        let key = if key.is_empty() {
            String::new()
        } else {
            format!(", /{}", String::from_utf8_lossy(key))
        };
        PdfCoreError::Unsupported(format!(
            "redaction output verification found redacted text outside the page content ({place}{key}); redact or remove that content too"
        ))
    }

    fn object(
        &mut self,
        object: &Object,
        place: Place,
        key: &[u8],
        page_node: bool,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_NESTING {
            return Err(too_deep());
        }
        match object {
            Object::String(bytes, _) => {
                if self.matcher.found_in(bytes) {
                    return Err(Self::hit(place, key));
                }
            }
            // Names are structural, except a named-destination reference
            // left in a link or GoTo action.
            Object::Name(bytes) if matches!(key, b"Dest" | b"D") => {
                if self.matcher.found_in(bytes) {
                    return Err(Self::hit(place, key));
                }
            }
            Object::Array(items) => {
                // An explicit destination array holds only structural names.
                let key = if matches!(key, b"Dest" | b"D") {
                    b"".as_slice()
                } else {
                    key
                };
                for item in items {
                    self.object(item, place, key, false, depth + 1)?;
                }
            }
            Object::Dictionary(dict) => self.dict(dict, place, page_node, depth + 1)?,
            Object::Stream(stream) => {
                self.dict(&stream.dict, place, page_node, depth + 1)?;
                self.stream_data(stream, place, key)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn dict(
        &mut self,
        dict: &Dictionary,
        place: Place,
        page_node: bool,
        depth: usize,
    ) -> Result<()> {
        let page_node = page_node
            || matches!(
                dict.get(b"Type").and_then(Object::as_name).ok(),
                Some(b"Page" | b"Pages")
            );
        for (key, value) in dict.iter() {
            let skip = match key.as_slice() {
                // Page content held directly in a page-tree node.
                b"Contents" | b"Resources" => page_node,
                // Annotation appearances and form default resources are
                // page content too.
                b"AP" | b"DR" => true,
                // Dates cannot be a copy of the text but often share digits
                // with it.
                b"CreationDate" | b"ModDate" | b"M" | b"LastModified" => {
                    matches!(value, Object::String(..))
                }
                _ => false,
            };
            if !skip {
                self.object(value, place, key, false, depth)?;
            }
        }
        Ok(())
    }

    fn stream_data(&mut self, stream: &Stream, place: Place, key: &[u8]) -> Result<()> {
        // Image samples are pixels, not text, and would match by chance.
        if stream.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image".as_slice()) {
            return Ok(());
        }
        let data: Cow<'_, [u8]> = match decode_bounded(stream) {
            Ok(data) => Cow::Owned(data),
            Err(DecodeError::Limit) => {
                return Err(PdfCoreError::Unsupported(
                    "redaction output verification could not decode a stream within the size limit"
                        .to_string(),
                ));
            }
            // A filter the re-check cannot decode is searched as stored.
            Err(DecodeError::Unsupported(_)) => Cow::Borrowed(&stream.content),
        };
        self.stream_budget = self.stream_budget.checked_sub(data.len()).ok_or_else(|| {
            PdfCoreError::Unsupported(
                "redaction output has too much stream data outside the page content to re-check"
                    .to_string(),
            )
        })?;
        if self.matcher.found_in(&data) {
            return Err(Self::hit(place, key));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_texts_keep_lines_of_four_or_more_characters() {
        let texts = search_texts(&[
            "  John   Smith \n".to_string(),
            "abc".to_string(),
            "a b c d".to_string(),
            "line one\r\nline two".to_string(),
        ])
        .expect("normalize texts");
        assert_eq!(
            texts.into_iter().collect::<Vec<_>>(),
            ["John Smith", "a b c d", "line one", "line two"]
        );
    }

    #[test]
    fn matcher_finds_every_encoding() {
        let matcher = Matcher::new(&["Zürich-7".to_string()])
            .expect("build matcher")
            .expect("one text");
        let utf8 = "x Zürich-7 y".as_bytes().to_vec();
        let utf16be: Vec<u8> = "Zürich-7"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        let utf16le: Vec<u8> = "Zürich-7"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let pdf_doc = b"Z\xFCrich-7".to_vec();
        for haystack in [utf8, utf16be, utf16le, pdf_doc] {
            assert!(matcher.found_in(&haystack), "{haystack:?}");
        }
        assert!(!matcher.found_in(b"Zurich-7"));
        assert!(!matcher.found_in(b"Z"));
    }

    #[test]
    fn short_texts_build_no_matcher() {
        assert!(
            Matcher::new(&["abc".to_string()])
                .expect("matcher")
                .is_none()
        );
    }

    #[test]
    fn warning_codes_map_back_to_their_carrier() {
        for kind in DocumentData::ALL {
            assert_eq!(
                DocumentData::from_warning_code(kind.warning_code().as_str()),
                Some(kind)
            );
            assert!(kind.message().len() <= 512);
            assert!(kind.message().starts_with("document: "));
        }
        assert_eq!(DocumentData::from_warning_code("over_redaction"), None);
    }
}
