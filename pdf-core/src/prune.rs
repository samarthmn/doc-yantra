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
//! text into the output. Kept pages keep only the entries that describe the
//! page itself, and their own annotations: a kept file-attachment annotation
//! keeps its file (`/FS`), and a kept annotation keeps its associated files
//! (`/AF`). The structure tree (structure destinations included), document
//! parts, document scripts, the document's attachment list
//! (`/EmbeddedFiles`), the associated files of the document and of each page
//! (their own `/AF`) and article threads are not carried over.
//!
//! Content streams are decoded with fixed budgets, PNG and TIFF predictors
//! included, to find the resource names they use; filters that cannot be
//! decoded, damaged data and data past the budget are refused.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::rc::Rc;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::error::{PdfCoreError, Result};
use crate::inline_image::PictureEnds;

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
/// Different names in one content stream.
pub(crate) const MAX_NAMES: usize = 1_000_000;
/// Names held until their operator comes. More count for every use.
const MAX_OPERANDS: usize = 10_000;
/// Resource names looked up for one source document: pages can share both
/// their content and a long list of resources.
const MAX_NAME_LOOKUPS: usize = 200_000_000;

pub(crate) const RESOURCE_CATEGORIES: [&[u8]; 7] = [
    b"XObject",
    b"Font",
    b"ExtGState",
    b"Pattern",
    b"Shading",
    b"ColorSpace",
    b"Properties",
];

/// `/ColorSpace` resources that apply to device colours without content
/// naming them.
pub(crate) const DEFAULT_COLOR_SPACES: [&[u8]; 3] = [b"DefaultGray", b"DefaultRGB", b"DefaultCMYK"];

/// Page entries copied to a kept page as they are: they describe the page
/// itself and point at no other page or document-level structure. `Parent`,
/// `Resources` and `Annots` are rebuilt; every other entry (article beads,
/// page actions, private data, structure, associated files, document parts,
/// separations, presentation steps and keys the PDF specification does not
/// define for pages) is dropped.
const KEPT_PAGE_KEYS: [&[u8]; 22] = [
    b"Type",
    b"LastModified",
    b"MediaBox",
    b"CropBox",
    b"BleedBox",
    b"TrimBox",
    b"ArtBox",
    b"BoxColorInfo",
    b"Contents",
    b"Rotate",
    b"Group",
    b"Thumb",
    b"Dur",
    b"Trans",
    b"Metadata",
    b"ID",
    b"PZ",
    b"Tabs",
    b"TemplateInstantiated",
    b"UserUnit",
    b"VP",
    b"OutputIntents",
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
    /// Named destinations from the `/Names /Dests` tree (string keys).
    named: BTreeMap<Vec<u8>, Target>,
    /// Named destinations from the catalog's `/Dests` dictionary (name keys).
    dests: BTreeMap<Vec<u8>, Target>,
    outline: Vec<OutlineItem>,
    labels: Option<Vec<Label>>,
    page_annots: Vec<Vec<Object>>,
    annot_pages: HashMap<ObjectId, Vec<usize>>,
    content_streams: Vec<Vec<ObjectId>>,
    acroform: Option<Dictionary>,
    field_roots: Vec<ObjectId>,
    field_kids: HashMap<ObjectId, Vec<ObjectId>>,
    names_cache: RefCell<HashMap<ObjectId, Rc<UsedNames>>>,
    decoded_total: Cell<usize>,
    name_lookups: Cell<usize>,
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
            dests: BTreeMap::new(),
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
            name_lookups: Cell::new(0),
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
            // A string is looked up in the name tree and a name in the
            // catalog's /Dests, each falling back on the other as viewers do.
            Object::String(name, _) => self
                .named
                .get(name)
                .or_else(|| self.dests.get(name))
                .cloned(),
            Object::Name(name) => self
                .dests
                .get(name)
                .or_else(|| self.named.get(name))
                .cloned(),
            _ => None,
        }
    }

    fn index_named_destinations(&mut self, catalog: &Dictionary) -> Result<()> {
        let doc = self.doc;
        let mut dests: Vec<(Vec<u8>, Object)> = Vec::new();
        if let Ok(dict) = catalog.get(b"Dests")
            && let Ok(dict) = resolve(doc, dict).as_dict()
        {
            for (name, value) in dict.iter() {
                dests.push((name.clone(), value.clone()));
            }
        }
        let mut named: Vec<(Vec<u8>, Object)> = Vec::new();
        if let Ok(names) = catalog.get(b"Names")
            && let Ok(names) = resolve(doc, names).as_dict()
            && let Ok(tree) = names.get(b"Dests")
        {
            let mut visited = HashSet::new();
            collect_name_tree(doc, tree, 0, &mut visited, &mut named)?;
        }
        if dests.len().saturating_add(named.len()) > MAX_DESTINATIONS {
            return Err(limit("named destination count"));
        }
        let target = |value: &Object| match resolve(doc, value) {
            Object::Array(items) => self.explicit_target(items),
            Object::Dictionary(dict) => dict
                .get(b"D")
                .ok()
                .and_then(|d| resolve(doc, d).as_array().ok())
                .and_then(|items| self.explicit_target(items)),
            _ => None,
        };
        let index = |entries: Vec<(Vec<u8>, Object)>| {
            let mut map = BTreeMap::new();
            for (name, value) in entries {
                if let Some(target) = target(&value) {
                    map.entry(name).or_insert(target);
                }
            }
            map
        };
        let dests = index(dests);
        let named = index(named);
        self.dests = dests;
        self.named = named;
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
    fn stream_names(&self, id: ObjectId) -> Result<Rc<UsedNames>> {
        if let Some(names) = self.names_cache.borrow().get(&id) {
            return Ok(names.clone());
        }
        let names = match self.doc.get_object(id) {
            Ok(Object::Stream(stream)) => {
                let decoded = self.decode(stream, id)?;
                let names = scan_names(&decoded);
                if names.len() > MAX_NAMES {
                    return Err(limit("resource name count"));
                }
                Rc::new(names)
            }
            _ => Rc::new(UsedNames::default()),
        };
        self.names_cache.borrow_mut().insert(id, names.clone());
        Ok(names)
    }

    fn decode(&self, stream: &Stream, id: ObjectId) -> Result<Vec<u8>> {
        let decoded =
            decode_bounded(self.doc, stream, Leftovers::Skip).map_err(|error| match error {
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

    fn count_names(&self, names: usize) -> Result<()> {
        let total = self.name_lookups.get().saturating_add(names);
        if total > MAX_NAME_LOOKUPS {
            return Err(limit("resource name count"));
        }
        self.name_lookups.set(total);
        Ok(())
    }

    /// Names used by `streams`, plus the names used by the forms, tiling
    /// patterns, soft masks and Type 3 fonts they draw with that have no
    /// resources of their own (those borrow the same resources).
    fn content_names(
        &self,
        streams: &[ObjectId],
        resources: Option<&Dictionary>,
    ) -> Result<UsedNames> {
        let mut names = UsedNames::default();
        for id in streams {
            let used = self.stream_names(*id)?;
            self.count_names(used.0.len())?;
            names.0.extend(used.0.iter().cloned());
        }
        let Some(resources) = resources else {
            return Ok(names);
        };
        let mut pending: Vec<_> = names.0.iter().cloned().collect();
        let mut visited = HashSet::new();
        while let Some((used_as, name)) = pending.pop() {
            for category in [b"XObject".as_slice(), b"Font", b"Pattern", b"ExtGState"] {
                if used_as.is_some_and(|used_as| used_as != category) {
                    continue;
                }
                let Some(entry) = resources
                    .get(category)
                    .ok()
                    .and_then(|c| resolve(self.doc, c).as_dict().ok())
                    .and_then(|c| c.get(&name).ok())
                else {
                    continue;
                };
                if let Object::Reference(target) = entry
                    && !visited.insert(*target)
                {
                    continue;
                }
                for id in self.borrowers(entry) {
                    let borrowed = self.stream_names(id)?;
                    self.count_names(borrowed.0.len())?;
                    for used in &borrowed.0 {
                        if names.0.insert(used.clone()) {
                            pending.push(used.clone());
                        }
                    }
                }
            }
        }
        Ok(names)
    }

    /// The content streams that a resource draws with the resources of the
    /// content that uses it, because it has none of its own.
    fn borrowers(&self, entry: &Object) -> Vec<ObjectId> {
        let has_none = |dict: &Dictionary| dict.get(b"Resources").is_err();
        let drawn = |entry: &Object| {
            let id = entry.as_reference().ok()?;
            let stream = resolve(self.doc, entry).as_stream().ok()?;
            (bears_content(&stream.dict) && has_none(&stream.dict)).then_some(id)
        };
        match resolve(self.doc, entry) {
            Object::Stream(_) => drawn(entry).into_iter().collect(),
            Object::Dictionary(font) if is_name(font, b"Subtype", b"Type3") => {
                if has_none(font) {
                    char_proc_ids(self.doc, font)
                } else {
                    Vec::new()
                }
            }
            Object::Dictionary(settings) => settings
                .get(b"SMask")
                .ok()
                .and_then(|mask| resolve(self.doc, mask).as_dict().ok())
                .and_then(|mask| drawn(mask.get(b"G").ok()?))
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Builds one output document from `selection` (0-based source page
    /// indices in output order; repeats become distinct page objects).
    pub(crate) fn build(&self, selection: &[usize], operation: &str) -> Result<Vec<u8>> {
        let mut out = self.rebuild(selection, operation)?;
        out.compress();
        let mut bytes = Vec::new();
        out.save_to(&mut bytes)?;
        crate::assembly::validate_output_pdf(&bytes, selection.len(), operation)?;
        Ok(bytes)
    }

    /// The document [`Source::build`] saves. Copied objects keep their number.
    pub(crate) fn rebuild(&self, selection: &[usize], operation: &str) -> Result<Document> {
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
            let first = written.insert(self.pages[index]);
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

        Ok(out)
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
            if KEPT_PAGE_KEYS.contains(&key.as_slice())
                && let Some(value) = copier.value(value, 0)?
            {
                page.set(key.clone(), value);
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
        let mut listed = HashSet::new();
        for entry in &self.page_annots[index] {
            let (annot_id, dict) = match entry {
                Object::Reference(id) => match self.doc.get_dictionary(*id) {
                    Ok(dict) => (Some(*id), dict),
                    Err(_) => continue,
                },
                Object::Dictionary(dict) => (None, dict),
                _ => continue,
            };
            if let Some(id) = annot_id
                && first
                && copier.copied.contains(&id)
            {
                // Listed twice: one entry on each page.
                if listed.insert(id) {
                    out.push(Object::Reference(id));
                }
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
            if !first || annot.has(b"P") {
                annot.set("P", Object::Reference(page_id));
            }
            if !first {
                annot.remove(b"Popup");
                annot.remove(b"IRT");
                annot.remove(b"Parent");
            }
            let transformed = Object::Dictionary(copier.dict(&annot, 0)?);
            match annot_id {
                Some(id) if first => {
                    listed.insert(id);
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

        // The name tree holds every kept named destination under a string
        // key; its own entries win over the catalog's /Dests.
        let mut tree: BTreeMap<&[u8], &Target> = BTreeMap::new();
        for (name, target) in self.dests.iter().chain(&self.named) {
            if kept.contains(&target.page) {
                tree.insert(name, target);
            }
        }
        let names: Vec<Object> = tree
            .into_iter()
            .flat_map(|(name, target)| {
                [
                    Object::String(name.to_vec(), lopdf::StringFormat::Literal),
                    self.dest_object(target),
                ]
            })
            .collect();
        // Links that name a destination with a name, not a string, look in
        // the catalog's /Dests, so its kept entries go back there too.
        let mut dests = Dictionary::new();
        for (name, target) in &self.dests {
            if kept.contains(&target.page) {
                dests.set(name.clone(), self.dest_object(target));
            }
        }
        if !dests.is_empty() {
            out.set(
                "Dests",
                Object::Reference(copier.out.add_object(Object::Dictionary(dests))),
            );
        }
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
        // A go-to action's structure destination reaches into the structure
        // tree, which is not carried over; its page destination stays.
        let go_to = matches!(action_type(dict), Some(b"GoTo" | b"GoToR" | b"GoToE"));
        let mut copy = Dictionary::new();
        for (key, value) in dict.iter() {
            if go_to && key == b"SD" {
                continue;
            }
            if let Some(value) = self.value(value, depth + 1)? {
                copy.set(key.clone(), value);
            }
        }
        Ok(copy)
    }

    /// A direct resource dictionary holding only the names in `used`, and
    /// the default colour spaces.
    fn filtered_resources(&mut self, resources: &Dictionary, used: &UsedNames) -> Result<Object> {
        let doc = self.source.doc;
        let mut out = Dictionary::new();
        for (key, value) in resources.iter() {
            if RESOURCE_CATEGORIES.contains(&key.as_slice()) {
                let Ok(category) = resolve(doc, value).as_dict() else {
                    continue;
                };
                // Default colour spaces apply to device colours without being
                // named, so they always stay.
                let implicit =
                    |name: &[u8]| key == b"ColorSpace" && DEFAULT_COLOR_SPACES.contains(&name);
                self.source.count_names(category.len())?;
                let mut filtered = Dictionary::new();
                for (name, entry) in category.iter() {
                    if (used.has(key, name) || implicit(name))
                        && let Some(entry) = self.value(entry, 1)?
                    {
                        filtered.set(name.clone(), entry);
                    }
                }
                if !filtered.is_empty() {
                    out.set(key.clone(), filtered);
                }
            } else if key == b"ProcSet"
                && let Some(value) = self.value(value, 1)?
            {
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
                    for (key, value) in stream.dict.iter() {
                        if key == b"Resources"
                            && bears_content(&stream.dict)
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

/// Whether the stream with `dict` is a form or a tiling pattern.
fn bears_content(dict: &Dictionary) -> bool {
    is_name(dict, b"Subtype", b"Form")
        || dict.get(b"PatternType").and_then(Object::as_i64).ok() == Some(1)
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

/// What decoding does with stored bytes a filter cannot account for: bytes
/// after its end marker, or anything but hex digits and white space before
/// an ASCIIHex `>`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Leftovers {
    /// Skipped, as viewers skip them.
    Skip,
    /// An error: white space is the only thing a filter may leave over.
    Refuse,
}

/// A stream dictionary value with references followed. A reference that
/// leads nowhere gives `None`: it is malformed, never an absent entry.
fn followed<'d>(doc: &'d Document, object: &'d Object) -> Option<&'d Object> {
    let mut current = object;
    for _ in 0..MAX_DEPTH {
        match current {
            Object::Reference(id) => current = doc.get_object(*id).ok()?,
            _ => return Some(current),
        }
    }
    None
}

/// The stream's filter names, in decoding order.
fn stream_filters<'d>(
    doc: &'d Document,
    stream: &'d Stream,
) -> std::result::Result<Vec<&'d [u8]>, DecodeError> {
    let malformed = || DecodeError::Unsupported("a malformed /Filter".into());
    let Ok(filter) = stream.dict.get(b"Filter") else {
        return Ok(Vec::new());
    };
    match followed(doc, filter) {
        Some(Object::Name(name)) => Ok(vec![name.as_slice()]),
        Some(Object::Array(items)) => items
            .iter()
            .map(|item| {
                followed(doc, item)
                    .and_then(|item| item.as_name().ok())
                    .ok_or_else(malformed)
            })
            .collect(),
        _ => Err(malformed()),
    }
}

/// True when the stream's last filter is an image codec (JPEG, JPEG 2000,
/// JBIG2 or CCITT fax), so it decodes to pixels.
pub(crate) fn ends_in_image_codec(doc: &Document, stream: &Stream) -> bool {
    stream_filters(doc, stream).is_ok_and(|filters| {
        filters.last().is_some_and(|filter| {
            matches!(
                *filter,
                b"DCTDecode" | b"DCT" | b"JPXDecode" | b"JBIG2Decode" | b"CCITTFaxDecode" | b"CCF"
            )
        })
    })
}

/// Each filter's `/DecodeParms` dictionary, if it has one.
fn filter_params<'d>(
    doc: &'d Document,
    stream: &'d Stream,
    filters: usize,
) -> std::result::Result<Vec<Option<&'d Dictionary>>, DecodeError> {
    let malformed = || DecodeError::Unsupported("a malformed /DecodeParms".into());
    let Ok(params) = stream.dict.get(b"DecodeParms") else {
        return Ok(vec![None; filters]);
    };
    match followed(doc, params) {
        Some(Object::Null) => Ok(vec![None; filters]),
        // One dictionary for several filters is ambiguous once it sets a
        // predictor.
        Some(Object::Dictionary(dict)) => {
            if filters > 1 && Predictor::of(Some(dict))?.is_some() {
                return Err(malformed());
            }
            Ok(vec![Some(dict); filters])
        }
        Some(Object::Array(items)) => (0..filters)
            .map(
                |index| match items.get(index).map(|item| followed(doc, item)) {
                    None | Some(Some(Object::Null)) => Ok(None),
                    Some(Some(Object::Dictionary(dict))) => Ok(Some(dict)),
                    Some(_) => Err(malformed()),
                },
            )
            .collect(),
        _ => Err(malformed()),
    }
}

/// Decodes every filter of `stream` within the size budget. A filter it
/// cannot decode and damaged data are errors, never a partial result; so
/// are leftover bytes when `leftovers` refuses them.
pub(crate) fn decode_bounded(
    doc: &Document,
    stream: &Stream,
    leftovers: Leftovers,
) -> std::result::Result<Vec<u8>, DecodeError> {
    let filters = stream_filters(doc, stream)?;
    let params = filter_params(doc, stream, filters.len())?;
    let mut data = stream.content.clone();
    if data.len() > MAX_STREAM_DECODED_BYTES {
        return Err(DecodeError::Limit);
    }
    for (filter, params) in filters.into_iter().zip(params) {
        data = match filter {
            b"FlateDecode" | b"Fl" => unpredict(inflate(&data, leftovers)?, params)?,
            b"LZWDecode" | b"LZW" => {
                let (decoded, end) = lzw(&data, early_change(doc, params)?)?;
                after_the_end(&data[end..], leftovers, "LZWDecode")?;
                unpredict(decoded, params)?
            }
            b"ASCII85Decode" | b"A85" => ascii85(&data, leftovers)?,
            b"ASCIIHexDecode" | b"AHx" => ascii_hex(&data, leftovers)?,
            b"RunLengthDecode" | b"RL" => run_length(&data, leftovers)?,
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

/// Whether LZW code sizes change one code early (`/EarlyChange 1`, the
/// default) or as late as possible (`0`). A value in an object of its own is
/// followed; any other value is refused, never read as the default.
fn early_change(
    doc: &Document,
    params: Option<&Dictionary>,
) -> std::result::Result<bool, DecodeError> {
    let Some(value) = params.and_then(|params| params.get(b"EarlyChange").ok()) else {
        return Ok(true);
    };
    match followed(doc, value) {
        Some(Object::Null) => Ok(true),
        Some(Object::Integer(1)) => Ok(true),
        Some(Object::Integer(0)) => Ok(false),
        _ => Err(DecodeError::Unsupported(
            "an unsupported /EarlyChange".into(),
        )),
    }
}

/// A TIFF (2) or PNG (10 to 15) predictor with the sample layout it works on.
struct Predictor {
    png: bool,
    colors: usize,
    bits: usize,
    /// Samples in one row.
    samples: usize,
    row_bytes: usize,
    pixel_bytes: usize,
}

impl Predictor {
    /// The predictor `params` set, if any.
    fn of(params: Option<&Dictionary>) -> std::result::Result<Option<Self>, DecodeError> {
        let unsupported = || DecodeError::Unsupported("an unsupported predictor".into());
        let Some(params) = params else {
            return Ok(None);
        };
        let png = match params.get(b"Predictor") {
            Err(_) => return Ok(None),
            Ok(Object::Integer(value)) if *value <= 1 => return Ok(None),
            Ok(Object::Integer(2)) => false,
            Ok(Object::Integer(10..=15)) => true,
            Ok(_) => return Err(unsupported()),
        };
        let number = |key: &[u8], default: usize| match params.get(key) {
            Err(_) => Ok(default),
            Ok(Object::Integer(value)) => usize::try_from(*value).map_err(|_| unsupported()),
            Ok(_) => Err(unsupported()),
        };
        let colors = number(b"Colors", 1)?;
        let bits = number(b"BitsPerComponent", 8)?;
        let columns = number(b"Columns", 1)?;
        if colors == 0 || columns == 0 || !matches!(bits, 1 | 2 | 4 | 8 | 16) {
            return Err(unsupported());
        }
        let samples = colors.checked_mul(columns).ok_or_else(unsupported)?;
        let row_bytes = samples
            .checked_mul(bits)
            .ok_or_else(unsupported)?
            .div_ceil(8);
        if row_bytes > MAX_STREAM_DECODED_BYTES {
            return Err(unsupported());
        }
        Ok(Some(Self {
            png,
            colors,
            bits,
            samples,
            row_bytes,
            pixel_bytes: (colors * bits).div_ceil(8),
        }))
    }
}

/// Undoes the predictor `params` set for a Flate or LZW filter. The output
/// is never longer than the input, so it stays within the decode budget.
fn unpredict(
    mut data: Vec<u8>,
    params: Option<&Dictionary>,
) -> std::result::Result<Vec<u8>, DecodeError> {
    let Some(predictor) = Predictor::of(params)? else {
        return Ok(data);
    };
    if predictor.png {
        return png_unpredict(&data, predictor.row_bytes, predictor.pixel_bytes);
    }
    let Predictor {
        colors,
        bits,
        samples,
        row_bytes,
        ..
    } = predictor;
    for row in data.chunks_mut(row_bytes) {
        match bits {
            8 => {
                for index in colors..row.len() {
                    row[index] = row[index].wrapping_add(row[index - colors]);
                }
            }
            16 => {
                for index in colors..row.len() / 2 {
                    let before = 2 * (index - colors);
                    let sum = u16::from_be_bytes([row[2 * index], row[2 * index + 1]])
                        .wrapping_add(u16::from_be_bytes([row[before], row[before + 1]]));
                    row[2 * index..2 * index + 2].copy_from_slice(&sum.to_be_bytes());
                }
            }
            _ => {
                // 1, 2 or 4 bits per sample, packed from the high bit down.
                let mask = (1u8 << bits) - 1;
                let shift = |index: usize| 8 - bits - index * bits % 8;
                let sample =
                    |row: &[u8], index: usize| (row[index * bits / 8] >> shift(index)) & mask;
                for index in colors..samples.min(row.len() * 8 / bits) {
                    let sum = sample(row, index).wrapping_add(sample(row, index - colors)) & mask;
                    let byte = &mut row[index * bits / 8];
                    *byte = (*byte & !(mask << shift(index))) | (sum << shift(index));
                }
            }
        }
    }
    Ok(data)
}

/// Undoes a PNG predictor: every row starts with a tag naming its filter.
/// Nothing is sized from `/Columns`: a row (its tag byte and its samples)
/// longer than the data is refused, and the row above is read back from the
/// output, which is never longer than the data.
fn png_unpredict(
    data: &[u8],
    row_bytes: usize,
    pixel_bytes: usize,
) -> std::result::Result<Vec<u8>, DecodeError> {
    let damaged = || DecodeError::Unsupported("damaged predictor data".into());
    if !data.is_empty() && row_bytes >= data.len() {
        return Err(damaged());
    }
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(row_bytes + 1) {
        let Some((&tag, raw)) = chunk.split_first() else {
            continue;
        };
        let start = out.len();
        // Every row before this one is whole, so the row above starts
        // `row_bytes` earlier; the first row has zeros above it.
        let above = start.checked_sub(row_bytes);
        for (index, &byte) in raw.iter().enumerate() {
            let before = index.checked_sub(pixel_bytes);
            let left = before.map_or(0, |before| out[start + before]);
            let up = above.map_or(0, |above| out[above + index]);
            let up_left = above
                .zip(before)
                .map_or(0, |(above, before)| out[above + before]);
            out.push(match tag {
                0 => byte,
                1 => byte.wrapping_add(left),
                2 => byte.wrapping_add(up),
                3 => byte.wrapping_add(((u16::from(left) + u16::from(up)) / 2) as u8),
                4 => byte.wrapping_add(paeth(left, up, up_left)),
                _ => return Err(damaged()),
            });
        }
    }
    Ok(out)
}

fn paeth(left: u8, up: u8, up_left: u8) -> u8 {
    let estimate = i16::from(left) + i16::from(up) - i16::from(up_left);
    let distance = |value: u8| (estimate - i16::from(value)).abs();
    if distance(left) <= distance(up) && distance(left) <= distance(up_left) {
        left
    } else if distance(up) <= distance(up_left) {
        up
    } else {
        up_left
    }
}

/// Refuses `rest`, the bytes stored after a filter's end marker, when
/// leftovers are refused and it is anything but white space.
fn after_the_end(
    rest: &[u8],
    leftovers: Leftovers,
    filter: &str,
) -> std::result::Result<(), DecodeError> {
    if leftovers == Leftovers::Refuse && !rest.iter().all(|&byte| is_space(byte)) {
        return Err(DecodeError::Unsupported(format!(
            "/{filter} data with bytes after its end"
        )));
    }
    Ok(())
}

/// Inflates zlib data as viewers do: the two-byte header must be valid, the
/// Adler-32 checksum is not checked, and data that ends early keeps what
/// decoded. Damaged deflate data is an error, never a partial result.
fn inflate(data: &[u8], leftovers: Leftovers) -> std::result::Result<Vec<u8>, DecodeError> {
    let damaged = || DecodeError::Unsupported("damaged /FlateDecode data".into());
    let [method, flags, deflate @ ..] = data else {
        return if data.is_empty() {
            Ok(Vec::new())
        } else {
            Err(damaged())
        };
    };
    let header = u16::from(*method) << 8 | u16::from(*flags);
    if method & 0x0F != 8 || method >> 4 > 7 || header % 31 != 0 || flags & 0x20 != 0 {
        return Err(damaged());
    }
    let mut out = Vec::new();
    let mut decoder = flate2::read::DeflateDecoder::new(deflate);
    (&mut decoder)
        .take(MAX_STREAM_DECODED_BYTES as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| damaged())?;
    if out.len() > MAX_STREAM_DECODED_BYTES {
        return Err(DecodeError::Limit);
    }
    // The decoder stops at the end of the last deflate block; the four
    // checksum bytes follow it.
    let end =
        usize::try_from(decoder.total_in()).map_or(deflate.len(), |end| end.min(deflate.len()));
    let rest = &deflate[end..];
    after_the_end(rest.get(4..).unwrap_or_default(), leftovers, "FlateDecode")?;
    Ok(out)
}

/// Decodes LZW data as PDF readers do: 9- to 12-bit codes, high bit first,
/// where 256 clears the table and 257 ends the data. Returns what decoded
/// and how many stored bytes the codes up to the end code take (all of
/// them when no end code comes: data that ends early keeps what decoded).
fn lzw(data: &[u8], early_change: bool) -> std::result::Result<(Vec<u8>, usize), DecodeError> {
    const CLEAR: usize = 256;
    const END: usize = 257;
    const FIRST: usize = 258;
    const ENTRIES: usize = 4096;
    let damaged = || DecodeError::Unsupported("damaged /LZWDecode data".into());
    // Entry `code` is entry `prefix[code]` followed by `last[code]`, and is
    // `length[code]` bytes long; the first 256 are single bytes.
    let mut prefix = vec![0u16; ENTRIES];
    let mut last: Vec<u8> = (0..ENTRIES).map(|code| code as u8).collect();
    let mut length = vec![1u16; ENTRIES];
    // With early change, codes widen one entry before they must.
    let early = usize::from(early_change);
    let mut next = FIRST;
    let mut width = 9;
    let mut previous: Option<usize> = None;
    let mut out = Vec::new();
    let mut bit = 0;
    while bit + width <= data.len() * 8 {
        // A code of up to 12 bits spans at most three bytes.
        let byte = bit / 8;
        let window = u32::from(data[byte]) << 16
            | u32::from(data.get(byte + 1).copied().unwrap_or(0)) << 8
            | u32::from(data.get(byte + 2).copied().unwrap_or(0));
        let code = (window >> (24 - bit % 8 - width)) as usize & ((1 << width) - 1);
        bit += width;
        match code {
            CLEAR => {
                next = FIRST;
                width = 9;
                previous = None;
                continue;
            }
            END => return Ok((out, bit.div_ceil(8))),
            _ => {}
        }
        let start = out.len();
        match previous {
            None if code < CLEAR => out.push(code as u8),
            // After a clear, the first code must be a byte.
            None => return Err(damaged()),
            Some(previous) => {
                // The code one past the table is the previous entry followed
                // by its own first byte.
                let entry = match code.cmp(&next) {
                    std::cmp::Ordering::Less => code,
                    std::cmp::Ordering::Equal => previous,
                    std::cmp::Ordering::Greater => return Err(damaged()),
                };
                out.resize(start + usize::from(length[entry]), 0);
                let mut part = entry;
                for slot in out[start..].iter_mut().rev() {
                    *slot = last[part];
                    part = usize::from(prefix[part]);
                }
                if code == next {
                    out.push(out[start]);
                }
                // A full table stays as it is until the next clear.
                if next < ENTRIES {
                    prefix[next] = previous as u16;
                    last[next] = out[start];
                    length[next] = length[previous] + 1;
                    next += 1;
                    if next + early >= 1 << width && width < 12 {
                        width += 1;
                    }
                }
            }
        }
        if out.len() > MAX_STREAM_DECODED_BYTES {
            return Err(DecodeError::Limit);
        }
        previous = Some(code);
    }
    Ok((out, data.len()))
}

pub(crate) fn ascii85(
    data: &[u8],
    leftovers: Leftovers,
) -> std::result::Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    let mut group = [0u32; 5];
    let mut count = 0;
    let mut end = data.len();
    for (index, &byte) in data.iter().enumerate() {
        match byte {
            // The end marker is `~>`.
            b'~' => {
                end = index + 1 + usize::from(data.get(index + 1) == Some(&b'>'));
                break;
            }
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
            _ if is_space(byte) => {}
            // Readers disagree on what other bytes mean, so none is guessed.
            _ => {
                return Err(DecodeError::Unsupported(
                    "damaged /ASCII85Decode data".into(),
                ));
            }
        }
        if out.len() > MAX_STREAM_DECODED_BYTES {
            return Err(DecodeError::Limit);
        }
    }
    after_the_end(&data[end..], leftovers, "ASCII85Decode")?;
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

pub(crate) fn ascii_hex(
    data: &[u8],
    leftovers: Leftovers,
) -> std::result::Result<Vec<u8>, DecodeError> {
    let mut out = Vec::with_capacity(data.len() / 2);
    let mut high: Option<u8> = None;
    let mut end = data.len();
    for (index, &byte) in data.iter().enumerate() {
        if byte == b'>' {
            end = index + 1;
            break;
        }
        let Some(value) = (byte as char).to_digit(16) else {
            // Viewers skip every other byte; only white space belongs here.
            if leftovers == Leftovers::Refuse && !is_space(byte) {
                return Err(DecodeError::Unsupported(
                    "/ASCIIHexDecode data with bytes that are not hex digits".into(),
                ));
            }
            continue;
        };
        match high.take() {
            Some(h) => out.push(h << 4 | value as u8),
            None => high = Some(value as u8),
        }
    }
    after_the_end(&data[end..], leftovers, "ASCIIHexDecode")?;
    if let Some(h) = high {
        out.push(h << 4);
    }
    Ok(out)
}

fn run_length(data: &[u8], leftovers: Leftovers) -> std::result::Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    let mut index = 0;
    let mut end = data.len();
    while index < data.len() {
        let length = data[index];
        index += 1;
        match length {
            128 => {
                end = index;
                break;
            }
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
    after_the_end(&data[end..], leftovers, "RunLengthDecode")?;
    Ok(out)
}

pub(crate) fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

pub(crate) fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | b'\0')
}

/// The name that starts after a `/`, and how many bytes it takes.
fn name_at(data: &[u8]) -> (Vec<u8>, usize) {
    let mut index = 0;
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
    (name, index)
}

/// Every name token in a content stream outside strings, comments and inline
/// image data — a superset of the resource names the stream uses. Stops after
/// more than [`MAX_NAMES`].
pub(crate) fn scan_names(data: &[u8]) -> UsedNames {
    let mut names = UsedNames::default();
    // The names before the next operator.
    let mut operands = Vec::new();
    let mut pictures = PictureEnds::new(data.len());
    // Where the entries of the last inline picture start.
    let mut entries = 0;
    let mut index = 0;
    while index < data.len() && names.len() <= MAX_NAMES {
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
                let (name, length) = name_at(&data[index + 1..]);
                operands.push(name);
                index += 1 + length;
                if operands.len() > MAX_OPERANDS {
                    names.add(None, operands.drain(..));
                }
            }
            byte if is_space(byte) || is_delimiter(byte) => index += 1,
            _ => {
                let start = index;
                while index < data.len() && !is_space(data[index]) && !is_delimiter(data[index]) {
                    index += 1;
                }
                let word = &data[start..index];
                if !is_operand(word) {
                    names.add(category_of(word), operands.drain(..));
                }
                match word {
                    b"BI" => entries = index,
                    b"ID" => match pictures.find(&data[entries..start], &data[index..]) {
                        Some(end) => {
                            index += end + 2;
                            entries = index;
                        }
                        None => {
                            // Everything after it that looks like a name.
                            for rest in data[index..].split(|byte| *byte == b'/').skip(1) {
                                if names.len() <= MAX_NAMES {
                                    names.add(None, [name_at(rest).0]);
                                }
                            }
                            return names;
                        }
                    },
                    _ => {}
                }
            }
        }
    }
    names.add(None, operands);
    names
}

/// The resource names that content uses, each with the category its operator
/// looks in, or none when that is not clear.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct UsedNames(BTreeSet<(Option<&'static [u8]>, Vec<u8>)>);

impl UsedNames {
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    fn add(&mut self, category: Option<&'static [u8]>, names: impl IntoIterator<Item = Vec<u8>>) {
        self.0
            .extend(names.into_iter().map(|name| (category, name)));
    }

    pub(crate) fn has(&self, category: &[u8], name: &[u8]) -> bool {
        let category = RESOURCE_CATEGORIES
            .into_iter()
            .find(|known| *known == category);
        self.0.contains(&(category, name.to_vec())) || self.0.contains(&(None, name.to_vec()))
    }
}

/// Whether a word in content is a number or another value, and no operator.
fn is_operand(word: &[u8]) -> bool {
    matches!(word, b"true" | b"false" | b"null")
        || word
            .iter()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.'))
}

/// The category of resources that an operator looks names up in.
fn category_of(operator: &[u8]) -> Option<&'static [u8]> {
    Some(match operator {
        b"Do" => b"XObject",
        b"Tf" => b"Font",
        b"gs" => b"ExtGState",
        b"SCN" | b"scn" => b"Pattern",
        b"sh" => b"Shading",
        // `ID` ends the entries of an inline picture.
        b"CS" | b"cs" | b"ID" => b"ColorSpace",
        b"BDC" | b"DP" => b"Properties",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_names_skips_strings_comments_and_inline_images() {
        let content = b"/F1 12 Tf (not /Fake) Tj % /Comment\n<</MCID 0>> BDC /Im#31 Do \
                        BI /W 1 /H 1 ID \x00/Junk EI Q /Last gs";
        let names = scan_names(content);
        let expected: [(&[u8], &[u8]); 6] = [
            (b"Font", b"F1"),
            (b"Properties", b"MCID"),
            (b"XObject", b"Im1"),
            (b"ColorSpace", b"W"),
            (b"ColorSpace", b"H"),
            (b"ExtGState", b"Last"),
        ];
        let expected = expected.map(|(category, name)| (Some(category), name.to_vec()));
        assert_eq!(names.0, BTreeSet::from(expected));
        // The end of a picture does not need white space before it.
        let content = b"BI /W 1 /H 1 /BPC 8 /CS /G ID \x00EI /After gs";
        assert!(scan_names(content).has(b"ExtGState", b"After"));
        // Nothing gets lost when the end is not there.
        let content = b"BI /W 1 /H 1 /CS /Own ID (\x00\x01 /After gs";
        assert!(scan_names(content).has(b"ExtGState", b"After"));
    }

    #[test]
    fn names_count_for_the_resources_their_operator_uses() {
        let names = scan_names(b"/Fm1 Do /F1 -1.5 Tf /Odd nonsense /Late 12");
        assert!(names.has(b"XObject", b"Fm1") && !names.has(b"Font", b"Fm1"));
        assert!(names.has(b"Font", b"F1") && !names.has(b"XObject", b"F1"));
        // Nothing is left out that some viewer might use.
        for category in RESOURCE_CATEGORIES {
            assert!(names.has(category, b"Odd") && names.has(category, b"Late"));
        }
        assert!(!names.has(b"Font", b"F2"));
    }

    #[test]
    fn filters_decode_within_budget() {
        assert_eq!(
            ascii_hex(b"48 65 6C6C6F>", Leftovers::Skip).ok(),
            Some(b"Hello".to_vec())
        );
        assert_eq!(
            ascii85(b"87cURDZ~>", Leftovers::Skip).ok(),
            Some(b"Hello".to_vec())
        );
        assert_eq!(
            run_length(&[2, b'a', b'b', b'c', 254, b'z', 128], Leftovers::Skip).ok(),
            Some(b"abczzz".to_vec())
        );
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).expect("compress");
        encoder.finish().expect("finish")
    }

    fn stream(dict: Dictionary, content: Vec<u8>) -> Stream {
        Stream::new(dict, content)
    }

    fn decoded(stream: &Stream) -> Option<Vec<u8>> {
        decode_bounded(&Document::new(), stream, Leftovers::Skip).ok()
    }

    fn refused(stream: &Stream) -> bool {
        matches!(
            decode_bounded(&Document::new(), stream, Leftovers::Skip),
            Err(DecodeError::Unsupported(_))
        )
    }

    #[test]
    fn damaged_flate_data_is_an_error_not_a_partial_result() {
        let text = b"BT /F1 12 Tf (Hello) Tj ET ".repeat(200);
        let packed = zlib(&text);
        let flate = |content: Vec<u8>| stream(dictionary! { "Filter" => "FlateDecode" }, content);
        assert_eq!(decoded(&flate(packed.clone())), Some(text.clone()));
        assert_eq!(decoded(&flate(Vec::new())), Some(Vec::new()));
        // Viewers ignore the checksum and show what decodes before the data
        // ends, so the re-check reads the same.
        let mut wrong_checksum = packed.clone();
        let last = wrong_checksum.len() - 1;
        wrong_checksum[last] ^= 0xFF;
        assert_eq!(decoded(&flate(wrong_checksum)), Some(text.clone()));
        let cut = flate(packed[..packed.len() - 10].to_vec());
        let partial = decoded(&cut).expect("data that ends early keeps what decoded");
        assert!(text.starts_with(&partial) && !partial.is_empty());
        // Damage is an error: plain bytes, a bad header, a preset
        // dictionary, raw deflate without its header, a bad block.
        let mut bad_block = vec![0x78, 0x9C, 0x00, 0x05, 0x00, 0xFA, 0xFF];
        bad_block.extend_from_slice(b"hello");
        bad_block.push(0x06);
        bad_block.extend_from_slice(b"plain text after the damage");
        for content in [
            b"plain text".to_vec(),
            vec![0x78],
            vec![0x79, 0x9C, 0x00],
            vec![0x78, 0xBB, 0x00, 0x00, 0x00, 0x01],
            packed[2..].to_vec(),
            bad_block,
        ] {
            assert!(refused(&flate(content.clone())), "{content:?}");
        }
    }

    #[test]
    fn damaged_lzw_and_ascii85_data_are_errors() {
        // Nine-bit codes: clear, "A", then a code no entry has yet.
        let codes = [256u16, 65, 400];
        let mut bits = 0u64;
        for code in codes {
            bits = bits << 9 | u64::from(code);
        }
        let packed = (bits << (40 - 27)).to_be_bytes()[3..].to_vec();
        let lzw = stream(dictionary! { "Filter" => "LZWDecode" }, packed);
        assert!(refused(&lzw));
        assert!(matches!(
            ascii85(b"87cUR{DZ~>", Leftovers::Skip),
            Err(DecodeError::Unsupported(_))
        ));
        assert!(matches!(
            ascii85(b"8z7cURDZ~>", Leftovers::Skip),
            Err(DecodeError::Unsupported(_))
        ));
        assert_eq!(
            ascii85(b"87 cU\nRDZ ~>", Leftovers::Skip).ok(),
            Some(b"Hello".to_vec())
        );
    }

    /// `rows` encoded with the PNG predictor `tag` per row.
    fn png_encode(rows: &[&[u8]], pixel_bytes: usize, tags: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut previous = vec![0u8; rows[0].len()];
        for (row, &tag) in rows.iter().zip(tags) {
            out.push(tag);
            for (index, &byte) in row.iter().enumerate() {
                let left = index.checked_sub(pixel_bytes).map_or(0, |at| row[at]);
                let up = previous[index];
                let up_left = index.checked_sub(pixel_bytes).map_or(0, |at| previous[at]);
                out.push(byte.wrapping_sub(match tag {
                    1 => left,
                    2 => up,
                    3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                    4 => paeth(left, up, up_left),
                    _ => 0,
                }));
            }
            previous[..row.len()].copy_from_slice(row);
        }
        out
    }

    #[test]
    fn png_predictors_decode_every_row_filter() {
        // Two RGB pixels per row, so the left neighbour is three bytes back.
        let rows: [&[u8]; 6] = [
            b"Red Gr", b"een Bl", b"ue Yel", b"low Wh", b"ite Bl", b"ack.",
        ];
        let plain: Vec<u8> = rows.concat();
        let predicted = png_encode(&rows, 3, &[0, 1, 2, 3, 4, 4]);
        for filter in ["FlateDecode", "LZWDecode"] {
            let content = if filter == "FlateDecode" {
                zlib(&predicted)
            } else {
                lzw_encode(&predicted)
            };
            let params = dictionary! { "Predictor" => 15, "Colors" => 3, "Columns" => 2 };
            let png = stream(
                dictionary! { "Filter" => filter, "DecodeParms" => params },
                content,
            );
            assert_eq!(decoded(&png).as_deref(), Some(plain.as_slice()), "{filter}");
        }
        let mut bad_tag = predicted.clone();
        bad_tag[7] = 5;
        let bad = stream(
            dictionary! {
                "Filter" => "FlateDecode",
                "DecodeParms" => dictionary! { "Predictor" => 12, "Colors" => 3, "Columns" => 2 },
            },
            zlib(&bad_tag),
        );
        assert!(refused(&bad));
    }

    /// `data` LZW-compressed as PDF writers do it (early change).
    fn lzw_encode(data: &[u8]) -> Vec<u8> {
        let mut encoder = weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8);
        encoder.encode(data).expect("LZW encode")
    }

    /// `data` LZW-compressed with code sizes changed as late as possible
    /// (`/EarlyChange 0`).
    fn lzw_encode_late(data: &[u8]) -> Vec<u8> {
        let mut encoder = weezl::encode::Encoder::new(weezl::BitOrder::Msb, 8);
        encoder.encode(data).expect("LZW encode")
    }

    /// Bytes that rarely repeat, so LZW passes every code size and fills its
    /// table more than once.
    fn varied(length: u32) -> Vec<u8> {
        (0..length)
            .map(|index| (index.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect()
    }

    #[test]
    fn a_predictor_row_longer_than_the_data_is_refused() {
        // A few bytes that claim rows of 100,000,000 bytes: nothing is sized
        // from /Columns before the data is seen, and a first row (its tag
        // byte and its samples) the data cannot hold is refused.
        let claims = |columns: i64, content: Vec<u8>| {
            stream(
                dictionary! {
                    "Filter" => "FlateDecode",
                    "DecodeParms" => dictionary! { "Predictor" => 12, "Columns" => columns },
                },
                content,
            )
        };
        let one_row = zlib(&[2, 1, 2, 3]);
        assert!(refused(&claims(100_000_000, one_row.clone())));
        assert!(refused(&claims(4, one_row.clone())));
        // A row the data holds decodes (Up from the zero row above it).
        assert_eq!(decoded(&claims(3, one_row)), Some(vec![1, 2, 3]));
        // No data, no rows.
        assert_eq!(decoded(&claims(100_000_000, zlib(&[]))), Some(Vec::new()));
    }

    #[test]
    fn lzw_early_change_is_followed_and_must_be_0_or_1() {
        let data = varied(6_000);
        let mut doc = Document::new();
        let zero = doc.add_object(0);
        let lzw = |early_change: Option<Object>, content: Vec<u8>| {
            let mut dict = dictionary! { "Filter" => "LZWDecode" };
            if let Some(value) = early_change {
                dict.set("DecodeParms", dictionary! { "EarlyChange" => value });
            }
            stream(dict, content)
        };
        // /EarlyChange 0, written in place or in an object of its own.
        for value in [Object::Integer(0), Object::Reference(zero)] {
            let label = format!("{value:?}");
            let late = lzw(Some(value), lzw_encode_late(&data));
            assert_eq!(
                decode_bounded(&doc, &late, Leftovers::Skip).ok(),
                Some(data.clone()),
                "{label}"
            );
        }
        // Without it, or null, code sizes change one code early (1).
        for value in [None, Some(Object::Null), Some(Object::Integer(1))] {
            let label = format!("{value:?}");
            let early = lzw(value, lzw_encode(&data));
            assert_eq!(
                decode_bounded(&doc, &early, Leftovers::Skip).ok(),
                Some(data.clone()),
                "{label}"
            );
        }
        // Anything else is refused, never read as the default.
        for value in [
            Object::Integer(2),
            Object::Integer(-1),
            Object::Real(1.0),
            Object::Name(b"One".to_vec()),
            Object::Reference((99, 0)),
        ] {
            let label = format!("{value:?}");
            let early = lzw(Some(value), lzw_encode(&data));
            assert!(
                matches!(
                    decode_bounded(&doc, &early, Leftovers::Skip),
                    Err(DecodeError::Unsupported(_))
                ),
                "{label}"
            );
        }
    }

    /// Streams with each filter whose stored bytes decode to `plain`, each
    /// followed by `after` (white space, or bytes no filter accounts for).
    fn ended_streams(plain: &[u8], after: &[u8]) -> Vec<(&'static str, Stream)> {
        let filtered = |filter: &str, parts: &[&[u8]]| {
            stream(dictionary! { "Filter" => filter }, parts.concat())
        };
        let hex: String = plain.iter().map(|byte| format!("{byte:02X} ")).collect();
        let mut ascii85 = Vec::new();
        for group in plain.chunks(4) {
            let mut word = [0u8; 4];
            word[..group.len()].copy_from_slice(group);
            let mut value = u32::from_be_bytes(word);
            let mut digits = [0u8; 5];
            for digit in digits.iter_mut().rev() {
                *digit = b'!' + (value % 85) as u8;
                value /= 85;
            }
            ascii85.extend_from_slice(&digits[..group.len() + 1]);
        }
        let mut run_length = Vec::new();
        for run in plain.chunks(128) {
            run_length.push((run.len() - 1) as u8);
            run_length.extend_from_slice(run);
        }
        let late = stream(
            dictionary! {
                "Filter" => "LZWDecode",
                "DecodeParms" => dictionary! { "EarlyChange" => 0 },
            },
            [lzw_encode_late(plain).as_slice(), after].concat(),
        );
        vec![
            (
                "ASCIIHex",
                filtered("ASCIIHexDecode", &[hex.as_bytes(), b">", after]),
            ),
            (
                "ASCII85",
                filtered("ASCII85Decode", &[&ascii85, b"~>", after]),
            ),
            (
                "RunLength",
                filtered("RunLengthDecode", &[&run_length, &[128], after]),
            ),
            ("Flate", filtered("FlateDecode", &[&zlib(plain), after])),
            ("LZW", filtered("LZWDecode", &[&lzw_encode(plain), after])),
            ("LZW, /EarlyChange 0", late),
        ]
    }

    /// Decodes `stream` refusing leftover bytes, as the redaction re-check
    /// does.
    fn strictly(stream: &Stream) -> std::result::Result<Vec<u8>, DecodeError> {
        decode_bounded(&Document::new(), stream, Leftovers::Refuse)
    }

    #[test]
    fn white_space_is_all_a_filter_may_leave_over_when_leftovers_are_refused() {
        let short = b"Hello".to_vec();
        // Long enough for every LZW code size and a full code table.
        let long = varied(6_000);
        // LZW codes that name the entry being made.
        let repeated = b"a".repeat(10_000);
        for plain in [&short, &long, &repeated] {
            for after in [b"".as_slice(), b" \t\r\n\x0c\0"] {
                for (label, stream) in ended_streams(plain, after) {
                    assert_eq!(
                        strictly(&stream).ok().as_ref(),
                        Some(plain),
                        "{label} then {after:?}"
                    );
                }
            }
            // Bytes after the end marker: plain, or encoded again.
            for after in [b"X".to_vec(), b"SPY-WORK".to_vec(), zlib(b"SPY-WORK")] {
                for (label, stream) in ended_streams(plain, &after) {
                    assert!(
                        matches!(strictly(&stream), Err(DecodeError::Unsupported(_))),
                        "{label} then {after:?}"
                    );
                    // Viewers skip them, and so does every other reader here.
                    assert_eq!(decoded(&stream).as_ref(), Some(plain), "{label}");
                }
            }
        }
        // ASCIIHex accounts for hex digits and white space before its `>`.
        let hex = |content: &[u8]| stream(dictionary! { "Filter" => "AHx" }, content.to_vec());
        assert_eq!(strictly(&hex(b"48 65\n6C6C6F")).ok(), Some(short.clone()));
        for content in [
            b"48656C6C6F SPY>".as_slice(),
            b"48656C6C6Fx",
            b"4865~6C6C6F>",
        ] {
            assert!(refused_strictly(&hex(content)), "{content:?}");
            assert_eq!(decoded(&hex(content)).as_deref(), Some(b"Hello".as_slice()));
        }
        // An ASCII85 end marker is `~>`; a `~` before anything else is damage.
        let a85 = |content: &[u8]| stream(dictionary! { "Filter" => "A85" }, content.to_vec());
        assert_eq!(strictly(&a85(b"87cURDZ~")).ok(), Some(short.clone()));
        assert!(refused_strictly(&a85(b"87cURDZ~ >")));
        // The Flate checksum is still not checked, and data that ends early
        // still keeps what decoded: neither leaves bytes over.
        let packed = zlib(&long);
        let flate = |content: &[u8]| stream(dictionary! { "Filter" => "Fl" }, content.to_vec());
        let mut wrong_checksum = packed.clone();
        let last = wrong_checksum.len() - 1;
        wrong_checksum[last] ^= 0xFF;
        assert_eq!(strictly(&flate(&wrong_checksum)).ok(), Some(long.clone()));
        let partial = strictly(&flate(&packed[..packed.len() - 10]))
            .ok()
            .expect("data that ends early keeps what decoded");
        assert!(long.starts_with(&partial) && !partial.is_empty());
    }

    fn refused_strictly(stream: &Stream) -> bool {
        matches!(strictly(stream), Err(DecodeError::Unsupported(_)))
    }

    #[test]
    fn tiff_predictors_decode_every_sample_size() {
        let check = |bits: i64, colors: i64, columns: i64, predicted: &[u8], plain: &[u8]| {
            let tiff = stream(
                dictionary! {
                    "Filter" => "FlateDecode",
                    "DecodeParms" => dictionary! {
                        "Predictor" => 2,
                        "BitsPerComponent" => bits,
                        "Colors" => colors,
                        "Columns" => columns,
                    },
                },
                zlib(predicted),
            );
            assert_eq!(decoded(&tiff).as_deref(), Some(plain), "{bits} bits");
        };
        // 8 bits, two colours: each sample adds the one two bytes back.
        check(
            8,
            2,
            3,
            &[10, 20, 1, 2, 3, 4, 5, 6, 1, 1, 1, 1],
            &[10, 20, 11, 22, 14, 26, 5, 6, 6, 7, 7, 8],
        );
        // 16 bits, one colour, big-endian samples.
        check(
            16,
            1,
            2,
            &[0x01, 0x00, 0x00, 0xFF],
            &[0x01, 0x00, 0x01, 0xFF],
        );
        // 4 bits, one colour: 0x1, +0x1, +0xF (wraps to 0x1), +0x2.
        check(4, 1, 4, &[0x11, 0xF2], &[0x12, 0x13]);
        // 1 bit, one colour, rows of 4 samples padded to a byte.
        check(
            1,
            1,
            4,
            &[0b1110_0000, 0b0100_0000],
            &[0b1011_0000, 0b0111_0000],
        );
    }

    #[test]
    fn decode_parameters_follow_their_filter() {
        let text = b"Hello, predictor".to_vec();
        let predicted = png_encode(&[&text[..8], &text[8..]], 1, &[1, 2]);
        let hex: Vec<u8> = zlib(&predicted)
            .iter()
            .flat_map(|byte| format!("{byte:02X}").into_bytes())
            .collect();
        let params = || dictionary! { "Predictor" => 12, "Columns" => 8 };
        let chained = stream(
            dictionary! {
                "Filter" => vec!["ASCIIHexDecode".into(), "FlateDecode".into()],
                "DecodeParms" => vec![Object::Null, params().into()],
            },
            hex.clone(),
        );
        assert_eq!(decoded(&chained), Some(text.clone()));
        // References are followed, from the stream and from inside its arrays.
        let mut doc = Document::new();
        let params_id = doc.add_object(params());
        let flate_id = doc.add_object(Object::Name(b"FlateDecode".to_vec()));
        for dict in [
            dictionary! { "Filter" => flate_id, "DecodeParms" => params_id },
            dictionary! {
                "Filter" => vec![Object::Reference(flate_id)],
                "DecodeParms" => vec![Object::Reference(params_id)],
            },
        ] {
            let label = format!("{dict:?}");
            let referenced = stream(dict, zlib(&predicted));
            assert_eq!(
                decode_bounded(&doc, &referenced, Leftovers::Skip).ok(),
                Some(text.clone()),
                "{label}"
            );
        }
        let refusals = [
            // One dictionary with a predictor for two filters is ambiguous.
            dictionary! {
                "Filter" => vec!["ASCIIHexDecode".into(), "FlateDecode".into()],
                "DecodeParms" => params(),
            },
            // A reference that leads nowhere is malformed, never "no
            // parameters".
            dictionary! { "Filter" => "FlateDecode", "DecodeParms" => (7, 0) },
            dictionary! {
                "Filter" => "FlateDecode",
                "DecodeParms" => dictionary! { "Predictor" => 3, "Columns" => 8 },
            },
            dictionary! {
                "Filter" => "FlateDecode",
                "DecodeParms" => dictionary! { "Predictor" => 12, "BitsPerComponent" => 3 },
            },
            dictionary! {
                "Filter" => "FlateDecode",
                "DecodeParms" => dictionary! { "Predictor" => 12, "Columns" => 0 },
            },
            dictionary! {
                "Filter" => "FlateDecode",
                "DecodeParms" => dictionary! { "Predictor" => 12, "Columns" => 1i64 << 40 },
            },
            dictionary! { "Filter" => (7, 0) },
            dictionary! { "Filter" => "DocYantraUnknown" },
        ];
        for dict in refusals {
            let label = format!("{dict:?}");
            assert!(refused(&stream(dict, zlib(&predicted))), "{label}");
        }
        // Predictor 1 or less is no predictor.
        let none = stream(
            dictionary! {
                "Filter" => "FlateDecode",
                "DecodeParms" => dictionary! { "Predictor" => 1, "Columns" => 8 },
            },
            zlib(&text),
        );
        assert_eq!(decoded(&none), Some(text));
    }

    #[test]
    fn image_codecs_are_recognised_by_the_last_filter() {
        let mut doc = Document::new();
        let dct = doc.add_object(Object::Name(b"DCTDecode".to_vec()));
        let codec = |filter: Object| {
            ends_in_image_codec(
                &doc,
                &stream(dictionary! { "Filter" => filter }, Vec::new()),
            )
        };
        for name in [
            "DCTDecode",
            "DCT",
            "JPXDecode",
            "JBIG2Decode",
            "CCITTFaxDecode",
            "CCF",
        ] {
            assert!(codec(name.into()), "{name}");
        }
        assert!(codec(vec!["FlateDecode".into(), "DCTDecode".into()].into()));
        assert!(codec(dct.into()), "a filter in its own object");
        assert!(codec(vec!["FlateDecode".into(), dct.into()].into()));
        assert!(!codec(
            vec!["DCTDecode".into(), "FlateDecode".into()].into()
        ));
        assert!(!codec("FlateDecode".into()));
        assert!(!codec((99, 0).into()), "a reference that leads nowhere");
        assert!(!ends_in_image_codec(
            &doc,
            &stream(dictionary! {}, Vec::new())
        ));
    }
}
