//! Takes out what a document holds beside its pages: tags, scripts, form data
//! of its own and pages that the page tree does not list.
//!
//! `redact_document` calls the `remove_*` functions, which say whether there
//! was anything to remove, and checks with [`find_extra`] that nothing is left.

use std::collections::{HashMap, HashSet};

use lopdf::{Dictionary, Document, Object, ObjectId};

use crate::error::{PdfCoreError, Result};
use crate::redact_document::{MAX_NESTING, catalog_error, resolve, too_deep, with_catalog_entry};

/// Entries that tie an object to the structure tree.
pub(crate) const TAG_KEYS: [&[u8]; 2] = [b"StructParent", b"StructParents"];
/// Named pages that are not shown.
const HIDDEN_PAGE_TREES: [&[u8]; 2] = [b"Templates", b"Pages"];

/// Most entries of the annotation lists of all pages. Pages can share a list.
const MAX_ANNOTATIONS: usize = 1_000_000;
/// Most entries looked at to tell a list of triggers from something else.
/// Eleven are defined.
const MAX_TRIGGERS: usize = 64;

/// The kinds of actions there are.
const ACTIONS: [&[u8]; 20] = [
    b"GoTo",
    b"GoToR",
    b"GoToE",
    b"GoToDp",
    b"Launch",
    b"Thread",
    b"URI",
    b"Sound",
    b"Movie",
    b"Hide",
    b"Named",
    b"SubmitForm",
    b"ResetForm",
    b"ImportData",
    b"JavaScript",
    b"SetOCGState",
    b"Rendition",
    b"Trans",
    b"GoTo3DView",
    b"RichMediaExecute",
];

fn name_of<'a>(document: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    resolve(document, dict.get(key).ok()?).as_name().ok()
}

// ---------------------------------------------------------------------------
// Tags
// ---------------------------------------------------------------------------

/// Removes the structure tree. The entries of other objects that lead to it are
/// [`TAG_KEYS`].
pub(crate) fn remove_tags(document: &mut Document) -> Result<bool> {
    let catalog = document.catalog_mut().map_err(catalog_error)?;
    let tree = catalog.remove(b"StructTreeRoot").is_some();
    let mark = catalog.remove(b"MarkInfo").is_some();
    let pages: Vec<ObjectId> = document.get_pages().into_values().collect();
    for page in pages {
        // The order of the structure, which is gone.
        if let Ok(page) = document.get_dictionary_mut(page)
            && page.get(b"Tabs").and_then(Object::as_name).ok() == Some(b"S")
        {
            page.remove(b"Tabs");
        }
    }
    Ok(tree || mark)
}

// ---------------------------------------------------------------------------
// Scripts
// ---------------------------------------------------------------------------

/// Whether `dict` is an action that runs a script.
fn is_script(document: &Document, dict: &Dictionary) -> bool {
    match name_of(document, dict, b"S") {
        Some(b"JavaScript") => true,
        Some(_) => dict.has(b"JS"),
        None => false,
    }
}

/// Whether `object` lists actions by what triggers them, as `/AA` does. A
/// resource that happens to have the same name does not.
fn has_triggers(document: &Document, object: &Object) -> bool {
    let Ok(entries) = resolve(document, object).as_dict() else {
        return false;
    };
    entries.iter().take(MAX_TRIGGERS).any(|(_, action)| {
        resolve(document, action).as_dict().is_ok_and(|action| {
            name_of(document, action, b"S").is_some_and(|kind| ACTIONS.contains(&kind))
        })
    })
}

/// Whether `object`, an action or a list of actions, runs a script or leads to
/// one inside itself. The other objects it leads to are added to `next`.
fn leads_to_script(
    document: &Document,
    object: &Object,
    next: &mut Vec<ObjectId>,
    depth: usize,
) -> Result<bool> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    let mut follow = |object: &Object| match object {
        Object::Reference(id) => {
            next.push(*id);
            Ok(false)
        }
        _ => leads_to_script(document, object, next, depth + 1),
    };
    match object {
        Object::Dictionary(dict) => {
            Ok(is_script(document, dict)
                || dict.get(b"Next").ok().map_or(Ok(false), &mut follow)?)
        }
        Object::Array(items) => {
            for item in items {
                if follow(item)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// Every object that is an action, or a list of actions, whose chain runs a
/// script somewhere.
fn script_objects(document: &Document) -> Result<HashSet<ObjectId>> {
    let mut before: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    let mut found = HashSet::new();
    let mut pending = Vec::new();
    for (id, object) in &document.objects {
        let mut next = Vec::new();
        if leads_to_script(document, object, &mut next, 0)? {
            found.insert(*id);
            pending.push(*id);
        } else {
            for next in next {
                before.entry(next).or_default().push(*id);
            }
        }
    }
    while let Some(id) = pending.pop() {
        for before in before.remove(&id).unwrap_or_default() {
            if found.insert(before) {
                pending.push(before);
            }
        }
    }
    Ok(found)
}

/// Removes every script, with the whole chain of actions it is part of, and
/// every list of actions that run by themselves.
pub(crate) fn remove_scripts(document: &mut Document) -> Result<bool> {
    let named = with_catalog_entry(document, b"Names", |names| {
        names.remove(b"JavaScript").is_some()
    });
    // The order in which scripts compute the fields.
    with_catalog_entry(document, b"AcroForm", |form| form.remove(b"CO"));
    let scripts = script_objects(document)?;
    let others = cut_values(document, |document, key, value| {
        if key == b"AA" && has_triggers(document, value) {
            return Ok(true);
        }
        match value {
            Object::Reference(id) => Ok(scripts.contains(id)),
            Object::Dictionary(_) => {
                let mut next = Vec::new();
                Ok(leads_to_script(document, value, &mut next, 0)?
                    || next.iter().any(|id| scripts.contains(id)))
            }
            _ => Ok(false),
        }
    })?;
    for id in &scripts {
        document.objects.remove(id);
    }
    Ok(named == Some(true) || others)
}

// ---------------------------------------------------------------------------
// Form data
// ---------------------------------------------------------------------------

/// Removes the second copy of a form and its values that XFA keeps. The fields
/// themselves stay.
pub(crate) fn remove_form_data(document: &mut Document) -> Result<bool> {
    document
        .catalog_mut()
        .map_err(catalog_error)?
        .remove(b"NeedsRendering");
    let removed = with_catalog_entry(document, b"AcroForm", |form| form.remove(b"XFA").is_some());
    Ok(removed == Some(true))
}

// ---------------------------------------------------------------------------
// Pages outside the page tree
// ---------------------------------------------------------------------------

fn is_page(object: &Object) -> bool {
    object
        .as_dict()
        .is_ok_and(|dict| dict.has_type(b"Page") || dict.has_type(b"Template"))
}

/// Refuses a page tree in which the pages that lopdf finds are not all there
/// is: what it leaves out would get lost when the file is built again. Refuses
/// also pages that list more annotations than can be gone through.
pub(crate) fn refuse_unclear_page_tree(document: &Document) -> Result<()> {
    let unclear = || {
        PdfCoreError::Unsupported("the page tree lists something that is not a page".to_string())
    };
    let root = document
        .catalog()
        .and_then(|catalog| catalog.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(catalog_error)?;
    let mut pages = 0usize;
    let mut left = document.objects.len();
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        let Ok(node) = document.get_dictionary(id) else {
            continue;
        };
        let Ok(kids) = node.get(b"Kids") else {
            continue;
        };
        for kid in resolve(document, kids).as_array().into_iter().flatten() {
            left = left.checked_sub(1).ok_or_else(unclear)?;
            match resolve(document, kid) {
                Object::Null => {}
                Object::Dictionary(dict) => {
                    let id = kid.as_reference().map_err(|_| unclear())?;
                    if dict.has_type(b"Pages") {
                        pending.push(id);
                    } else if dict.has_type(b"Page") {
                        pages += 1;
                    } else {
                        return Err(unclear());
                    }
                }
                _ => return Err(unclear()),
            }
        }
    }
    let shown = document.get_pages();
    if pages != shown.len() {
        return Err(unclear());
    }
    let mut annotations = 0usize;
    for page in shown.values() {
        let page = document.get_dictionary(*page).map_err(catalog_error)?;
        if let Ok(annots) = page.get(b"Annots") {
            annotations += resolve(document, annots).as_array().map_or(0, Vec::len);
        }
        if annotations > MAX_ANNOTATIONS {
            return Err(PdfCoreError::ResourceLimit(
                "the pages list too many annotations to redact the file".to_string(),
            ));
        }
    }
    Ok(())
}

/// Removes the pages that the page tree does not list, with their annotations,
/// and everything that leads to them.
pub(crate) fn remove_hidden_pages(document: &mut Document) -> Result<bool> {
    let trees = with_catalog_entry(document, b"Names", |names| {
        HIDDEN_PAGE_TREES.map(|key| names.remove(key).is_some())
    });
    let annotations = |id: &ObjectId| -> Vec<ObjectId> {
        let page = document.get_dictionary(*id).ok();
        page.and_then(|page| page.get(b"Annots").ok())
            .and_then(|annots| resolve(document, annots).as_array().ok())
            .into_iter()
            .flatten()
            .filter_map(|annot| annot.as_reference().ok())
            .collect()
    };
    let shown: HashSet<ObjectId> = document.get_pages().into_values().collect();
    let shown_annotations: HashSet<ObjectId> = shown.iter().flat_map(annotations).collect();
    let mut hidden: HashSet<ObjectId> = document
        .objects
        .iter()
        .filter(|(id, object)| is_page(object) && !shown.contains(id))
        .map(|(id, _)| *id)
        .collect();
    let on_hidden: Vec<ObjectId> = hidden.iter().flat_map(annotations).collect();
    hidden.extend(
        on_hidden
            .into_iter()
            .filter(|id| !shown.contains(id) && !shown_annotations.contains(id)),
    );
    if !hidden.is_empty() {
        cut_values(document, |_, _, value| {
            Ok(value.as_reference().is_ok_and(|id| hidden.contains(&id)))
        })?;
        for id in &hidden {
            document.objects.remove(id);
        }
    }
    Ok(!hidden.is_empty() || trees.is_some_and(|trees| trees.contains(&true)))
}

// ---------------------------------------------------------------------------
// Cutting and checking
// ---------------------------------------------------------------------------

/// Removes every dictionary entry and array item, anywhere in the document,
/// that `goes` names by its key and value. Items of an array have no key.
fn cut_values(
    document: &mut Document,
    goes: impl Fn(&Document, &[u8], &Object) -> Result<bool>,
) -> Result<bool> {
    let ids: Vec<ObjectId> = document.objects.keys().copied().collect();
    let mut any = false;
    for id in ids {
        let without = match &document.objects[&id] {
            Object::Stream(stream) => {
                without_values(document, &stream.dict, &goes, 0)?.map(Object::Dictionary)
            }
            object => without_values_in(document, object, &goes, 0)?,
        };
        let Some(without) = without else {
            continue;
        };
        any = true;
        match (document.objects.get_mut(&id), without) {
            (Some(Object::Stream(stream)), Object::Dictionary(dict)) => stream.dict = dict,
            (Some(object), without) => *object = without,
            (None, _) => {}
        }
    }
    Ok(any)
}

/// A copy of `dict` without the values that go, or `None` if none does.
fn without_values(
    document: &Document,
    dict: &Dictionary,
    goes: &impl Fn(&Document, &[u8], &Object) -> Result<bool>,
    depth: usize,
) -> Result<Option<Dictionary>> {
    let mut copy: Option<Dictionary> = None;
    for (key, value) in dict.iter() {
        if goes(document, key, value)? {
            copy.get_or_insert_with(|| dict.clone()).remove(key);
        } else if let Some(value) = without_values_in(document, value, goes, depth + 1)? {
            copy.get_or_insert_with(|| dict.clone())
                .set(key.clone(), value);
        }
    }
    Ok(copy)
}

fn without_values_in(
    document: &Document,
    object: &Object,
    goes: &impl Fn(&Document, &[u8], &Object) -> Result<bool>,
    depth: usize,
) -> Result<Option<Object>> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    match object {
        Object::Dictionary(dict) => {
            Ok(without_values(document, dict, goes, depth)?.map(Object::Dictionary))
        }
        Object::Array(items) => {
            let mut copy = Vec::with_capacity(items.len());
            let mut changed = false;
            for item in items {
                if goes(document, b"", item)? {
                    changed = true;
                } else if let Some(item) = without_values_in(document, item, goes, depth + 1)? {
                    changed = true;
                    copy.push(item);
                } else {
                    copy.push(item.clone());
                }
            }
            Ok(changed.then_some(Object::Array(copy)))
        }
        _ => Ok(None),
    }
}

/// Names something in `document` that this module should have removed.
pub(crate) fn find_extra(document: &Document) -> Result<Option<&'static str>> {
    let catalog = document.catalog().map_err(catalog_error)?;
    let entry = |key: &[u8]| {
        let entry = catalog.get(key).ok()?;
        resolve(document, entry).as_dict().ok()
    };
    if catalog.has(b"StructTreeRoot") || catalog.has(b"MarkInfo") {
        return Ok(Some("a structure tree (/StructTreeRoot)"));
    }
    if entry(b"AcroForm").is_some_and(|form| form.has(b"XFA")) {
        return Ok(Some("form data (/XFA)"));
    }
    if let Some(names) = entry(b"Names") {
        if names.has(b"JavaScript") {
            return Ok(Some("scripts (/Names /JavaScript)"));
        }
        if HIDDEN_PAGE_TREES.iter().any(|key| names.has(key)) {
            return Ok(Some("hidden pages (/Names /Templates)"));
        }
    }
    let shown: HashSet<ObjectId> = document.get_pages().into_values().collect();
    for (id, object) in &document.objects {
        if is_page(object) && !shown.contains(id) {
            return Ok(Some("a page outside the page tree"));
        }
        let found = match object {
            Object::Stream(stream) => find_in_dict(document, &stream.dict, 0)?,
            object => find_in(document, object, 0)?,
        };
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

fn find_in(document: &Document, object: &Object, depth: usize) -> Result<Option<&'static str>> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    match object {
        Object::Dictionary(dict) => find_in_dict(document, dict, depth),
        Object::Array(items) => {
            for item in items {
                if let Some(found) = find_in(document, item, depth + 1)? {
                    return Ok(Some(found));
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn find_in_dict(
    document: &Document,
    dict: &Dictionary,
    depth: usize,
) -> Result<Option<&'static str>> {
    if TAG_KEYS.iter().any(|key| dict.has(key)) {
        return Ok(Some("a link to the structure tree (/StructParent)"));
    }
    if is_script(document, dict)
        || dict
            .get(b"AA")
            .is_ok_and(|triggers| has_triggers(document, triggers))
    {
        return Ok(Some("a script"));
    }
    for (_, value) in dict.iter() {
        if let Some(found) = find_in(document, value, depth + 1)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}
