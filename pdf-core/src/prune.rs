//! Zone 1 — rebuilds a PDF from a subset of its pages (extract, delete,
//! split). Pure lopdf.
//!
//! The output is a NEW document holding only what the kept pages reach: a new
//! catalog and page tree, outlines and named destinations filtered to the
//! kept pages, page labels renumbered per output page, and form fields whose
//! widgets sit on kept pages. Links, outline items, destinations and actions
//! that point at a dropped page are removed. Resource dictionaries are cut
//! down to the names each content stream actually uses, so a resource
//! dictionary shared with dropped pages cannot carry their forms, images or
//! text into the output. The structure tree, document scripts, attachments
//! and article threads are not carried over.
//!
//! Content streams are decoded with fixed budgets to find the resource names
//! they use; filters that cannot be decoded within the budget are refused.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::rc::Rc;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::error::{PdfCoreError, Result};

const MAX_DEPTH: usize = 64;
const MAX_TREE_NODES: usize = 1_000_000;
const MAX_OUTLINE_ITEMS: usize = 50_000;
const MAX_DESTINATIONS: usize = 50_000;
const MAX_PAGE_LABELS: usize = 10_000;
const MAX_FIELDS: usize = 100_000;
const MAX_ACTIONS: usize = 1_000;
/// Decoded size of one content stream scanned for resource names.
const MAX_STREAM_DECODED_BYTES: usize = 128 * 1024 * 1024;
/// Decoded bytes scanned for one source document, across all its outputs.
const MAX_TOTAL_DECODED_BYTES: usize = 1024 * 1024 * 1024;

const RESOURCE_CATEGORIES: [&[u8]; 7] = [
    b"XObject",
    b"Font",
    b"ExtGState",
    b"Pattern",
    b"Shading",
    b"ColorSpace",
    b"Properties",
];

/// Catalog entries carried into the rebuilt catalog unchanged.
const KEPT_CATALOG_KEYS: [&[u8]; 9] = [
    b"Version",
    b"Extensions",
    b"PageLayout",
    b"PageMode",
    b"ViewerPreferences",
    b"OCProperties",
    b"Lang",
    b"URI",
    b"Metadata",
];

fn limit(what: &str) -> PdfCoreError {
    PdfCoreError::ResourceLimit(format!("{what} exceeds the page-tool limit"))
}

/// A destination resolved against the source page list.
#[derive(Clone)]
struct Target {
    page: usize,
    rest: Vec<Object>,
}

struct OutlineItem {
    title: Object,
    color: Option<Object>,
    flags: Option<Object>,
    open: bool,
    target: Option<Target>,
    children: Vec<OutlineItem>,
}

struct NewItem {
    title: Object,
    color: Option<Object>,
    flags: Option<Object>,
    open: bool,
    dest: Option<Object>,
    children: Vec<NewItem>,
}

#[derive(Clone, PartialEq)]
struct Label {
    style: Option<Object>,
    prefix: Option<Object>,
    number: i64,
}

/// Everything about the source document that every output shares.
pub(crate) struct Source<'a> {
    doc: &'a Document,
    pages: Vec<ObjectId>,
    page_index: HashMap<ObjectId, usize>,
    /// Ids the rebuilt output must never contain: page-tree nodes, the old
    /// catalog, outline items and the structure tree root.
    rebuilt: HashSet<ObjectId>,
    named: BTreeMap<Vec<u8>, Target>,
    outline: Vec<OutlineItem>,
    labels: Option<Vec<Label>>,
    page_annots: Vec<Vec<Object>>,
    annot_pages: HashMap<ObjectId, Vec<usize>>,
    content_streams: Vec<Vec<ObjectId>>,
    acroform: Option<Dictionary>,
    field_roots: Vec<ObjectId>,
    field_kids: HashMap<ObjectId, Vec<ObjectId>>,
    names_cache: RefCell<HashMap<ObjectId, Rc<BTreeSet<Vec<u8>>>>>,
    decoded_total: Cell<usize>,
}

impl<'a> Source<'a> {
    /// Indexes `doc`, whose pages must already carry their inherited
    /// attributes (Resources, MediaBox, CropBox, Rotate).
    pub(crate) fn new(doc: &'a Document) -> Result<Self> {
        let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
        let page_index: HashMap<ObjectId, usize> = pages
            .iter()
            .enumerate()
            .rev()
            .map(|(index, id)| (*id, index))
            .collect();
        let catalog_id = doc.trailer.get(b"Root").and_then(Object::as_reference)?;
        let catalog = doc.get_dictionary(catalog_id)?;

        let mut rebuilt = HashSet::new();
        rebuilt.insert(catalog_id);
        if let Ok(root) = catalog.get(b"Pages").and_then(Object::as_reference) {
            collect_tree_nodes(doc, root, &page_index, &mut rebuilt)?;
        }
        if let Ok(id) = catalog
            .get(b"StructTreeRoot")
            .and_then(Object::as_reference)
        {
            rebuilt.insert(id);
        }

        let mut page_annots = Vec::with_capacity(pages.len());
        let mut annot_pages: HashMap<ObjectId, Vec<usize>> = HashMap::new();
        let mut content_streams = Vec::with_capacity(pages.len());
        for (index, page_id) in pages.iter().enumerate() {
            let page = doc.get_dictionary(*page_id)?;
            let annots = page
                .get(b"Annots")
                .ok()
                .and_then(|annots| resolve(doc, annots).as_array().ok().cloned())
                .unwrap_or_default();
            for annot in &annots {
                if let Object::Reference(id) = annot {
                    annot_pages.entry(*id).or_default().push(index);
                }
            }
            page_annots.push(annots);
            content_streams.push(page_content_ids(doc, page));
        }

        let mut source = Source {
            doc,
            pages,
            page_index,
            rebuilt,
            named: BTreeMap::new(),
            outline: Vec::new(),
            labels: None,
            page_annots,
            annot_pages,
            content_streams,
            acroform: None,
            field_roots: Vec::new(),
            field_kids: HashMap::new(),
            names_cache: RefCell::new(HashMap::new()),
            decoded_total: Cell::new(0),
        };
        source.index_named_destinations(catalog)?;
        source.index_outline(catalog)?;
        source.index_page_labels(catalog)?;
        source.index_fields(catalog)?;
        Ok(source)
    }

    pub(crate) fn page_count(&self) -> usize {
        self.pages.len()
    }

    fn explicit_target(&self, items: &[Object]) -> Option<Target> {
        let page = match items.first()? {
            Object::Reference(id) => *self.page_index.get(id)?,
            Object::Integer(number) => {
                let number = usize::try_from(*number).ok()?;
                (number < self.pages.len()).then_some(number)?
            }
            _ => return None,
        };
        Some(Target {
            page,
            rest: items[1..].to_vec(),
        })
    }

    fn resolve_dest(&self, dest: &Object, depth: usize) -> Option<Target> {
        if depth > MAX_DEPTH {
            return None;
        }
        match resolve(self.doc, dest) {
            Object::Array(items) => self.explicit_target(items),
            Object::Dictionary(dict) => self.resolve_dest(dict.get(b"D").ok()?, depth + 1),
            Object::String(name, _) | Object::Name(name) => self.named.get(name).cloned(),
            _ => None,
        }
    }

    fn index_named_destinations(&mut self, catalog: &Dictionary) -> Result<()> {
        let doc = self.doc;
        let mut entries: Vec<(Vec<u8>, Object)> = Vec::new();
        if let Ok(dests) = catalog.get(b"Dests")
            && let Ok(dests) = resolve(doc, dests).as_dict()
        {
            for (name, value) in dests.iter() {
                entries.push((name.clone(), value.clone()));
            }
        }
        if let Ok(names) = catalog.get(b"Names")
            && let Ok(names) = resolve(doc, names).as_dict()
            && let Ok(tree) = names.get(b"Dests")
        {
            let mut visited = HashSet::new();
            collect_name_tree(doc, tree, 0, &mut visited, &mut entries)?;
        }
        if entries.len() > MAX_DESTINATIONS {
            return Err(limit("named destination count"));
        }
        for (name, value) in entries {
            let target = match resolve(self.doc, &value) {
                Object::Array(items) => self.explicit_target(items),
                Object::Dictionary(dict) => dict
                    .get(b"D")
                    .ok()
                    .and_then(|d| resolve(self.doc, d).as_array().ok())
                    .and_then(|items| self.explicit_target(items)),
                _ => None,
            };
            if let Some(target) = target {
                self.named.entry(name).or_insert(target);
            }
        }
        Ok(())
    }

    fn index_outline(&mut self, catalog: &Dictionary) -> Result<()> {
        let doc = self.doc;
        let Ok(root_id) = catalog.get(b"Outlines").and_then(Object::as_reference) else {
            return Ok(());
        };
        self.rebuilt.insert(root_id);
        let Ok(root) = doc.get_dictionary(root_id) else {
            return Ok(());
        };
        let mut visited = HashSet::new();
        visited.insert(root_id);
        let mut count = 0;
        self.outline = self.outline_level(root, 0, &mut visited, &mut count)?;
        Ok(())
    }

    fn outline_level(
        &mut self,
        parent: &Dictionary,
        depth: usize,
        visited: &mut HashSet<ObjectId>,
        count: &mut usize,
    ) -> Result<Vec<OutlineItem>> {
        if depth > MAX_DEPTH {
            return Err(limit("outline depth"));
        }
        let doc = self.doc;
        let mut items = Vec::new();
        let mut next = parent.get(b"First").and_then(Object::as_reference).ok();
        while let Some(id) = next {
            if !visited.insert(id) {
                break;
            }
            *count += 1;
            if *count > MAX_OUTLINE_ITEMS {
                return Err(limit("outline item count"));
            }
            self.rebuilt.insert(id);
            let Ok(item) = doc.get_dictionary(id) else {
                break;
            };
            let target = match item.get(b"Dest") {
                Ok(dest) => self.resolve_dest(dest, 0),
                Err(_) => item
                    .get(b"A")
                    .ok()
                    .map(|action| resolve(doc, action))
                    .and_then(|action| action.as_dict().ok())
                    .filter(|action| action_type(action) == Some(b"GoTo".as_slice()))
                    .and_then(|action| action.get(b"D").ok())
                    .and_then(|dest| self.resolve_dest(dest, 0)),
            };
            let children = self.outline_level(item, depth + 1, visited, count)?;
            items.push(OutlineItem {
                title: item
                    .get(b"Title")
                    .map(|title| resolve(doc, title).clone())
                    .unwrap_or_else(|_| Object::string_literal("")),
                color: item.get(b"C").ok().map(|c| resolve(doc, c).clone()),
                flags: item.get(b"F").ok().map(|f| resolve(doc, f).clone()),
                open: item
                    .get(b"Count")
                    .and_then(Object::as_i64)
                    .map_or(true, |count| count > 0),
                target,
                children,
            });
            next = item.get(b"Next").and_then(Object::as_reference).ok();
        }
        Ok(items)
    }

    fn index_page_labels(&mut self, catalog: &Dictionary) -> Result<()> {
        let Ok(tree) = catalog.get(b"PageLabels") else {
            return Ok(());
        };
        let mut entries: Vec<(i64, Object)> = Vec::new();
        let mut visited = HashSet::new();
        collect_number_tree(self.doc, tree, 0, &mut visited, &mut entries)?;
        if entries.len() > MAX_PAGE_LABELS {
            return Err(limit("page label count"));
        }
        entries.sort_by_key(|(start, _)| *start);
        let mut labels = Vec::with_capacity(self.pages.len());
        for index in 0..self.pages.len() as i64 {
            let position = entries.partition_point(|(start, _)| *start <= index);
            let label = position
                .checked_sub(1)
                .map(|at| &entries[at])
                .and_then(|(start, dict)| {
                    let dict = resolve(self.doc, dict).as_dict().ok()?;
                    let first = dict.get(b"St").and_then(Object::as_i64).unwrap_or(1);
                    Some(Label {
                        style: dict.get(b"S").ok().map(|s| resolve(self.doc, s).clone()),
                        prefix: dict.get(b"P").ok().map(|p| resolve(self.doc, p).clone()),
                        number: first.saturating_add(index - start),
                    })
                })
                .unwrap_or(Label {
                    style: Some(Object::Name(b"D".to_vec())),
                    prefix: None,
                    number: index + 1,
                });
            labels.push(label);
        }
        self.labels = Some(labels);
        Ok(())
    }

    fn index_fields(&mut self, catalog: &Dictionary) -> Result<()> {
        let doc = self.doc;
        let Ok(form) = catalog.get(b"AcroForm") else {
            return Ok(());
        };
        let Ok(form) = resolve(doc, form).as_dict() else {
            return Ok(());
        };
        self.acroform = Some(form.clone());
        let roots: Vec<ObjectId> = form
            .get(b"Fields")
            .ok()
            .and_then(|fields| resolve(doc, fields).as_array().ok())
            .map(|fields| {
                fields
                    .iter()
                    .filter_map(|f| f.as_reference().ok())
                    .collect()
            })
            .unwrap_or_default();
        let mut visited = HashSet::new();
        let mut stack: Vec<(ObjectId, usize)> = roots.iter().map(|id| (*id, 0)).collect();
        while let Some((id, depth)) = stack.pop() {
            if depth > MAX_DEPTH {
                return Err(limit("form field depth"));
            }
            if !visited.insert(id) {
                continue;
            }
            if visited.len() > MAX_FIELDS {
                return Err(limit("form field count"));
            }
            let kids: Vec<ObjectId> = doc
                .get_dictionary(id)
                .ok()
                .and_then(|field| field.get(b"Kids").ok())
                .and_then(|kids| resolve(doc, kids).as_array().ok())
                .map(|kids| kids.iter().filter_map(|k| k.as_reference().ok()).collect())
                .unwrap_or_default();
            for kid in &kids {
                stack.push((*kid, depth + 1));
            }
            self.field_kids.insert(id, kids);
        }
        self.field_roots = roots;
        Ok(())
    }

    /// Field-tree nodes that keep at least one widget on a kept page.
    fn kept_fields(&self, kept: &BTreeSet<usize>) -> HashSet<ObjectId> {
        fn visit(
            source: &Source<'_>,
            id: ObjectId,
            kept: &BTreeSet<usize>,
            depth: usize,
            done: &mut HashMap<ObjectId, bool>,
        ) -> bool {
            if let Some(result) = done.get(&id) {
                return *result;
            }
            done.insert(id, false);
            let mut result = source
                .annot_pages
                .get(&id)
                .is_some_and(|pages| pages.iter().any(|page| kept.contains(page)));
            if depth < MAX_DEPTH
                && let Some(kids) = source.field_kids.get(&id)
            {
                for kid in kids {
                    result |= visit(source, *kid, kept, depth + 1, done);
                }
            }
            done.insert(id, result);
            result
        }
        let mut done = HashMap::new();
        for root in &self.field_roots {
            visit(self, *root, kept, 0, &mut done);
        }
        done.into_iter()
            .filter_map(|(id, kept)| kept.then_some(id))
            .collect()
    }

    /// True when any GoTo in the action chain leads to a dropped page or to
    /// nowhere.
    fn action_leaves(&self, action: &Object, kept: &BTreeSet<usize>) -> bool {
        let mut stack = vec![(action.clone(), 0usize)];
        let mut seen = 0;
        while let Some((action, depth)) = stack.pop() {
            seen += 1;
            if seen > MAX_ACTIONS || depth > MAX_DEPTH {
                return true;
            }
            let action = resolve(self.doc, &action);
            let Ok(dict) = action.as_dict() else {
                if let Ok(items) = action.as_array() {
                    stack.extend(items.iter().map(|item| (item.clone(), depth + 1)));
                }
                continue;
            };
            if action_type(dict) == Some(b"GoTo".as_slice()) {
                let target = dict.get(b"D").ok().and_then(|d| self.resolve_dest(d, 0));
                if !target.is_some_and(|t| kept.contains(&t.page)) {
                    return true;
                }
            }
            if let Ok(next) = dict.get(b"Next") {
                stack.push((next.clone(), depth + 1));
            }
        }
        false
    }

    fn dest_object(&self, target: &Target) -> Object {
        let mut items = vec![Object::Reference(self.pages[target.page])];
        items.extend(target.rest.iter().cloned());
        Object::Array(items)
    }

    /// Resource names a content stream uses, cached per stream.
    fn stream_names(&self, id: ObjectId) -> Result<Rc<BTreeSet<Vec<u8>>>> {
        if let Some(names) = self.names_cache.borrow().get(&id) {
            return Ok(names.clone());
        }
        let names = match self.doc.get_object(id) {
            Ok(Object::Stream(stream)) => {
                let decoded = self.decode(stream, id)?;
                Rc::new(scan_names(&decoded))
            }
            _ => Rc::new(BTreeSet::new()),
        };
        self.names_cache.borrow_mut().insert(id, names.clone());
        Ok(names)
    }

    fn decode(&self, stream: &Stream, id: ObjectId) -> Result<Vec<u8>> {
        let decoded = decode_bounded(stream).map_err(|error| match error {
            DecodeError::Limit => PdfCoreError::ResourceLimit(format!(
                "content stream {} {} decodes past the {} MiB page-tool limit",
                id.0,
                id.1,
                MAX_STREAM_DECODED_BYTES / (1024 * 1024)
            )),
            DecodeError::Unsupported(filter) => PdfCoreError::Unsupported(format!(
                "content stream {} {} uses {filter}, which page tools cannot read",
                id.0, id.1
            )),
        })?;
        let total = self.decoded_total.get().saturating_add(decoded.len());
        if total > MAX_TOTAL_DECODED_BYTES {
            return Err(limit("decoded content size"));
        }
        self.decoded_total.set(total);
        Ok(decoded)
    }

    /// Names used by `streams`, plus the names used by resource-less forms
    /// and Type 3 fonts they invoke (those borrow the same resources).
    fn content_names(
        &self,
        streams: &[ObjectId],
        resources: Option<&Dictionary>,
    ) -> Result<BTreeSet<Vec<u8>>> {
        let mut names = BTreeSet::new();
        for id in streams {
            names.extend(self.stream_names(*id)?.iter().cloned());
        }
        let Some(resources) = resources else {
            return Ok(names);
        };
        let mut pending: Vec<Vec<u8>> = names.iter().cloned().collect();
        let mut visited = HashSet::new();
        while let Some(name) = pending.pop() {
            for category in [b"XObject".as_slice(), b"Font".as_slice()] {
                let Some(target) = resources
                    .get(category)
                    .ok()
                    .and_then(|c| resolve(self.doc, c).as_dict().ok())
                    .and_then(|c| c.get(&name).ok())
                    .and_then(|t| t.as_reference().ok())
                else {
                    continue;
                };
                if !visited.insert(target) || visited.len() > MAX_TREE_NODES {
                    continue;
                }
                let mut borrowed = Vec::new();
                match self.doc.get_object(target) {
                    Ok(Object::Stream(stream))
                        if is_name(&stream.dict, b"Subtype", b"Form")
                            && stream.dict.get(b"Resources").is_err() =>
                    {
                        borrowed.push(target);
                    }
                    Ok(Object::Dictionary(font))
                        if is_name(font, b"Subtype", b"Type3")
                            && font.get(b"Resources").is_err() =>
                    {
                        borrowed.extend(char_proc_ids(self.doc, font));
                    }
                    _ => {}
                }
                for id in borrowed {
                    for used in self.stream_names(id)?.iter() {
                        if names.insert(used.clone()) {
                            pending.push(used.clone());
                        }
                    }
                }
            }
        }
        Ok(names)
    }

    /// Builds one output document from `selection` (0-based source page
    /// indices in output order; repeats become distinct page objects).
    pub(crate) fn build(&self, selection: &[usize], operation: &str) -> Result<Vec<u8>> {
        let kept: BTreeSet<usize> = selection.iter().copied().collect();
        let mut forbidden: HashSet<ObjectId> = self.rebuilt.clone();
        for (index, id) in self.pages.iter().enumerate() {
            if !kept.contains(&index) {
                forbidden.insert(*id);
            }
        }
        for (annot, pages) in &self.annot_pages {
            if !pages.iter().any(|page| kept.contains(page)) {
                forbidden.insert(*annot);
            }
        }
        let kept_fields = self.kept_fields(&kept);
        for node in self.field_kids.keys() {
            if !kept_fields.contains(node) {
                forbidden.insert(*node);
            }
        }
        // Pages are forbidden only when dropped; kept pages are written below.
        for index in &kept {
            forbidden.remove(&self.pages[*index]);
        }

        let mut out = Document::with_version(self.doc.version.clone());
        out.max_id = self.doc.max_id;
        let pages_root = out.new_object_id();
        let mut copier = Copier {
            source: self,
            forbidden,
            out,
            queue: Vec::new(),
            copied: HashSet::new(),
        };

        let mut written = HashSet::new();
        let mut out_pages = Vec::with_capacity(selection.len());
        for &index in selection {
            let first = written.insert(index);
            let page_id = if first {
                self.pages[index]
            } else {
                copier.out.new_object_id()
            };
            copier.copied.insert(page_id);
            let page = self.build_page(index, page_id, first, pages_root, &kept, &mut copier)?;
            copier.out.objects.insert(page_id, Object::Dictionary(page));
            out_pages.push(page_id);
        }
        copier.out.objects.insert(
            pages_root,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => out_pages.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
                "Count" => out_pages.len() as i64,
            }),
        );

        let catalog =
            self.build_catalog(pages_root, selection, &kept, &kept_fields, &mut copier)?;
        let catalog_id = copier.out.add_object(Object::Dictionary(catalog));
        if let Ok(info) = self.doc.trailer.get(b"Info")
            && let Some(info) = copier.value(info, 0)?
        {
            copier.out.trailer.set("Info", info);
        }
        copier.drain()?;
        let mut out = copier.out;
        out.trailer.set("Root", Object::Reference(catalog_id));

        // Fail closed: no content stream that only dropped pages use may
        // appear in the output.
        let kept_content: HashSet<ObjectId> = kept
            .iter()
            .flat_map(|index| self.content_streams[*index].iter().copied())
            .collect();
        for (index, streams) in self.content_streams.iter().enumerate() {
            if kept.contains(&index) {
                continue;
            }
            for id in streams {
                if !kept_content.contains(id) && out.objects.contains_key(id) {
                    return Err(PdfCoreError::OutputValidation(format!(
                        "output validation failed ({operation}): content of dropped page {} is still present",
                        index + 1
                    )));
                }
            }
        }

        out.compress();
        let mut bytes = Vec::new();
        out.save_to(&mut bytes)?;
        crate::assembly::validate_output_pdf(&bytes, selection.len(), operation)?;
        Ok(bytes)
    }

    fn build_page(
        &self,
        index: usize,
        page_id: ObjectId,
        first: bool,
        pages_root: ObjectId,
        kept: &BTreeSet<usize>,
        copier: &mut Copier<'_, '_>,
    ) -> Result<Dictionary> {
        let source = self.doc.get_dictionary(self.pages[index])?;
        let mut page = Dictionary::new();
        for (key, value) in source.iter() {
            match key.as_slice() {
                b"Parent" | b"Annots" | b"Resources" | b"B" | b"StructParents" | b"PieceInfo"
                | b"AA" => {}
                _ => {
                    if let Some(value) = copier.value(value, 0)? {
                        page.set(key.clone(), value);
                    }
                }
            }
        }
        page.set("Parent", Object::Reference(pages_root));
        if let Ok(resources) = source.get(b"Resources") {
            let dict = resolve(self.doc, resources).as_dict().ok();
            let used = self.content_names(&self.content_streams[index], dict)?;
            if let Some(dict) = dict {
                page.set("Resources", copier.filtered_resources(dict, &used)?);
            }
        }
        let annots = self.page_annotations(index, page_id, first, kept, copier)?;
        if !annots.is_empty() {
            page.set("Annots", annots);
        }
        Ok(page)
    }

    fn page_annotations(
        &self,
        index: usize,
        page_id: ObjectId,
        first: bool,
        kept: &BTreeSet<usize>,
        copier: &mut Copier<'_, '_>,
    ) -> Result<Vec<Object>> {
        let mut out = Vec::new();
        for entry in &self.page_annots[index] {
            let (annot_id, dict) = match entry {
                Object::Reference(id) => match self.doc.get_dictionary(*id) {
                    Ok(dict) => (Some(*id), dict),
                    Err(_) => continue,
                },
                Object::Dictionary(dict) => (None, dict),
                _ => continue,
            };
            if annot_id.is_some_and(|id| copier.copied.contains(&id)) && first {
                // Listed twice on the same page: keep one entry.
                continue;
            }
            let subtype = dict
                .get(b"Subtype")
                .and_then(Object::as_name)
                .unwrap_or_default();
            if !first && matches!(subtype, b"Widget" | b"Popup") {
                continue;
            }
            let mut annot = dict.clone();
            if subtype == b"Link" {
                let leaves = match annot.get(b"Dest") {
                    Ok(dest) => !self
                        .resolve_dest(dest, 0)
                        .is_some_and(|target| kept.contains(&target.page)),
                    Err(_) => annot
                        .get(b"A")
                        .is_ok_and(|action| self.action_leaves(action, kept)),
                };
                if leaves {
                    if let Some(id) = annot_id {
                        copier.forbidden.insert(id);
                    }
                    continue;
                }
            }
            if annot
                .get(b"A")
                .is_ok_and(|action| self.action_leaves(action, kept))
            {
                annot.remove(b"A");
            }
            if let Ok(actions) = annot.get(b"AA") {
                let mut filtered = Dictionary::new();
                if let Ok(actions) = resolve(self.doc, actions).as_dict() {
                    for (trigger, action) in actions.iter() {
                        if !self.action_leaves(action, kept) {
                            filtered.set(trigger.clone(), action.clone());
                        }
                    }
                }
                annot.set("AA", filtered);
            }
            annot.remove(b"StructParent");
            if !first {
                annot.set("P", Object::Reference(page_id));
                annot.remove(b"Popup");
                annot.remove(b"IRT");
                annot.remove(b"Parent");
            }
            let transformed = Object::Dictionary(copier.dict(&annot, 0)?);
            match annot_id {
                Some(id) if first => {
                    copier.copied.insert(id);
                    copier.out.objects.insert(id, transformed);
                    out.push(Object::Reference(id));
                }
                _ => out.push(Object::Reference(copier.out.add_object(transformed))),
            }
        }
        Ok(out)
    }

    fn build_catalog(
        &self,
        pages_root: ObjectId,
        selection: &[usize],
        kept: &BTreeSet<usize>,
        kept_fields: &HashSet<ObjectId>,
        copier: &mut Copier<'_, '_>,
    ) -> Result<Dictionary> {
        let catalog = self.doc.catalog()?;
        let mut out = Dictionary::new();
        for key in KEPT_CATALOG_KEYS {
            if let Ok(value) = catalog.get(key)
                && let Some(value) = copier.value(value, 0)?
            {
                out.set(key.to_vec(), value);
            }
        }
        out.set("Type", Object::Name(b"Catalog".to_vec()));
        out.set("Pages", Object::Reference(pages_root));

        let outline = filter_outline(&self.outline, kept, self);
        if !outline.is_empty() {
            out.set(
                "Outlines",
                Object::Reference(write_outline(&outline, &mut copier.out)),
            );
        }

        let names: Vec<Object> = self
            .named
            .iter()
            .filter(|(_, target)| kept.contains(&target.page))
            .flat_map(|(name, target)| {
                [
                    Object::String(name.clone(), lopdf::StringFormat::Literal),
                    self.dest_object(target),
                ]
            })
            .collect();
        if !names.is_empty() {
            let tree = copier
                .out
                .add_object(Object::Dictionary(dictionary! { "Names" => names }));
            out.set(
                "Names",
                Object::Dictionary(dictionary! { "Dests" => Object::Reference(tree) }),
            );
        }

        if let Some(labels) = &self.labels {
            let mut nums = Vec::new();
            let mut previous: Option<&Label> = None;
            for (position, index) in selection.iter().enumerate() {
                let label = &labels[*index];
                let continues = previous.is_some_and(|prev| {
                    prev.style == label.style
                        && prev.prefix == label.prefix
                        && prev.number.checked_add(1) == Some(label.number)
                });
                if !continues {
                    let mut dict = Dictionary::new();
                    if let Some(style) = &label.style {
                        dict.set("S", style.clone());
                    }
                    if let Some(prefix) = &label.prefix {
                        dict.set("P", prefix.clone());
                    }
                    if label.number != 1 {
                        dict.set("St", label.number);
                    }
                    nums.push(Object::Integer(position as i64));
                    nums.push(Object::Dictionary(dict));
                }
                previous = Some(label);
            }
            out.set(
                "PageLabels",
                Object::Dictionary(dictionary! { "Nums" => nums }),
            );
        }

        if let Some(form) = &self.acroform {
            let fields: Vec<Object> = self
                .field_roots
                .iter()
                .filter(|id| kept_fields.contains(id))
                .map(|id| Object::Reference(*id))
                .collect();
            if !fields.is_empty() {
                let mut new_form = Dictionary::new();
                for (key, value) in form.iter() {
                    match key.as_slice() {
                        b"Fields" | b"XFA" => {}
                        b"DR" => {
                            if let Ok(resources) = resolve(self.doc, value).as_dict() {
                                let mut dr = Dictionary::new();
                                for category in [b"Font".as_slice(), b"Encoding".as_slice()] {
                                    if let Ok(entry) = resources.get(category)
                                        && let Some(entry) = copier.value(entry, 0)?
                                    {
                                        dr.set(category.to_vec(), entry);
                                    }
                                }
                                new_form.set("DR", dr);
                            }
                        }
                        _ => {
                            if let Some(value) = copier.value(value, 0)? {
                                new_form.set(key.clone(), value);
                            }
                        }
                    }
                }
                new_form.set("Fields", fields);
                out.set("AcroForm", new_form);
            }
        }

        if let Ok(open) = catalog.get(b"OpenAction") {
            let target = match resolve(self.doc, open) {
                Object::Array(items) => self.explicit_target(items),
                Object::Dictionary(action) if action_type(action) == Some(b"GoTo".as_slice()) => {
                    action.get(b"D").ok().and_then(|d| self.resolve_dest(d, 0))
                }
                _ => None,
            };
            if let Some(target) = target.filter(|t| kept.contains(&t.page)) {
                out.set("OpenAction", self.dest_object(&target));
            }
        }
        Ok(out)
    }
}

/// Copies objects from the source into the output, cutting every reference
/// to a forbidden object (dropped pages, their annotations and fields, the
/// old page tree and catalog-level structures that are rebuilt).
struct Copier<'s, 'a> {
    source: &'s Source<'a>,
    forbidden: HashSet<ObjectId>,
    out: Document,
    queue: Vec<ObjectId>,
    copied: HashSet<ObjectId>,
}

impl Copier<'_, '_> {
    fn value(&mut self, object: &Object, depth: usize) -> Result<Option<Object>> {
        if depth > MAX_DEPTH {
            return Err(limit("object nesting depth"));
        }
        Ok(match object {
            Object::Reference(id) => {
                if self.forbidden.contains(id) {
                    None
                } else {
                    if !self.copied.contains(id) {
                        self.queue.push(*id);
                    }
                    Some(Object::Reference(*id))
                }
            }
            Object::Array(items) => {
                let mut copy = Vec::with_capacity(items.len());
                for item in items {
                    if let Some(item) = self.value(item, depth + 1)? {
                        copy.push(item);
                    }
                }
                Some(Object::Array(copy))
            }
            Object::Dictionary(dict) => Some(Object::Dictionary(self.dict(dict, depth + 1)?)),
            other => Some(other.clone()),
        })
    }

    fn dict(&mut self, dict: &Dictionary, depth: usize) -> Result<Dictionary> {
        let mut copy = Dictionary::new();
        for (key, value) in dict.iter() {
            if let Some(value) = self.value(value, depth + 1)? {
                copy.set(key.clone(), value);
            }
        }
        Ok(copy)
    }

    /// A direct resource dictionary holding only the names in `used`.
    fn filtered_resources(
        &mut self,
        resources: &Dictionary,
        used: &BTreeSet<Vec<u8>>,
    ) -> Result<Object> {
        let doc = self.source.doc;
        let mut out = Dictionary::new();
        for (key, value) in resources.iter() {
            if RESOURCE_CATEGORIES.contains(&key.as_slice()) {
                let Ok(category) = resolve(doc, value).as_dict() else {
                    continue;
                };
                let mut filtered = Dictionary::new();
                for (name, entry) in category.iter() {
                    if used.contains(name)
                        && let Some(entry) = self.value(entry, 1)?
                    {
                        filtered.set(name.clone(), entry);
                    }
                }
                if !filtered.is_empty() {
                    out.set(key.clone(), filtered);
                }
            } else if let Some(value) = self.value(value, 1)? {
                out.set(key.clone(), value);
            }
        }
        Ok(Object::Dictionary(out))
    }

    fn drain(&mut self) -> Result<()> {
        let source = self.source;
        let doc = source.doc;
        let mut copied_count = 0usize;
        while let Some(id) = self.queue.pop() {
            if !self.copied.insert(id) {
                continue;
            }
            copied_count += 1;
            if copied_count > MAX_TREE_NODES * 5 {
                return Err(limit("object count"));
            }
            let Ok(object) = doc.get_object(id) else {
                continue;
            };
            let copy = match object {
                Object::Stream(stream) => {
                    let mut dict = Dictionary::new();
                    let own_resources = stream
                        .dict
                        .get(b"Resources")
                        .ok()
                        .and_then(|r| resolve(doc, r).as_dict().ok());
                    let bears_content = is_name(&stream.dict, b"Subtype", b"Form")
                        || stream
                            .dict
                            .get(b"PatternType")
                            .and_then(Object::as_i64)
                            .ok()
                            == Some(1);
                    for (key, value) in stream.dict.iter() {
                        if key == b"Resources"
                            && bears_content
                            && let Some(resources) = own_resources
                        {
                            let used = source.content_names(&[id], Some(resources))?;
                            dict.set("Resources", self.filtered_resources(resources, &used)?);
                        } else if let Some(value) = self.value(value, 0)? {
                            dict.set(key.clone(), value);
                        }
                    }
                    let mut copy = Stream::new(dict, stream.content.clone());
                    copy.allows_compression = stream.allows_compression;
                    Object::Stream(copy)
                }
                Object::Dictionary(font)
                    if is_name(font, b"Subtype", b"Type3") && font.get(b"Resources").is_ok() =>
                {
                    let procs = char_proc_ids(doc, font);
                    let resources = font
                        .get(b"Resources")
                        .ok()
                        .and_then(|r| resolve(doc, r).as_dict().ok());
                    let mut dict = Dictionary::new();
                    for (key, value) in font.iter() {
                        if key == b"Resources"
                            && let Some(resources) = resources
                        {
                            let used = source.content_names(&procs, Some(resources))?;
                            dict.set("Resources", self.filtered_resources(resources, &used)?);
                        } else if let Some(value) = self.value(value, 0)? {
                            dict.set(key.clone(), value);
                        }
                    }
                    Object::Dictionary(dict)
                }
                other => self.value(other, 0)?.unwrap_or(Object::Null),
            };
            self.out.objects.insert(id, copy);
        }
        Ok(())
    }
}

fn filter_outline(
    items: &[OutlineItem],
    kept: &BTreeSet<usize>,
    source: &Source<'_>,
) -> Vec<NewItem> {
    let mut out = Vec::new();
    for item in items {
        let children = filter_outline(&item.children, kept, source);
        match &item.target {
            Some(target) if kept.contains(&target.page) => out.push(NewItem {
                title: item.title.clone(),
                color: item.color.clone(),
                flags: item.flags.clone(),
                open: item.open,
                dest: Some(source.dest_object(target)),
                children,
            }),
            // The item leads to a dropped page: its kept children move up.
            Some(_) => out.extend(children),
            None if !children.is_empty() => out.push(NewItem {
                title: item.title.clone(),
                color: item.color.clone(),
                flags: item.flags.clone(),
                open: item.open,
                dest: None,
                children,
            }),
            None => {}
        }
    }
    out
}

/// Items visible under `items` when every open item is expanded.
fn visible(items: &[NewItem]) -> i64 {
    items
        .iter()
        .map(|item| {
            1 + if item.open {
                visible(&item.children)
            } else {
                0
            }
        })
        .sum()
}

fn write_outline(items: &[NewItem], out: &mut Document) -> ObjectId {
    let root = out.new_object_id();
    let (first, last) = write_outline_level(items, root, out);
    let mut dict = dictionary! { "Type" => "Outlines", "Count" => visible(items) };
    if let (Some(first), Some(last)) = (first, last) {
        dict.set("First", Object::Reference(first));
        dict.set("Last", Object::Reference(last));
    }
    out.objects.insert(root, Object::Dictionary(dict));
    root
}

fn write_outline_level(
    items: &[NewItem],
    parent: ObjectId,
    out: &mut Document,
) -> (Option<ObjectId>, Option<ObjectId>) {
    let ids: Vec<ObjectId> = items.iter().map(|_| out.new_object_id()).collect();
    for (index, item) in items.iter().enumerate() {
        let mut dict = dictionary! {
            "Title" => item.title.clone(),
            "Parent" => Object::Reference(parent),
        };
        if index > 0 {
            dict.set("Prev", Object::Reference(ids[index - 1]));
        }
        if index + 1 < ids.len() {
            dict.set("Next", Object::Reference(ids[index + 1]));
        }
        if let Some(dest) = &item.dest {
            dict.set("Dest", dest.clone());
        }
        if let Some(color) = &item.color {
            dict.set("C", color.clone());
        }
        if let Some(flags) = &item.flags {
            dict.set("F", flags.clone());
        }
        let (first, last) = write_outline_level(&item.children, ids[index], out);
        if let (Some(first), Some(last)) = (first, last) {
            dict.set("First", Object::Reference(first));
            dict.set("Last", Object::Reference(last));
            let count = visible(&item.children);
            dict.set("Count", if item.open { count } else { -count });
        }
        out.objects.insert(ids[index], Object::Dictionary(dict));
    }
    (ids.first().copied(), ids.last().copied())
}

fn resolve<'d>(doc: &'d Document, object: &'d Object) -> &'d Object {
    let mut current = object;
    for _ in 0..MAX_DEPTH {
        match current {
            Object::Reference(id) => match doc.get_object(*id) {
                Ok(next) => current = next,
                Err(_) => return &Object::Null,
            },
            _ => return current,
        }
    }
    &Object::Null
}

fn is_name(dict: &Dictionary, key: &[u8], expected: &[u8]) -> bool {
    dict.get(key).and_then(Object::as_name).ok() == Some(expected)
}

fn action_type(action: &Dictionary) -> Option<&[u8]> {
    action.get(b"S").and_then(Object::as_name).ok()
}

fn char_proc_ids(doc: &Document, font: &Dictionary) -> Vec<ObjectId> {
    font.get(b"CharProcs")
        .ok()
        .and_then(|procs| resolve(doc, procs).as_dict().ok())
        .map(|procs| {
            procs
                .iter()
                .filter_map(|(_, p)| p.as_reference().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn page_content_ids(doc: &Document, page: &Dictionary) -> Vec<ObjectId> {
    match page.get(b"Contents") {
        Ok(Object::Reference(id)) => match doc.get_object(*id) {
            Ok(Object::Stream(_)) => vec![*id],
            Ok(Object::Array(items)) => {
                items.iter().filter_map(|i| i.as_reference().ok()).collect()
            }
            _ => Vec::new(),
        },
        Ok(Object::Array(items)) => items.iter().filter_map(|i| i.as_reference().ok()).collect(),
        _ => Vec::new(),
    }
}

fn collect_tree_nodes(
    doc: &Document,
    root: ObjectId,
    pages: &HashMap<ObjectId, usize>,
    nodes: &mut HashSet<ObjectId>,
) -> Result<()> {
    let mut stack = vec![(root, 0usize)];
    let mut visited = HashSet::new();
    while let Some((id, depth)) = stack.pop() {
        if depth > MAX_DEPTH || !visited.insert(id) {
            continue;
        }
        if visited.len() > MAX_TREE_NODES {
            return Err(limit("page tree size"));
        }
        if pages.contains_key(&id) {
            continue;
        }
        nodes.insert(id);
        if let Ok(kids) = doc.get_dictionary(id).and_then(|node| node.get(b"Kids"))
            && let Ok(kids) = resolve(doc, kids).as_array()
        {
            stack.extend(
                kids.iter()
                    .filter_map(|k| k.as_reference().ok())
                    .map(|k| (k, depth + 1)),
            );
        }
    }
    Ok(())
}

fn collect_name_tree(
    doc: &Document,
    node: &Object,
    depth: usize,
    visited: &mut HashSet<ObjectId>,
    out: &mut Vec<(Vec<u8>, Object)>,
) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(limit("name tree depth"));
    }
    if let Object::Reference(id) = node
        && !visited.insert(*id)
    {
        return Ok(());
    }
    if visited.len() > MAX_TREE_NODES || out.len() > MAX_DESTINATIONS {
        return Err(limit("named destination count"));
    }
    let Ok(dict) = resolve(doc, node).as_dict() else {
        return Ok(());
    };
    if let Ok(names) = dict.get(b"Names")
        && let Ok(names) = resolve(doc, names).as_array()
    {
        for pair in names.chunks(2) {
            if let [name, value] = pair
                && let Ok(name) = resolve(doc, name).as_str()
            {
                out.push((name.to_vec(), value.clone()));
            }
        }
    }
    if let Ok(kids) = dict.get(b"Kids")
        && let Ok(kids) = resolve(doc, kids).as_array()
    {
        for kid in kids {
            collect_name_tree(doc, kid, depth + 1, visited, out)?;
        }
    }
    Ok(())
}

fn collect_number_tree(
    doc: &Document,
    node: &Object,
    depth: usize,
    visited: &mut HashSet<ObjectId>,
    out: &mut Vec<(i64, Object)>,
) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(limit("number tree depth"));
    }
    if let Object::Reference(id) = node
        && !visited.insert(*id)
    {
        return Ok(());
    }
    if visited.len() > MAX_TREE_NODES || out.len() > MAX_PAGE_LABELS {
        return Err(limit("page label count"));
    }
    let Ok(dict) = resolve(doc, node).as_dict() else {
        return Ok(());
    };
    if let Ok(nums) = dict.get(b"Nums")
        && let Ok(nums) = resolve(doc, nums).as_array()
    {
        for pair in nums.chunks(2) {
            if let [key, value] = pair
                && let Ok(key) = resolve(doc, key).as_i64()
            {
                out.push((key, value.clone()));
            }
        }
    }
    if let Ok(kids) = dict.get(b"Kids")
        && let Ok(kids) = resolve(doc, kids).as_array()
    {
        for kid in kids {
            collect_number_tree(doc, kid, depth + 1, visited, out)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Bounded stream decoding and resource-name scanning
// ---------------------------------------------------------------------------

pub(crate) enum DecodeError {
    Limit,
    Unsupported(String),
}

pub(crate) fn decode_bounded(stream: &Stream) -> std::result::Result<Vec<u8>, DecodeError> {
    let filters: Vec<Vec<u8>> = match stream.dict.get(b"Filter") {
        Err(_) => Vec::new(),
        Ok(Object::Name(name)) => vec![name.clone()],
        Ok(Object::Array(items)) => items
            .iter()
            .map(|item| item.as_name().map(<[u8]>::to_vec))
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| DecodeError::Unsupported("a malformed /Filter".into()))?,
        Ok(_) => return Err(DecodeError::Unsupported("a malformed /Filter".into())),
    };
    if let Ok(params) = stream.dict.get(b"DecodeParms") {
        let predictor =
            |dict: &Dictionary| dict.get(b"Predictor").and_then(Object::as_i64).unwrap_or(1);
        let uses_predictor = match params {
            Object::Dictionary(dict) => predictor(dict) > 1,
            Object::Array(items) => items
                .iter()
                .any(|item| item.as_dict().is_ok_and(|d| predictor(d) > 1)),
            _ => false,
        };
        if uses_predictor {
            return Err(DecodeError::Unsupported("a predictor".into()));
        }
    }
    let early_change = match stream.dict.get(b"DecodeParms") {
        Ok(Object::Dictionary(dict)) => dict
            .get(b"EarlyChange")
            .and_then(Object::as_i64)
            .unwrap_or(1),
        _ => 1,
    };
    let mut data = stream.content.clone();
    if data.len() > MAX_STREAM_DECODED_BYTES {
        return Err(DecodeError::Limit);
    }
    for filter in filters {
        data = match filter.as_slice() {
            b"FlateDecode" | b"Fl" => inflate(&data)?,
            b"LZWDecode" | b"LZW" => lzw(&data, early_change != 0)?,
            b"ASCII85Decode" | b"A85" => ascii85(&data)?,
            b"ASCIIHexDecode" | b"AHx" => ascii_hex(&data)?,
            b"RunLengthDecode" | b"RL" => run_length(&data)?,
            other => {
                return Err(DecodeError::Unsupported(format!(
                    "the /{} filter",
                    String::from_utf8_lossy(other)
                )));
            }
        };
    }
    Ok(data)
}

/// Inflates zlib (or raw deflate) data; truncated data keeps what decoded,
/// as viewers do.
fn inflate(data: &[u8]) -> std::result::Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    let zlib = flate2::read::ZlibDecoder::new(data)
        .take(MAX_STREAM_DECODED_BYTES as u64 + 1)
        .read_to_end(&mut out);
    if zlib.is_err() && out.is_empty() {
        let _ = flate2::read::DeflateDecoder::new(data)
            .take(MAX_STREAM_DECODED_BYTES as u64 + 1)
            .read_to_end(&mut out);
    }
    if out.len() > MAX_STREAM_DECODED_BYTES {
        return Err(DecodeError::Limit);
    }
    Ok(out)
}

fn lzw(data: &[u8], early_change: bool) -> std::result::Result<Vec<u8>, DecodeError> {
    let mut decoder = if early_change {
        weezl::decode::Decoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
    } else {
        weezl::decode::Decoder::new(weezl::BitOrder::Msb, 8)
    };
    let mut out = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut input = data;
    loop {
        let result = decoder.decode_bytes(input, &mut buffer);
        out.extend_from_slice(&buffer[..result.consumed_out]);
        if out.len() > MAX_STREAM_DECODED_BYTES {
            return Err(DecodeError::Limit);
        }
        input = &input[result.consumed_in..];
        match result.status {
            Ok(weezl::LzwStatus::Ok) => {}
            Ok(weezl::LzwStatus::Done) | Ok(weezl::LzwStatus::NoProgress) | Err(_) => break,
        }
    }
    Ok(out)
}

fn ascii85(data: &[u8]) -> std::result::Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    let mut group = [0u32; 5];
    let mut count = 0;
    for &byte in data {
        match byte {
            b'~' => break,
            b'z' if count == 0 => out.extend_from_slice(&[0, 0, 0, 0]),
            b'!'..=b'u' => {
                group[count] = u32::from(byte - b'!');
                count += 1;
                if count == 5 {
                    let value = group
                        .iter()
                        .fold(0u32, |acc, d| acc.wrapping_mul(85).wrapping_add(*d));
                    out.extend_from_slice(&value.to_be_bytes());
                    count = 0;
                }
            }
            _ => {}
        }
        if out.len() > MAX_STREAM_DECODED_BYTES {
            return Err(DecodeError::Limit);
        }
    }
    if count > 1 {
        for slot in group.iter_mut().skip(count) {
            *slot = 84;
        }
        let value = group
            .iter()
            .fold(0u32, |acc, d| acc.wrapping_mul(85).wrapping_add(*d));
        out.extend_from_slice(&value.to_be_bytes()[..count - 1]);
    }
    Ok(out)
}

fn ascii_hex(data: &[u8]) -> std::result::Result<Vec<u8>, DecodeError> {
    let mut out = Vec::with_capacity(data.len() / 2);
    let mut high: Option<u8> = None;
    for &byte in data {
        if byte == b'>' {
            break;
        }
        let Some(value) = (byte as char).to_digit(16) else {
            continue;
        };
        match high.take() {
            Some(h) => out.push(h << 4 | value as u8),
            None => high = Some(value as u8),
        }
    }
    if let Some(h) = high {
        out.push(h << 4);
    }
    Ok(out)
}

fn run_length(data: &[u8]) -> std::result::Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    let mut index = 0;
    while index < data.len() {
        let length = data[index];
        index += 1;
        match length {
            128 => break,
            0..=127 => {
                let end = (index + usize::from(length) + 1).min(data.len());
                out.extend_from_slice(&data[index..end]);
                index = end;
            }
            _ => {
                if let Some(&byte) = data.get(index) {
                    out.extend(std::iter::repeat_n(byte, 257 - usize::from(length)));
                }
                index += 1;
            }
        }
        if out.len() > MAX_STREAM_DECODED_BYTES {
            return Err(DecodeError::Limit);
        }
    }
    Ok(out)
}

fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | b'\0')
}

/// Every name token in a content stream outside strings, comments and inline
/// image data — a superset of the resource names the stream uses.
pub(crate) fn scan_names(data: &[u8]) -> BTreeSet<Vec<u8>> {
    let mut names = BTreeSet::new();
    let mut index = 0;
    while index < data.len() {
        match data[index] {
            b'%' => {
                while index < data.len() && !matches!(data[index], b'\r' | b'\n') {
                    index += 1;
                }
            }
            b'(' => {
                let mut depth = 0usize;
                while index < data.len() {
                    match data[index] {
                        b'\\' => index += 1,
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    index += 1;
                }
                index += 1;
            }
            b'<' if data.get(index + 1) == Some(&b'<') => index += 2,
            b'<' => {
                while index < data.len() && data[index] != b'>' {
                    index += 1;
                }
                index += 1;
            }
            b'/' => {
                index += 1;
                let mut name = Vec::new();
                while index < data.len() && !is_space(data[index]) && !is_delimiter(data[index]) {
                    if data[index] == b'#'
                        && let Some(hex) = data.get(index + 1..index + 3)
                        && let Ok(text) = std::str::from_utf8(hex)
                        && let Ok(byte) = u8::from_str_radix(text, 16)
                    {
                        name.push(byte);
                        index += 3;
                        continue;
                    }
                    name.push(data[index]);
                    index += 1;
                }
                names.insert(name);
            }
            byte if is_space(byte) || is_delimiter(byte) => index += 1,
            _ => {
                let start = index;
                while index < data.len() && !is_space(data[index]) && !is_delimiter(data[index]) {
                    index += 1;
                }
                if &data[start..index] == b"ID" {
                    // Inline image data runs to whitespace, `EI`, whitespace.
                    index += 1;
                    while index + 2 <= data.len() {
                        if is_space(data[index - 1])
                            && &data[index..index + 2] == b"EI"
                            && data
                                .get(index + 2)
                                .is_none_or(|b| is_space(*b) || is_delimiter(*b))
                        {
                            index += 2;
                            break;
                        }
                        index += 1;
                    }
                }
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_names_skips_strings_comments_and_inline_images() {
        let content = b"/F1 12 Tf (not /Fake) Tj % /Comment\n<</MCID 0>> BDC /Im#31 Do \
                        BI /W 1 /H 1 ID \x00/Junk EI Q /Last gs";
        let names = scan_names(content);
        let expected: BTreeSet<Vec<u8>> = [&b"F1"[..], b"MCID", b"Im1", b"W", b"H", b"Last"]
            .iter()
            .map(|n| n.to_vec())
            .collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn filters_decode_within_budget() {
        assert_eq!(ascii_hex(b"48 65 6C6C6F>").ok(), Some(b"Hello".to_vec()));
        assert_eq!(ascii85(b"87cURDZ~>").ok(), Some(b"Hello".to_vec()));
        assert_eq!(
            run_length(&[2, b'a', b'b', b'c', 254, b'z', 128]).ok(),
            Some(b"abczzz".to_vec())
        );
    }
}
