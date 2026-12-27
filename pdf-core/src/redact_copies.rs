//! Compares the removed text of a redaction with what stays in the file.
//!
//! [`Matcher`] finds exact copies, which refuse the file. [`Likeness`] finds
//! near ones: written in capitals, percent-encoded, with other punctuation or
//! tags in between, or a single word of the removed text. Not each of them is
//! a copy, so links, form fields and notes with one are reported, and layers
//! get another name.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};

use lopdf::{Dictionary, Document, Object, ObjectId};

use crate::error::{PdfCoreError, Result};
use crate::prune::{Leftovers, decode_bounded};
use crate::redact_document::{MAX_NESTING, resolve, too_deep};
use crate::redact_types::{RedactionObjectKind, RedactionWarning, RedactionWarningCode};

/// Most distinct redacted texts searched for in one output.
const MAX_REDACTED_TEXTS: usize = 100_000;
/// Most bytes of redacted text (all encodings) searched for in one output.
const MAX_REDACTED_TEXT_BYTES: usize = 16 * 1024 * 1024;
/// Longest redacted text searched for, in characters; longer ones are cut.
const MAX_REDACTED_TEXT_CHARS: usize = 1024;
/// Fewest non-space characters a redacted text needs to be searched for.
const MIN_REDACTED_TEXT_CHARS: usize = 4;
/// Bytes of redacted text compared in one search.
const MAX_COMPARED_BYTES: u64 = 4 << 30;
/// Values in links, fields and notes that are read, and bytes of their texts.
const MAX_NOTE_SIZE: usize = 64 * 1024 * 1024;
/// Most parents of a form field that are read.
const MAX_FIELD_DEPTH: usize = 64;

/// A text with more words than this is a sentence: its words in small letters
/// say little.
const FEW_WORDS: usize = 3;
/// Words that say nothing alone.
const COMMON_WORDS: [&str; 42] = [
    "an", "and", "are", "as", "at", "be", "by", "com", "date", "for", "from", "has", "have",
    "html", "http", "https", "in", "is", "it", "mailto", "name", "net", "no", "not", "of", "on",
    "or", "org", "our", "page", "pdf", "that", "the", "this", "to", "was", "we", "with", "www",
    "yes", "you", "your",
];

/// The text that a redaction removed.
#[derive(Debug, Default)]
pub(crate) struct RemovedText {
    /// Visible text, one entry for each unbroken run. No copy may stay.
    pub(crate) shown: Vec<String>,
    /// Text that something hid, and choices of form fields.
    pub(crate) other: Vec<String>,
    /// Some removed letters have no known text.
    pub(crate) unreadable: bool,
    /// The size of all texts that were added.
    size: usize,
}

impl RemovedText {
    pub(crate) fn new(shown: Vec<String>, other: Vec<String>, unreadable: bool) -> Self {
        Self {
            shown,
            other,
            unreadable,
            size: 0,
        }
    }

    pub(crate) fn add(&mut self, more: Self) -> Result<()> {
        let texts = more.shown.iter().chain(&more.other);
        self.size += texts.map(String::len).sum::<usize>();
        check_size(self.size)?;
        self.shown.extend(more.shown);
        self.other.extend(more.other);
        self.unreadable |= more.unreadable;
        Ok(())
    }
}

/// Refuses more redacted text than can be compared. One letter can stand for a
/// long text, so this can be more than the page holds.
pub(crate) fn check_size(bytes: usize) -> Result<()> {
    if bytes > MAX_REDACTED_TEXT_BYTES {
        Err(too_much_text())
    } else {
        Ok(())
    }
}

fn too_much_text() -> PdfCoreError {
    PdfCoreError::Unsupported(
        "redaction removed too much text to re-check the output safely".to_string(),
    )
}

// ---------------------------------------------------------------------------
// Exact copies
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
pub(crate) struct Matcher {
    patterns: Vec<Vec<u8>>,
    by_prefix: HashMap<[u8; 4], Vec<usize>>,
    first_pairs: Vec<u64>,
    /// Bytes that may still be compared.
    left: Cell<u64>,
}

impl Matcher {
    /// Looks for exact copies of these texts.
    pub(crate) fn exact(texts: &[String]) -> Result<Option<Self>> {
        let texts = search_texts(texts)?;
        let pdf_doc: HashMap<char, u8> = (0..=255u8)
            .map(|byte| (crate::meta::pdf_doc_char(byte), byte))
            .collect();
        let mut patterns = BTreeSet::new();
        let mut total = 0usize;
        for text in &texts {
            for form in encodings(text, &pdf_doc) {
                let length = form.len();
                if patterns.insert(form) {
                    total = total.saturating_add(length);
                }
            }
            check_size(total)?;
        }
        Ok(Self::of(patterns))
    }

    /// Looks for `patterns`; those of less than four bytes are left out.
    fn of(patterns: BTreeSet<Vec<u8>>) -> Option<Self> {
        let patterns: Vec<Vec<u8>> = patterns
            .into_iter()
            .filter(|pattern| pattern.len() >= 4)
            .collect();
        if patterns.is_empty() {
            return None;
        }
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
        Some(Self {
            patterns,
            by_prefix,
            first_pairs,
            left: Cell::new(MAX_COMPARED_BYTES),
        })
    }

    pub(crate) fn found_in(&self, haystack: &[u8]) -> Result<bool> {
        if haystack.len() < 4 {
            return Ok(false);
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
            for index in self.by_prefix.get(&prefix).into_iter().flatten() {
                let pattern = &self.patterns[*index];
                let left = self.left.get().checked_sub(pattern.len() as u64);
                self.left.set(left.ok_or_else(too_much_text)?);
                if haystack[start..].starts_with(pattern) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

// ---------------------------------------------------------------------------
// Near copies
// ---------------------------------------------------------------------------

/// What makes a text resemble the removed one.
struct Likeness {
    /// Words that must stand alone: they are part of many others.
    short: HashSet<String>,
    long: Option<Matcher>,
    /// Whole texts without spaces and punctuation.
    phrases: Option<Matcher>,
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// Chinese, Japanese and Korean have no spaces between words.
fn is_east_asian(word: &str) -> bool {
    word.chars().all(|letter| letter >= '\u{2E80}')
}

/// Whether `word` alone can point to the text it was in.
fn says_something(word: &str, few_words: bool) -> bool {
    let letters = word.chars().count();
    if word.chars().all(char::is_numeric) {
        return letters >= 4;
    }
    let small = word.starts_with(char::is_lowercase);
    letters >= 2 && (few_words || !small) && !COMMON_WORDS.contains(&word.to_lowercase().as_str())
}

impl Likeness {
    fn of(removed: &RemovedText) -> Result<Option<Self>> {
        let mut short = HashSet::new();
        let mut long = BTreeSet::new();
        let mut phrases = BTreeSet::new();
        let mut size = 0usize;
        for text in removed.shown.iter().chain(&removed.other) {
            let few_words = words(text).nth(FEW_WORDS).is_none();
            let mut telling = false;
            for word in words(text).filter(|word| says_something(word, few_words)) {
                telling = true;
                size += word.len();
                let small = word.to_lowercase();
                if small.chars().count() >= MIN_REDACTED_TEXT_CHARS || is_east_asian(&small) {
                    long.insert(small.into_bytes());
                } else {
                    short.insert(small);
                }
            }
            let phrase = words(text).collect::<String>().to_lowercase();
            if (telling || !few_words) && phrase.chars().count() >= MIN_REDACTED_TEXT_CHARS {
                size += phrase.len();
                phrases.insert(phrase.into_bytes());
            }
            check_size(size)?;
        }
        let likeness = Self {
            short,
            long: Matcher::of(long),
            phrases: Matcher::of(phrases),
        };
        let nothing =
            likeness.short.is_empty() && likeness.long.is_none() && likeness.phrases.is_none();
        Ok((!nothing).then_some(likeness))
    }

    fn found_in(&self, text: &str) -> Result<bool> {
        let text = percent_decoded(text);
        Ok(self.found_in_words(&text)?
            || (text.contains('<') && self.found_in_words(&without_tags(&text))?))
    }

    fn found_in_words(&self, text: &str) -> Result<bool> {
        let text = text.to_lowercase();
        if words(&text).any(|word| self.short.contains(word)) {
            return Ok(true);
        }
        if let Some(long) = &self.long {
            // A word must not run into the next one.
            let apart: Vec<&str> = words(&text).collect();
            if long.found_in(apart.join("\n").as_bytes())? {
                return Ok(true);
            }
        }
        match &self.phrases {
            Some(phrases) => phrases.found_in(words(&text).collect::<String>().as_bytes()),
            None => Ok(false),
        }
    }
}

/// `text` with `%20` and the like replaced by what they stand for.
fn percent_decoded(text: &str) -> String {
    let digit = |byte: u8| {
        char::from(byte)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if let [b'%', high, low, ..] = bytes[at..]
            && let (Some(high), Some(low)) = (digit(high), digit(low))
        {
            out.push(high << 4 | low);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `text` without `<...>`, so that a word with a tag in it is whole.
fn without_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, tag)) = rest.split_once('<') {
        out.push_str(before);
        match tag.split_once('>') {
            Some((_, after)) => rest = after,
            None => {
                rest = tag;
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A text string. Many programs write UTF-8 where PDFDocEncoding is due.
fn text_of(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => crate::meta::decode_pdf_text(bytes),
    }
}

/// Reads the texts of links, fields and notes until one resembles the removed
/// text.
struct Texts<'a> {
    document: &'a Document,
    likeness: Option<&'a Likeness>,
    /// Objects of the current annotation that were read.
    seen: HashSet<ObjectId>,
    /// What is left of [`MAX_NOTE_SIZE`].
    left: usize,
    /// There was any text at all.
    any: bool,
}

impl Texts<'_> {
    fn spend(&mut self, size: usize) -> Result<()> {
        self.left = self.left.checked_sub(size).ok_or_else(|| {
            PdfCoreError::Unsupported(
                "links, form fields and notes hold too much to compare".to_string(),
            )
        })?;
        Ok(())
    }

    fn text(&mut self, text: &str) -> Result<bool> {
        self.spend(text.len())?;
        self.any |= !text.is_empty();
        match self.likeness {
            Some(likeness) => likeness.found_in(text),
            None => Ok(false),
        }
    }

    fn dict(&mut self, dict: &Dictionary, depth: usize) -> Result<bool> {
        for (key, value) in dict.iter() {
            let skipped = matches!(
                key.as_slice(),
                // Other objects that are read on their own, and appearances,
                // which are page content.
                b"P" | b"Parent" | b"Popup" | b"IRT" | b"Kids" | b"AP" | b"OC"
                // Places, styles, dates and identifiers.
                | b"Dest" | b"D" | b"DA" | b"DS" | b"M" | b"CreationDate" | b"NM"
            );
            if !skipped && self.object(value, key, depth + 1)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn object(&mut self, object: &Object, key: &[u8], depth: usize) -> Result<bool> {
        if depth > MAX_NESTING {
            return Err(too_deep());
        }
        self.spend(1)?;
        if let Object::Reference(id) = object
            && !self.seen.insert(*id)
        {
            return Ok(false);
        }
        // Values of a field, which can be a name for a choice.
        let value = matches!(key, b"V" | b"DV");
        let document = self.document;
        match resolve(document, object) {
            Object::String(bytes, _) => self.text(&text_of(bytes)),
            Object::Name(name) if value => self.text(&text_of(name)),
            Object::Array(items) => {
                for item in items {
                    if self.object(item, key, depth + 1)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Object::Dictionary(dict) => self.dict(dict, depth),
            Object::Stream(stream) if value || matches!(key, b"RC" | b"RV" | b"Contents") => {
                match decode_bounded(document, stream, Leftovers::Skip) {
                    Ok(data) => self.text(&text_of(&data)),
                    Err(_) => Ok(false),
                }
            }
            _ => Ok(false),
        }
    }

    /// An annotation, with the fields that it belongs to if it is `a_field`.
    fn annotation(&mut self, annotation: &Dictionary, a_field: bool) -> Result<bool> {
        self.seen.clear();
        let document = self.document;
        if self.dict(annotation, 0)? {
            return Ok(true);
        }
        let parent = |dict: &Dictionary| {
            let parent = dict.get(b"Parent").ok()?;
            document.dereference(parent).ok()?.1.as_dict().ok().cloned()
        };
        let mut field = a_field.then(|| parent(annotation)).flatten();
        for _ in 0..MAX_FIELD_DEPTH {
            let Some(dict) = field else {
                break;
            };
            if self.dict(&dict, 0)? {
                return Ok(true);
            }
            field = parent(&dict);
        }
        Ok(false)
    }
}

/// The kinds of annotations that are told apart.
const PLACES: [(&str, RedactionObjectKind); 3] = [
    ("a link", RedactionObjectKind::Annotation),
    ("a form field", RedactionObjectKind::Widget),
    ("a note", RedactionObjectKind::Annotation),
];

/// One warning for each page and kind of annotation on it that resembles the
/// removed text; and one for the document when that could not be read and there
/// is something it should have been compared with.
pub(crate) fn near_copy_warnings(
    document: &Document,
    removed: &RemovedText,
) -> Result<Vec<RedactionWarning>> {
    let likeness = Likeness::of(removed)?;
    if likeness.is_none() && !removed.unreadable {
        return Ok(Vec::new());
    }
    let mut warnings = Vec::new();
    let mut texts = Texts {
        document,
        likeness: likeness.as_ref(),
        seen: HashSet::new(),
        left: MAX_NOTE_SIZE,
        any: false,
    };
    for (page_index, page) in (0u32..).zip(document.get_pages().into_values()) {
        let mut found = [false; PLACES.len()];
        let annotations = document
            .get_dictionary(page)
            .ok()
            .and_then(|page| page.get(b"Annots").ok())
            .and_then(|annots| resolve(document, annots).as_array().ok());
        for annotation in annotations.into_iter().flatten() {
            let Ok(annotation) = resolve(document, annotation).as_dict() else {
                continue;
            };
            let place = match annotation.get(b"Subtype").and_then(Object::as_name) {
                Ok(b"Link") => 0,
                Ok(b"Widget") => 1,
                _ => 2,
            };
            if !found[place] {
                found[place] = texts.annotation(annotation, place == 1)?;
            }
        }
        for (found, (place, kind)) in found.into_iter().zip(PLACES) {
            if found {
                warnings.push(RedactionWarning {
                    code: RedactionWarningCode::PossibleCopyKept,
                    page: page_index,
                    kind,
                    message: format!(
                        "page {page_index}: {place} that stays resembles the removed text"
                    ),
                });
            }
        }
    }
    if removed.unreadable && texts.any {
        warnings.push(RedactionWarning {
            code: RedactionWarningCode::PossibleCopyKept,
            page: 0,
            kind: RedactionObjectKind::Document,
            message: "document: some of the removed text could not be read, so links, form fields and notes were not compared with it".to_string(),
        });
    }
    Ok(warnings)
}

// ---------------------------------------------------------------------------
// Layers
// ---------------------------------------------------------------------------

/// Gives layers, and all else that the list of layers names, another name when
/// the name resembles the removed text.
pub(crate) fn rename_layers(document: &mut Document, removed: &RemovedText) -> Result<()> {
    let Some(likeness) = Likeness::of(removed)? else {
        return Ok(());
    };
    let mut pending: Vec<ObjectId> = document
        .objects
        .iter()
        .filter(|(_, object)| is_layer(object))
        .map(|(id, _)| *id)
        .collect();
    let list = document
        .catalog()
        .ok()
        .and_then(|catalog| catalog.get(b"OCProperties").ok())
        .cloned();
    if let Some(mut list) = list {
        rename_in(&mut list, &likeness, &mut pending, 0)?;
        if let Ok(catalog) = document.catalog_mut() {
            catalog.set("OCProperties", list);
        }
    }
    let mut seen = HashSet::new();
    while let Some(id) = pending.pop() {
        let page_or_catalog = |object: &Object| {
            let kind = object.as_dict().and_then(Dictionary::get_type);
            matches!(kind, Ok(b"Page" | b"Pages" | b"Catalog"))
        };
        if seen.insert(id)
            && let Some(object) = document.objects.get_mut(&id)
            && !page_or_catalog(object)
        {
            rename_in(object, &likeness, &mut pending, 0)?;
        }
    }
    Ok(())
}

fn is_layer(object: &Object) -> bool {
    object
        .as_dict()
        .is_ok_and(|dict| dict.has_type(b"OCG") || dict.has_type(b"OCMD"))
}

fn rename_in(
    object: &mut Object,
    likeness: &Likeness,
    pending: &mut Vec<ObjectId>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    match object {
        Object::Reference(id) => pending.push(*id),
        Object::String(bytes, _) => {
            if likeness.found_in(&text_of(bytes))? {
                *object = Object::string_literal("Layer");
            }
        }
        Object::Array(items) => {
            for item in items {
                rename_in(item, likeness, pending, depth + 1)?;
            }
        }
        Object::Dictionary(dict) => {
            for (_, value) in dict.iter_mut() {
                rename_in(value, likeness, pending, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(text: &str) -> Option<Matcher> {
        Matcher::exact(&[text.to_string()]).expect("build matcher")
    }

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
        let matcher = exact("Zürich-7").expect("one text");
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
            assert!(matcher.found_in(&haystack).expect("search"), "{haystack:?}");
        }
        assert!(!matcher.found_in(b"Zurich-7").expect("search"));
        assert!(!matcher.found_in(b"Z").expect("search"));
    }

    #[test]
    fn short_texts_build_no_matcher() {
        assert!(exact("abc").is_none());
    }

    #[test]
    fn near_copies_are_found_and_common_words_are_not() {
        let likeness = |texts: &[&str]| {
            let removed = RemovedText {
                shown: texts.iter().map(|text| text.to_string()).collect(),
                ..RemovedText::default()
            };
            Likeness::of(&removed).expect("compare")
        };
        let name = likeness(&["Priya Sharma", "7401 9385"]).expect("a name");
        for text in [
            "PRIYA",
            "mailto:asharma@example.test",
            "P%72iya",
            "<b>Pri</b>ya",
            "a <",
            "7401-9385",
            "ref9385",
        ] {
            let found = name.found_in(text).expect("compare");
            assert_eq!(found, text != "a <", "{text}");
        }
        assert!(likeness(&["of the", "12", "a"]).is_none());
        let sentence = likeness(&["Send it to him on Monday"]).expect("a sentence");
        assert!(sentence.found_in("see you monday").expect("compare"));
        assert!(!sentence.found_in("to him").expect("compare"));
        assert!(
            sentence
                .found_in("send-it-to-him-on-monday")
                .expect("compare")
        );
        let han = likeness(&["\u{674E}\u{660E}"]).expect("a name");
        assert!(
            han.found_in("\u{81F4}\u{674E}\u{660E}\u{5148}\u{751F}")
                .expect("compare")
        );
    }
}
