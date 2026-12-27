//! Builds a redacted document anew from its pages, and numbers it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use lopdf::{Dictionary, Document, Object, ObjectId, dictionary};

use crate::error::{PdfCoreError, Result};
use crate::prune::Source;
use crate::redact_document::{MAX_NESTING, catalog_error, too_deep};

/// Entries of a page that say when or from what it was made.
const LEFT_OUT: [&[u8]; 3] = [b"LastModified", b"ID", b"TemplateInstantiated"];

/// A new document with what the pages of `document` show, and what their
/// links, fields and layers need. Objects keep their number.
pub(crate) fn rebuild(document: &mut Document) -> Result<Document> {
    crate::assembly::materialize_inherited_attributes(document)?;
    let pages: Vec<ObjectId> = document.get_pages().into_values().collect();
    for page in pages {
        if let Ok(page) = document.get_dictionary_mut(page) {
            for key in LEFT_OUT {
                page.remove(key);
            }
        }
    }
    let source = Source::new(document)?;
    let all: Vec<usize> = (0..source.page_count()).collect();
    source.rebuild(&all, "redact")
}

/// Numbers all objects from one: the catalog, the page tree, then page after
/// page what each of them needs, then the rest. What nothing leads to is left
/// out, and so are references that lead nowhere.
pub(crate) fn renumber(document: &mut Document) -> Result<()> {
    let root = document
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(catalog_error)?;
    let tree = document
        .catalog()
        .and_then(|catalog| catalog.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(catalog_error)?;
    let pages: Vec<ObjectId> = document.get_pages().into_values().collect();
    for id in pages.iter().chain([&root]) {
        // The order of the entries would depend on which ones were removed.
        if let Ok(dict) = document.get_dictionary_mut(*id) {
            dict.as_hashmap_mut().sort_unstable_keys();
        }
    }
    let mut order = Order {
        document,
        pages: pages.iter().copied().collect(),
        numbers: HashMap::new(),
        pending: VecDeque::new(),
    };
    order.number(root)?;
    order.number(tree)?;
    for page in pages {
        order.number(page)?;
        order.pending.push_back(page);
        order.follow()?;
    }
    order.pending.extend([root, tree]);
    order.follow()?;

    let numbers = order.numbers;
    let mut objects = BTreeMap::new();
    for (old, new) in &numbers {
        if let Some(mut object) = document.objects.remove(old) {
            renumber_in(&mut object, &numbers);
            objects.insert(*new, object);
        }
    }
    document.max_id = u32::try_from(objects.len()).map_err(|_| too_many())?;
    document.objects = objects;
    document.trailer = dictionary! { "Root" => numbers[&root] };
    Ok(())
}

fn too_many() -> PdfCoreError {
    PdfCoreError::ResourceLimit("the redacted document has too many objects".to_string())
}

/// The numbers given so far.
struct Order<'a> {
    document: &'a Document,
    pages: HashSet<ObjectId>,
    numbers: HashMap<ObjectId, ObjectId>,
    /// Numbered objects whose references are still to follow.
    pending: VecDeque<ObjectId>,
}

impl Order<'_> {
    /// Gives `id` the next number if it has none and leads somewhere.
    fn number(&mut self, id: ObjectId) -> Result<bool> {
        let missing = matches!(self.document.objects.get(&id), None | Some(Object::Null));
        if missing || self.numbers.contains_key(&id) {
            return Ok(false);
        }
        let next = u32::try_from(self.numbers.len() + 1).map_err(|_| too_many())?;
        self.numbers.insert(id, (next, 0));
        Ok(true)
    }

    fn follow(&mut self) -> Result<()> {
        while let Some(id) = self.pending.pop_front() {
            let mut next = Vec::new();
            if let Some(object) = self.document.objects.get(&id) {
                references_in(object, &mut next, 0)?;
            }
            for id in next {
                // Pages have their own turn.
                if !self.pages.contains(&id) && self.number(id)? {
                    self.pending.push_back(id);
                }
            }
        }
        Ok(())
    }
}

/// Every reference in `object`, in order.
pub(crate) fn references_in(object: &Object, out: &mut Vec<ObjectId>, depth: usize) -> Result<()> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    let dict = match object {
        Object::Reference(id) => {
            out.push(*id);
            return Ok(());
        }
        Object::Array(items) => {
            for item in items {
                references_in(item, out, depth + 1)?;
            }
            return Ok(());
        }
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &stream.dict,
        _ => return Ok(()),
    };
    for (_, value) in dict.iter() {
        references_in(value, out, depth + 1)?;
    }
    Ok(())
}

/// Drops the objects that nothing in the document leads to.
pub(crate) fn drop_unlinked(document: &mut Document) -> Result<()> {
    let mut linked = HashSet::new();
    let mut pending = Vec::new();
    for (_, value) in document.trailer.iter() {
        references_in(value, &mut pending, 0)?;
    }
    while let Some(id) = pending.pop() {
        if linked.insert(id)
            && let Some(object) = document.objects.get(&id)
        {
            references_in(object, &mut pending, 0)?;
        }
    }
    document.objects.retain(|id, _| linked.contains(id));
    Ok(())
}

/// [`references_in`] has checked how deep `object` is.
fn renumber_in(object: &mut Object, numbers: &HashMap<ObjectId, ObjectId>) {
    match object {
        Object::Reference(id) => match numbers.get(id) {
            Some(new) => *id = *new,
            None => *object = Object::Null,
        },
        Object::Array(items) => items.iter_mut().for_each(|item| renumber_in(item, numbers)),
        Object::Dictionary(dict) => renumber_dict(dict, numbers),
        Object::Stream(stream) => renumber_dict(&mut stream.dict, numbers),
        _ => {}
    }
}

fn renumber_dict(dict: &mut Dictionary, numbers: &HashMap<ObjectId, ObjectId>) {
    let leads_nowhere =
        |value: &Object| matches!(value, Object::Reference(id) if !numbers.contains_key(id));
    let lost: Vec<Vec<u8>> = dict
        .iter()
        .filter(|(_, value)| leads_nowhere(value))
        .map(|(key, _)| key.clone())
        .collect();
    for key in lost {
        dict.remove(&key);
    }
    for (_, value) in dict.iter_mut() {
        renumber_in(value, numbers);
    }
}
