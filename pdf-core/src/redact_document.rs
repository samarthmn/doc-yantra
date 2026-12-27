//! Hidden document data for Zone 1 redaction (DK-24).
//!
//! A redacted PDF must not keep a copy of the removed text anywhere else in
//! the file. Before the pages are rewritten, redaction removes the
//! document-level places such copies hide in: the Info dictionary, every XMP
//! `/Metadata` stream, embedded files and `/AF` associated files,
//! file-attachment annotations, bookmarks, named destinations, page labels,
//! page thumbnails and `/PieceInfo`. Links and `GoTo` actions that used a
//! named destination are pointed at their page directly first. Tags, scripts,
//! form data and hidden pages go too (`redact_extras`). Portfolios
//! (`/Collection`) are refused: their content is the attached files.
//!
//! The document is then built anew from its pages (`redact_rebuild`), which
//! leaves out what no page uses, and the saved output is checked again. None of
//! those carriers may remain, and every decoded string and stream outside the
//! page content is searched for each redacted text of four or more characters,
//! in UTF-8, UTF-16 and PDFDocEncoding. A hit fails closed. Page content —
//! content streams, the resources they draw with, annotation appearances and
//! the form default resources — is not searched: the same words may
//! legitimately appear on another page or outside the redacted areas. Layers
//! and property lists that content names are searched.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::error::{PdfCoreError, Result};
use crate::prune::{
    DEFAULT_COLOR_SPACES, DecodeError, Leftovers, MAX_NAMES, RESOURCE_CATEGORIES, decode_bounded,
    ends_in_image_codec, scan_names,
};
use crate::redact_copies::Matcher;
use crate::redact_extras::{self, TAG_KEYS};
use crate::redact_rebuild;
use crate::redact_types::{RedactionObjectKind, RedactionWarning, RedactionWarningCode};

/// Deepest object nesting walked when removing or checking document data.
pub(crate) const MAX_NESTING: usize = 256;
/// Most entries read from one named-destination tree or dictionary.
const MAX_NAMED_DESTINATIONS: usize = 200_000;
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
    Tags,
    Scripts,
    FormData,
    HiddenPages,
}

impl DocumentData {
    pub(crate) const ALL: [Self; 12] = [
        Self::Info,
        Self::Xmp,
        Self::Attachments,
        Self::Bookmarks,
        Self::NamedDestinations,
        Self::PageLabels,
        Self::Thumbnails,
        Self::PieceInfo,
        Self::Tags,
        Self::Scripts,
        Self::FormData,
        Self::HiddenPages,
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
            Self::Tags => RedactionWarningCode::TagsRemoved,
            Self::Scripts => RedactionWarningCode::ScriptsRemoved,
            Self::FormData => RedactionWarningCode::FormDataRemoved,
            Self::HiddenPages => RedactionWarningCode::HiddenPagesRemoved,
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
            Self::Tags => {
                "document: redaction removed the accessibility tags (structure tree), which can repeat the redacted text"
            }
            Self::Scripts => {
                "document: redaction removed the scripts and the actions that run by themselves; form fields no longer calculate"
            }
            Self::FormData => {
                "document: redaction removed the XFA form data; the form fields themselves stay"
            }
            Self::HiddenPages => {
                "document: redaction removed page templates and pages that are not in the page tree"
            }
        }
    }
}

/// Dictionary keys removed wherever they appear, and the carrier each belongs to.
const SWEPT_KEYS: [(&[u8], DocumentData); 8] = [
    (b"Metadata", DocumentData::Xmp),
    (b"AF", DocumentData::Attachments),
    (b"EF", DocumentData::Attachments),
    (b"RF", DocumentData::Attachments),
    (b"Thumb", DocumentData::Thumbnails),
    (b"PieceInfo", DocumentData::PieceInfo),
    (TAG_KEYS[0], DocumentData::Tags),
    (TAG_KEYS[1], DocumentData::Tags),
];

pub(crate) fn too_deep() -> PdfCoreError {
    PdfCoreError::Unsupported(
        "PDF objects are nested too deeply to check for hidden document data".to_string(),
    )
}

pub(crate) fn catalog_error(error: lopdf::Error) -> PdfCoreError {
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

type Remove = fn(&mut Document) -> Result<bool>;

/// The carriers that `redact_extras` removes.
const EXTRAS: [(DocumentData, Remove); 4] = [
    (DocumentData::Tags, redact_extras::remove_tags),
    (DocumentData::Scripts, redact_extras::remove_scripts),
    (DocumentData::FormData, redact_extras::remove_form_data),
    (
        DocumentData::HiddenPages,
        redact_extras::remove_hidden_pages,
    ),
];

/// Removes every kind of hidden document data and returns the kinds that
/// were present. `skip` leaves one kind in place; only the test hook sets it.
pub(crate) fn remove_document_data(
    document: &mut Document,
    skip: Option<DocumentData>,
) -> Result<BTreeSet<DocumentData>> {
    let wanted = |kind: DocumentData| skip != Some(kind);
    let mut removed = BTreeSet::new();

    redact_extras::refuse_unclear_page_tree(document)?;
    for (kind, remove) in EXTRAS {
        if wanted(kind) && remove(document)? {
            removed.insert(kind);
        }
    }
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
        let tree = with_catalog_entry(document, b"Names", |names| {
            names.remove(b"EmbeddedFiles").is_some()
        })
        .unwrap_or(false);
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

    if with_catalog_entry(document, b"Names", |names| names.is_empty()) == Some(true) {
        document
            .catalog_mut()
            .map_err(catalog_error)?
            .remove(b"Names");
    }
    redact_rebuild::drop_unlinked(document)?;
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

/// Runs `edit` on the dictionary that the catalog names with `key`, direct or
/// indirect.
pub(crate) fn with_catalog_entry<R>(
    document: &mut Document,
    key: &[u8],
    edit: impl FnOnce(&mut Dictionary) -> R,
) -> Option<R> {
    let entry = document.catalog().ok()?.get(key).ok()?;
    match entry {
        Object::Reference(id) => {
            let id = *id;
            document.get_dictionary_mut(id).ok().map(edit)
        }
        Object::Dictionary(_) => document
            .catalog_mut()
            .ok()?
            .get_mut(key)
            .ok()?
            .as_dict_mut()
            .ok()
            .map(edit),
        _ => None,
    }
}

pub(crate) fn resolve<'a>(document: &'a Document, object: &'a Object) -> &'a Object {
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
    with_catalog_entry(document, b"Names", |names| names.remove(b"Dests"));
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

/// Fails closed when any kind of hidden document data is in `document`: once
/// after the removal, and again in the output.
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
    if let Some(extra) = redact_extras::find_extra(document)? {
        return Err(leftover(extra));
    }
    Ok(())
}

/// Fails closed when the output has more than its pages need: a file
/// identifier, or resources that no content uses.
pub(crate) fn verify_nothing_unused(document: &Document) -> Result<()> {
    if document.trailer.has(b"ID") {
        return Err(leftover("a file identifier (/ID)"));
    }
    if has_unused_resources(document)? {
        return Err(leftover("resources that no page content uses"));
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

/// Fails closed when a redacted text of four or more characters appears in
/// any decoded string or stream of `document` outside the page content, or
/// when such a stream cannot be decoded.
pub(crate) fn verify_no_hidden_copies(document: &Document, matcher: &Matcher) -> Result<()> {
    let scope = PageScope::of(document)?;
    let mut search = Search {
        document,
        matcher,
        stream_budget: MAX_SEARCHED_STREAM_BYTES,
    };
    search.dict(&document.trailer, Place::Trailer, false, 0)?;
    for (id, object) in &document.objects {
        let place = Place::Object(*id);
        let page_node = scope.page_nodes.contains(id);
        if !scope.content.contains(id) {
            search.object(object, place, b"", page_node, 0)?;
        }
        if page_node || scope.content.contains(id) {
            search.property_lists(object, place, 0)?;
        }
    }
    Ok(())
}

/// A resource dictionary, or one category of it, with the indirect object
/// that is it or holds it, to say where a hit sits.
#[derive(Clone, Copy)]
pub(crate) struct Resources<'a> {
    pub(crate) dict: &'a Dictionary,
    pub(crate) holder: ObjectId,
}

/// `object` with references followed, and the indirect object that is it,
/// or `holder` when it is a direct object inside `holder`.
pub(crate) fn resolve_held<'a>(
    document: &'a Document,
    object: &'a Object,
    holder: ObjectId,
) -> (&'a Object, ObjectId) {
    let mut current = object;
    let mut id = holder;
    for _ in 0..32 {
        match current {
            Object::Reference(next) => match document.get_object(*next) {
                Ok(object) => {
                    current = object;
                    id = *next;
                }
                Err(_) => return (&Object::Null, id),
            },
            _ => return (current, id),
        }
    }
    (&Object::Null, id)
}

/// The resource dictionary `dict`, which sits in `holder`, names with
/// `/Resources`, if any.
pub(crate) fn own_resources<'a>(
    document: &'a Document,
    dict: &'a Dictionary,
    holder: ObjectId,
) -> Option<Resources<'a>> {
    let (resources, holder) = resolve_held(document, dict.get(b"Resources").ok()?, holder);
    Some(Resources {
        dict: resources.as_dict().ok()?,
        holder,
    })
}

/// One category (`/XObject`, `/Font`, ...) of a resource dictionary.
pub(crate) fn resource_category<'a>(
    document: &'a Document,
    resources: Resources<'a>,
    category: &[u8],
) -> Option<Resources<'a>> {
    let (entries, holder) = resolve_held(
        document,
        resources.dict.get(category).ok()?,
        resources.holder,
    );
    Some(Resources {
        dict: entries.as_dict().ok()?,
        holder,
    })
}

/// The page's `/Resources`, inherited from the page tree when it has none.
pub(crate) fn page_resources(document: &Document, page_id: ObjectId) -> Option<Resources<'_>> {
    let mut node = Some(page_id);
    for _ in 0..64 {
        let id = node?;
        let dict = document.get_dictionary(id).ok()?;
        if let Some(resources) = own_resources(document, dict, id) {
            return Some(resources);
        }
        node = dict.get(b"Parent").and_then(Object::as_reference).ok();
    }
    None
}

/// The content stream ids of a page's `/Contents`.
pub(crate) fn page_content_streams(document: &Document, page: &Dictionary) -> Vec<ObjectId> {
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

/// A content stream to scan for the resource names it uses, with the
/// resources it draws with.
struct Scan<'a> {
    stream: ObjectId,
    resources: Option<Resources<'a>>,
}

/// What a resource draws when it is used: a form's or tiling pattern's own
/// content, a Type 3 font's glyphs and a soft mask's group, each with the
/// resources it draws with (its own, else `inherited`); and the shading of a
/// shading pattern. `id` is the resource, or the object it sits in.
fn drawn_parts<'a>(
    document: &'a Document,
    object: &'a Object,
    id: ObjectId,
    inherited: Option<Resources<'a>>,
) -> (Vec<Scan<'a>>, Option<ObjectId>) {
    let mut scans = Vec::new();
    let mut shading = None;
    match object {
        Object::Stream(stream) => {
            let dict = &stream.dict;
            if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Form".as_slice())
                || dict.get(b"PatternType").and_then(Object::as_i64).ok() == Some(1)
            {
                scans.push(Scan {
                    stream: id,
                    resources: own_resources(document, dict, id).or(inherited),
                });
            }
        }
        Object::Dictionary(dict) => {
            if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Type3".as_slice())
                && let Some(procedures) = dict
                    .get(b"CharProcs")
                    .ok()
                    .and_then(|procedures| resolve(document, procedures).as_dict().ok())
            {
                let resources = own_resources(document, dict, id).or(inherited);
                for (_, procedure) in procedures.iter() {
                    if let Ok(procedure) = procedure.as_reference() {
                        scans.push(Scan {
                            stream: procedure,
                            resources,
                        });
                    }
                }
            }
            if let Ok(mask) = dict.get(b"SMask")
                && let Ok(mask) = resolve(document, mask).as_dict()
                && let Ok(group) = mask.get(b"G").and_then(Object::as_reference)
                && let Ok(Object::Stream(form)) = document.get_object(group)
            {
                scans.push(Scan {
                    stream: group,
                    resources: own_resources(document, &form.dict, group).or(inherited),
                });
            }
            if dict.get(b"PatternType").and_then(Object::as_i64).ok() == Some(2) {
                shading = dict.get(b"Shading").and_then(Object::as_reference).ok();
            }
        }
        _ => {}
    }
    (scans, shading)
}

/// Whether a resource dictionary of the page content lists something that no
/// page, form, tiling pattern, Type 3 glyph, soft mask or annotation appearance
/// uses.
fn has_unused_resources(document: &Document) -> Result<bool> {
    /// A direct entry: the object it sits in, its category and its name.
    type Entry<'a> = (ObjectId, &'a [u8], &'a [u8]);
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
                            resources: own_resources(document, &form.dict, id),
                        });
                    }
                }
            }
        }
    }

    // Follow every name a scanned stream uses into the resources it draws
    // with. A stream that cannot be decoded counts as using every name.
    let mut listed: HashSet<ObjectId> = HashSet::new();
    let mut listed_direct: HashSet<Entry<'_>> = HashSet::new();
    let mut used_direct: HashSet<Entry<'_>> = HashSet::new();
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
        let names = match decode_bounded(document, content, Leftovers::Skip) {
            Ok(data) => {
                budget = budget.checked_sub(data.len()).ok_or_else(too_much)?;
                Some(scan_names(&data)).filter(|names| names.len() <= MAX_NAMES)
            }
            Err(_) => None,
        };
        let Some(resources) = resources else {
            continue;
        };
        for category in RESOURCE_CATEGORIES {
            let Some(entries) = resource_category(document, resources, category) else {
                continue;
            };
            for (name, value) in entries.dict.iter() {
                // A default colour space applies to device colours unnamed.
                let used = names.as_ref().is_none_or(|names| names.has(category, name))
                    || (category == b"ColorSpace"
                        && DEFAULT_COLOR_SPACES.contains(&name.as_slice()));
                let (object, id) = resolve_held(document, value, entries.holder);
                if value.as_reference().is_ok() {
                    listed.insert(id);
                    if !used {
                        continue;
                    }
                    drawn.insert(id);
                } else {
                    let entry = (entries.holder, category, name.as_slice());
                    listed_direct.insert(entry);
                    if !used {
                        continue;
                    }
                    used_direct.insert(entry);
                }
                let (scans, shading) = drawn_parts(document, object, id, Some(resources));
                for scan in scans {
                    drawn.insert(scan.stream);
                    queue.push(scan);
                }
                drawn.extend(shading);
            }
        }
    }

    Ok(!listed.is_subset(&drawn) || !listed_direct.is_subset(&used_direct))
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
                for key in [
                    b"Contents".as_slice(),
                    b"Resources",
                    b"Group",
                    b"OutputIntents",
                ] {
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
        if let Some(form) = document.catalog().ok().and_then(|catalog| {
            resolve(document, catalog.get(b"AcroForm").ok()?)
                .as_dict()
                .ok()
        }) && let Ok(resources) = form.get(b"DR")
        {
            roots.push(resources.clone());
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
        // Layers and property lists are no page content: they hold names and
        // texts.
        if matches!(key.as_slice(), b"Parent" | b"P" | b"Properties" | b"OC") {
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

struct Search<'a> {
    /// Where references in a stream's /Filter and /DecodeParms lead.
    document: &'a Document,
    matcher: &'a Matcher,
    stream_budget: usize,
}

impl Place {
    fn describe(self, key: &[u8]) -> String {
        let place = match self {
            Place::Trailer => "the trailer".to_string(),
            Place::Object(id) => format!("object {} {}", id.0, id.1),
        };
        if key.is_empty() {
            place
        } else {
            format!("{place}, /{}", String::from_utf8_lossy(key))
        }
    }
}

impl Search<'_> {
    fn hit(place: Place, key: &[u8]) -> PdfCoreError {
        PdfCoreError::Unsupported(format!(
            "redaction output verification found redacted text outside the page content ({}); redact or remove that content too",
            place.describe(key)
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
                if self.matcher.found_in(bytes)? {
                    return Err(Self::hit(place, key));
                }
            }
            // Names are structural, except a named-destination reference
            // left in a link or GoTo action.
            Object::Name(bytes) if matches!(key, b"Dest" | b"D") => {
                if self.matcher.found_in(bytes)? {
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

    /// Searches the property lists that the resources in `object` hold.
    fn property_lists(&mut self, object: &Object, place: Place, depth: usize) -> Result<()> {
        if depth > MAX_NESTING {
            return Err(too_deep());
        }
        let dict = match object {
            Object::Array(items) => {
                for item in items {
                    self.property_lists(item, place, depth + 1)?;
                }
                return Ok(());
            }
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => &stream.dict,
            _ => return Ok(()),
        };
        for (key, value) in dict.iter() {
            if key == b"Properties" {
                self.object(value, place, key, false, depth + 1)?;
            } else {
                self.property_lists(value, place, depth + 1)?;
            }
        }
        Ok(())
    }

    fn stream_data(&mut self, stream: &Stream, place: Place, key: &[u8]) -> Result<()> {
        // Image samples are pixels, not text, and would match by chance.
        if stream.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image".as_slice()) {
            return Ok(());
        }
        // So is what a JPEG, JPEG 2000, JBIG2 or CCITT fax codec decodes: it
        // carries no text a reader decodes, wherever the stream sits.
        if ends_in_image_codec(self.document, stream) {
            return Ok(());
        }
        let data = match decode_bounded(self.document, stream, Leftovers::Refuse) {
            Ok(data) => data,
            Err(DecodeError::Limit) => {
                return Err(PdfCoreError::Unsupported(
                    "redaction output verification could not decode a stream within the size limit"
                        .to_string(),
                ));
            }
            // Bytes the re-check cannot decode could still hold a copy that a
            // reader decodes or anyone reads as stored, so it fails closed. So
            // do stored bytes a filter leaves over (after its end marker, or
            // what ASCIIHex would skip): only white space may be left.
            Err(DecodeError::Unsupported(_)) => {
                return Err(PdfCoreError::Unsupported(format!(
                    "redaction output verification could not decode a stream outside the page content ({}), so it cannot check that stream",
                    place.describe(key)
                )));
            }
        };
        // The stored bytes are searched too: a filter can decode to other
        // bytes while its stored characters spell the text.
        let stored = stream.content.as_slice();
        let searched: &[&[u8]] = if data == stored {
            &[stored]
        } else {
            &[&data, stored]
        };
        for bytes in searched {
            self.stream_budget = self.stream_budget.checked_sub(bytes.len()).ok_or_else(|| {
                PdfCoreError::Unsupported(
                    "redaction output has too much stream data outside the page content to re-check"
                        .to_string(),
                )
            })?;
            if self.matcher.found_in(bytes)? {
                return Err(Self::hit(place, key));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unused_resources_and_file_identifiers_are_found() {
        let load = || {
            let pdf = crate::testkit::sample_pdf(&["One page"]);
            Document::load_mem(&pdf).expect("load the page")
        };
        let mut document = load();
        verify_nothing_unused(&document).expect("the page uses its font");
        document
            .trailer
            .set("ID", vec![Object::string_literal("x")]);
        assert!(verify_nothing_unused(&document).is_err());

        for direct in [true, false] {
            let mut document = load();
            let font = Object::Dictionary(lopdf::dictionary! { "Type" => "Font" });
            let font = if direct {
                font
            } else {
                Object::Reference(document.add_object(font))
            };
            let page = document.get_pages()[&1];
            let resources = document
                .get_dictionary_mut(page)
                .and_then(|page| page.get_mut(b"Resources"))
                .and_then(Object::as_dict_mut)
                .expect("resources");
            let fonts = resources.get_mut(b"Font").and_then(Object::as_dict_mut);
            fonts.expect("fonts").set("F2", font);
            assert!(verify_nothing_unused(&document).is_err());
        }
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
