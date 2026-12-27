//! Zone 1 — the way every function here opens a PDF.
//!
//! The parser trusts what a file says about its own structure.
//! [`load_document`] first looks at the places where that can lead it in a
//! circle or make it ask for any amount of memory: the cross-reference sections,
//! and the lengths of streams. Such a file is refused before it is parsed, and
//! so is one with a section that cannot be read here, because nothing would be
//! known about it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::str::FromStr;

use lopdf::xref::{Xref, XrefEntry, XrefType, decode_xref_stream};
use lopdf::{Dictionary, Document, LoadOptions, Object, ObjectId, Reader, Stream};

use crate::error::{PdfCoreError, Result};
use crate::prune::is_space;

/// Most bytes of one field of a cross-reference stream.
const WIDEST_FIELD: i64 = 8;
/// Most bits of one row of a cross-reference stream. Memory is taken for a whole
/// row before its data is seen.
const WIDEST_ROW: i64 = 1 << 16;
/// Most streams of which each says how long the one before it is.
const MOST_LENGTHS: usize = 16;
/// Most bytes of the dictionary of a cross-reference table.
const LONGEST_TRAILER: usize = 16 * 1024;

pub(crate) fn load_document(pdf: &[u8]) -> Result<Document> {
    check_structure(pdf)?;
    let options = LoadOptions::with_filter(keep_object);
    Ok(Document::load_mem_with_options(pdf, options)?)
}

/// Leaves out numbers that are larger than any file. The parser adds the length
/// of a stream to its place, and where numbers have 32 bits that must not pass
/// their end.
fn keep_object(id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
    match object {
        Object::Integer(number) if i32::try_from(*number).is_err() => None,
        // The parser keeps its own copy of what does not come from an object
        // stream, and streams never do.
        Object::Stream(_) => Some((id, Object::Null)),
        _ => Some((id, object.clone())),
    }
}

fn damaged(message: &str) -> PdfCoreError {
    PdfCoreError::Lopdf(lopdf::Error::InvalidStream(message.to_string()))
}

fn check_structure(pdf: &[u8]) -> Result<()> {
    // The parser counts from the header.
    let start = pdf.windows(5).position(|bytes| bytes == b"%PDF-");
    let pdf = &pdf[start.unwrap_or(0)..];
    let mut file = File {
        pdf,
        entries: entries_of(pdf)?,
        lengths: BTreeMap::new(),
    };
    let containers: BTreeSet<u32> = file
        .entries
        .entries
        .values()
        .filter_map(|entry| match entry {
            XrefEntry::Compressed { container, .. } => Some(*container),
            _ => None,
        })
        .collect();
    for stream in containers {
        // What is needed to open it must not be in such a stream.
        let last = file.end_of_lengths(stream)?;
        if matches!(file.entries.get(last), Some(XrefEntry::Compressed { .. })) {
            return Err(damaged("an object stream is stored in an object stream"));
        }
    }
    for length in lengths_in(pdf) {
        file.end_of_lengths(length)?;
    }
    Ok(())
}

struct File<'a> {
    pdf: &'a [u8],
    entries: Xref,
    /// What [`length_of_stream`] gave for each place.
    lengths: BTreeMap<u32, Option<(u32, u32)>>,
}

impl File<'_> {
    /// Goes from a stream to the object with its length, and on if that is a
    /// stream too. Gives the last one.
    fn end_of_lengths(&mut self, mut id: u32) -> Result<u32> {
        for _ in 0..MOST_LENGTHS {
            let Some(XrefEntry::Normal { offset, .. }) = self.entries.get(id) else {
                return Ok(id);
            };
            let length = self
                .lengths
                .entry(*offset)
                .or_insert_with(|| length_of_stream(self.pdf, *offset as usize));
            match length {
                Some((number, length)) if *number == id => id = *length,
                // The parser leaves out an object with another number.
                _ => return Ok(id),
            }
        }
        Err(damaged("the length of a stream is no number"))
    }
}

/// Reads the cross-reference sections in the order of the parser.
fn entries_of(pdf: &[u8]) -> Result<Xref> {
    let first = first_section(pdf).ok_or_else(|| damaged("the last section has no place"))?;
    let (mut entries, trailer) = read_section(pdf, first)?;
    let mut hybrid = Some(&trailer);
    let mut previous = offset_in(pdf, &trailer, b"Prev")?;
    let mut seen = HashSet::new();
    while let Some(offset) = previous.filter(|offset| seen.insert(*offset)) {
        let (older, trailer) = read_section(pdf, offset)?;
        entries.merge(older);
        if let Some(first) = hybrid.take()
            && let Some(offset) = offset_in(pdf, first, b"XRefStm")?
        {
            entries.merge(read_section(pdf, offset)?.0);
        }
        previous = offset_in(pdf, &trailer, b"Prev")?;
    }
    Ok(entries)
}

/// The objects that are named as the length of something, anywhere in the file.
fn lengths_in(pdf: &[u8]) -> BTreeSet<u32> {
    let mut found = BTreeSet::new();
    let mut rest = Words::new(pdf, 0);
    let mut offset = 0;
    while let Some(slash) = pdf[offset..].iter().position(|byte| *byte == b'/') {
        offset += slash + 1;
        if let Some(end) = end_of_name(pdf, offset, b"Length") {
            rest.offset = end;
            found.extend(rest.reference());
        }
    }
    found
}

fn offset_in(pdf: &[u8], trailer: &Dictionary, key: &[u8]) -> Result<Option<usize>> {
    let Some(offset) = trailer.get(key).ok().and_then(|value| value.as_i64().ok()) else {
        return Ok(None);
    };
    match usize::try_from(offset) {
        Ok(offset) if offset <= pdf.len() => Ok(Some(offset)),
        _ => Err(damaged("a section is outside the file")),
    }
}

/// The offset behind the last `startxref` before the last end of the file.
fn first_section(pdf: &[u8]) -> Option<usize> {
    let last = |pdf: &[u8], word: &[u8]| pdf.windows(word.len()).rposition(|bytes| bytes == word);
    let word = b"startxref";
    let before = &pdf[..last(pdf, b"%%EOF")?];
    let mut rest = Words::new(before, last(before, word)? + word.len());
    rest.skip_space();
    rest.take(b"+");
    rest.number().filter(|offset| *offset <= pdf.len())
}

/// Reads the section at `offset` with its trailer.
fn read_section(pdf: &[u8], offset: usize) -> Result<(Xref, Dictionary)> {
    let unreadable = || damaged("a cross-reference section cannot be read");
    if pdf[offset..].starts_with(b"xref") {
        return read_table(pdf, offset).ok_or_else(unreadable);
    }
    let Some(Object::Stream(stream)) = object_at(pdf, offset) else {
        return Err(unreadable());
    };
    let numbers = |key: &[u8]| numbers_in(&stream, key);
    if let Some(widths) = numbers(b"W") {
        let mut widths = widths.iter().take(3);
        // Entries without bytes would never end.
        if widths.clone().any(|width| *width > WIDEST_FIELD) || widths.all(|width| *width <= 0) {
            return Err(damaged("a cross-reference stream has unusable fields"));
        }
    }
    if let Ok(parms) = stream.dict.get(b"DecodeParms").and_then(Object::as_dict) {
        let number = |key: &[u8]| parms.get(key).and_then(Object::as_i64).unwrap_or(1).max(1);
        let row = number(b"Columns")
            .saturating_mul(number(b"Colors"))
            .saturating_mul(number(b"BitsPerComponent"));
        if row > WIDEST_ROW {
            return Err(damaged("a cross-reference stream has unusable rows"));
        }
    }
    let is_number = |number: &i64| u32::try_from(*number).is_ok();
    if numbers(b"Index").is_some_and(|index| !index.iter().all(is_number)) {
        return Err(damaged("a cross-reference stream has unusable numbers"));
    }
    Ok(decode_xref_stream(stream)?)
}

fn numbers_in(stream: &Stream, key: &[u8]) -> Option<Vec<i64>> {
    let array = stream.dict.get(key).ok()?.as_array().ok()?;
    array.iter().map(|number| number.as_i64().ok()).collect()
}

/// Reads a table as strictly as the parser does.
fn read_table(pdf: &[u8], offset: usize) -> Option<(Xref, Dictionary)> {
    let mut entries = Xref::new(0, XrefType::CrossReferenceTable);
    let mut rest = Words::new(pdf, offset);
    rest.take(b"xref").then_some(())?;
    rest.end_of_line()?;
    let mut end = None;
    while let Some(first) = rest.start_of_part() {
        let mut id: u32 = first;
        while let Some((offset, generation, is_used)) = rest.entry() {
            if is_used && let Ok(generation) = u16::try_from(generation) {
                entries.insert(id, XrefEntry::Normal { offset, generation });
            }
            id = id.checked_add(1)?;
        }
        end = Some(rest.offset);
    }
    rest.offset = end?;
    rest.skip_space();
    rest.take(b"trailer").then_some(())?;
    let rest = &pdf[rest.offset..];
    let rest = &rest[..rest.len().min(LONGEST_TRAILER)];
    match object_at(&[b"1 0 obj\n", rest].concat(), 0)? {
        Object::Dictionary(trailer) => Some((entries, trailer)),
        // The word behind the dictionary says nothing to the parser.
        Object::Stream(stream) => Some((entries, stream.dict)),
        _ => None,
    }
}

/// The number of the object that starts at `offset`.
fn header_at(pdf: &[u8], offset: usize) -> Option<ObjectId> {
    let mut rest = Words::new(pdf, offset);
    let id = (rest.number()?, rest.number()?);
    rest.skip_space();
    rest.take(b"obj").then_some(id)
}

/// The object at `offset`, read by the parser as if it were the only one.
fn object_at(pdf: &[u8], offset: usize) -> Option<Object> {
    let id = header_at(pdf, offset)?;
    let mut document = Document::new();
    let place = XrefEntry::Normal {
        offset: u32::try_from(offset).ok()?,
        generation: id.1,
    };
    document.reference_table.insert(id.0, place);
    let reader = Reader {
        buffer: pdf,
        document,
        encryption_state: None,
        raw_objects: BTreeMap::new(),
        password: None,
        strict: false,
    };
    reader.get_object(id, &mut HashSet::new()).ok()
}

/// The number of the stream at `offset` and the object that says how long it is,
/// if one does.
fn length_of_stream(pdf: &[u8], offset: usize) -> Option<(u32, u32)> {
    let number = header_at(pdf, offset)?.0;
    let Object::Stream(stream) = object_at(pdf, offset)? else {
        return None;
    };
    let length = stream.dict.get(b"Length").ok()?.as_reference().ok()?;
    Some((number, length.0))
}

/// Where the name at `offset` ends if it starts with `name`, written with or
/// without `#` codes.
fn end_of_name(pdf: &[u8], mut offset: usize, name: &[u8]) -> Option<usize> {
    for wanted in name {
        if pdf.get(offset)? == wanted {
            offset += 1;
            continue;
        }
        let code = std::str::from_utf8(pdf.get(offset..offset + 3)?).ok()?;
        let code = u8::from_str_radix(code.strip_prefix('#')?, 16).ok()?;
        if code != *wanted {
            return None;
        }
        offset += 3;
    }
    Some(offset)
}

/// Goes over numbers and words with space and comments between them.
struct Words<'a> {
    pdf: &'a [u8],
    offset: usize,
    /// Where the last comment starts and ends.
    comment: (usize, usize),
}

impl<'a> Words<'a> {
    fn new(pdf: &'a [u8], offset: usize) -> Self {
        let comment = (0, 0);
        Self {
            pdf,
            offset,
            comment,
        }
    }

    fn skip_space(&mut self) {
        while let Some(byte) = self.pdf.get(self.offset) {
            if *byte == b'%' {
                if !(self.comment.0..self.comment.1).contains(&self.offset) {
                    let line = self.pdf[self.offset..].iter();
                    let end = line.take_while(|byte| !matches!(byte, b'\r' | b'\n'));
                    self.comment = (self.offset, self.offset + end.count());
                }
                self.offset = self.comment.1;
            } else if is_space(*byte) {
                self.offset += 1;
            } else {
                return;
            }
        }
    }

    fn take(&mut self, word: &[u8]) -> bool {
        let found = self
            .pdf
            .get(self.offset..)
            .is_some_and(|rest| rest.starts_with(word));
        self.offset += if found { word.len() } else { 0 };
        found
    }

    fn number<N: FromStr>(&mut self) -> Option<N> {
        self.skip_space();
        self.digits()
    }

    fn digits<N: FromStr>(&mut self) -> Option<N> {
        let start = self.offset;
        while self.pdf.get(self.offset).is_some_and(u8::is_ascii_digit) {
            self.offset += 1;
        }
        let digits = self.pdf.get(start..self.offset)?;
        std::str::from_utf8(digits).ok()?.parse().ok()
    }

    /// The object that a reference names.
    fn reference(&mut self) -> Option<u32> {
        let id = self.number()?;
        self.number::<u16>()?;
        self.skip_space();
        self.take(b"R").then_some(id)
    }

    /// The first object of a part of a table.
    fn start_of_part(&mut self) -> Option<u32> {
        let first = self.digits()?;
        self.take(b" ").then_some(())?;
        self.digits::<u32>()?;
        self.end_of_line()?;
        Some(first)
    }

    /// An entry of a table: a place, a generation, and whether it is used. Stays
    /// where it is if there is none.
    fn entry(&mut self) -> Option<(u32, u32, bool)> {
        let start = self.offset;
        let entry = self.next_entry();
        if entry.is_none() {
            self.offset = start;
        }
        entry
    }

    fn next_entry(&mut self) -> Option<(u32, u32, bool)> {
        let place = self.digits()?;
        self.take(b" ").then_some(())?;
        let generation = self.digits()?;
        let is_used = self.take(b" n");
        (is_used || self.take(b" f")).then_some(())?;
        let ends = [b" \r", b" \n", b"\r\n"];
        ends.into_iter().any(|end| self.take(end)).then_some(())?;
        Some((place, generation, is_used))
    }

    fn end_of_line(&mut self) -> Option<()> {
        self.take(b" ");
        let ends: [&[u8]; 3] = [b"\r\n", b"\n", b"\r"];
        ends.into_iter().any(|end| self.take(end)).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file of one page. Its cross-reference stream has the fields `widths` and
    /// these entries beside those of the objects.
    fn file(length: &str, objects: &[&str], widths: &str, more: &[(u32, u32)]) -> Vec<u8> {
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut entries = vec![[0u8; 7]; 61];
        let page = "<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 4 0 R>>";
        let content = format!("<</Length {length}>>stream\n0 0 9 9 re f\nendstream");
        let basic = [
            "<</Type/Catalog/Pages 2 0 R>>",
            "<</Type/Pages/Kids[3 0 R]/Count 1>>",
            page,
            &content,
        ];
        for (id, object) in (1u32..).zip(basic.iter().chain(objects)) {
            let place = (pdf.len() as u32).to_be_bytes();
            entries[id as usize][0] = 1;
            entries[id as usize][1..5].copy_from_slice(&place);
            pdf.extend(format!("{id} 0 obj\n{object}\nendobj\n").bytes());
        }
        for (id, container) in more {
            entries[*id as usize][0] = 2;
            entries[*id as usize][1..5].copy_from_slice(&container.to_be_bytes());
        }
        let start = pdf.len();
        let data = entries.concat();
        let head = format!(
            "60 0 obj\n<</Type/XRef/W[{widths}]/Size 61/Root 1 0 R/Length {}>>stream\n",
            data.len()
        );
        pdf.extend(head.bytes());
        pdf.extend(data);
        pdf.extend(format!("\nendstream\nendobj\nstartxref\n{start}\n%%EOF\n").bytes());
        pdf
    }

    const WIDTHS: &str = "1 4 2";
    /// Holds object 9, the number 12.
    const OBJECTS: &str = "<</Type/ObjStm/N 1/First 4/Length 6>>stream\n9 0 12\nendstream";

    fn check(pdf: &[u8]) -> std::result::Result<usize, String> {
        load_document(pdf)
            .map(|document| document.get_pages().len())
            .map_err(|error| error.stable_code().to_string())
    }

    #[test]
    fn ordinary_lengths_and_object_streams_are_read() {
        assert_eq!(check(&file("12", &[], WIDTHS, &[])), Ok(1));
        assert_eq!(check(&file("5 0 R", &["12"], WIDTHS, &[])), Ok(1));
        assert_eq!(check(&file("9 0 R", &[OBJECTS], WIDTHS, &[(9, 5)])), Ok(1));
    }

    #[test]
    fn a_file_that_leads_in_a_circle_is_refused() {
        let refused = Err("malformed_container".to_string());
        // A stream that is stored in itself, or in one that is stored in it.
        assert_eq!(check(&file("9 0 R", &[], WIDTHS, &[(9, 9)])), refused);
        let two = [(9, 10), (10, 9)];
        assert_eq!(check(&file("9 0 R", &[], WIDTHS, &two)), refused);
        // A stream that holds its own length, also by way of another stream.
        let own = OBJECTS.replace("Length 6", "Length 9 0 R");
        assert_eq!(check(&file("9 0 R", &[&own], WIDTHS, &[(9, 5)])), refused);
        let own = OBJECTS.replace("/Length 6", "/#4Cength%\n9 0%\nR");
        assert_eq!(check(&file("9 0 R", &[&own], WIDTHS, &[(9, 5)])), refused);
        let first = OBJECTS.replace("Length 6", "Length 6 0 R");
        let second = "<</Length 9 0 R>>stream\nendstream";
        let objects = [first.as_str(), second];
        assert_eq!(check(&file("9 0 R", &objects, WIDTHS, &[(9, 5)])), refused);
        // Streams that all are the length of the one before.
        let chain: Vec<String> = (6..50)
            .map(|next| format!("<</Length {next} 0 R>>stream\nendstream"))
            .collect();
        let chain: Vec<&str> = chain.iter().map(String::as_str).collect();
        assert_eq!(check(&file("5 0 R", &chain, WIDTHS, &[])), refused);
    }

    /// `pdf` with a last section that is a table and has `before` in front of its
    /// trailer and `behind` after it.
    fn with_table(mut pdf: Vec<u8>, before: &str, behind: &str) -> Vec<u8> {
        let word = pdf.windows(9).rposition(|bytes| bytes == b"startxref");
        let mut rest = Words::new(&pdf, word.expect("a place") + 9);
        let previous: usize = rest.number().expect("the last section");
        let start = pdf.len();
        let table = format!(
            "xref\n0 1\n0000000000 65535 f \n{before}trailer\n\
             <</Size 61/Info<</Prev 1>>/Prev {previous}/Root 1 0 R>>\n\
             {behind}startxref\n{start}\n%%EOF\n"
        );
        pdf.extend(table.bytes());
        pdf
    }

    #[test]
    fn a_circle_is_seen_whatever_stands_around_it() {
        let refused = Err("malformed_container".to_string());
        let own = |dictionary: &str| {
            let stream = OBJECTS.replace("/Length 6", dictionary);
            file("9 0 R", &[&stream], WIDTHS, &[(9, 5)])
        };
        // Other lengths and references in the same dictionary.
        for dictionary in [
            "/Length 9 0 R/P<</Length 8 0 R>>",
            "/P<</Length 8 0 R>>/Length 9 0 R",
            "/Q[8 0 R5]/Length 9 0 R",
            "/Q[(R) /R 8 0 R]/Length 8 0 R/Length 9 0 R",
        ] {
            assert_eq!(check(&own(dictionary)), refused, "{dictionary}");
        }
        // A last section that the parser reads in its own way.
        let ring = own("/Length 9 0 R");
        assert_eq!(check(&with_table(ring.clone(), "", "stream\n")), refused);
        let last = "4294967295 1\n0000000000 65535 f \n";
        assert_eq!(check(&with_table(ring, last, "")), refused);
        let good = file("12", &[], WIDTHS, &[]);
        assert_eq!(check(&with_table(good.clone(), "", "")), Ok(1));
        assert_eq!(check(&with_table(good, "", "stream\n")), Ok(1));
    }

    /// Every number leads to the object before it here, so a stream with its
    /// length behind it seems to be its own length.
    #[test]
    fn a_table_that_starts_at_one_is_read() {
        let mut pdf = file("5 0 R", &["12"], WIDTHS, &[]);
        let place = |pdf: &[u8], word: &str| {
            let word = word.as_bytes();
            pdf.windows(word.len()).position(|bytes| bytes == word)
        };
        pdf.truncate(place(&pdf, "60 0 obj").expect("the section"));
        let mut table = "xref\n1 6\n0000000000 65535 f \n".to_string();
        for id in 1..=5 {
            let offset = place(&pdf, &format!("{id} 0 obj")).expect("an object");
            table += &format!("{offset:010} 00000 n \n");
        }
        let start = pdf.len();
        table += &format!("trailer\n<</Size 6/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n");
        pdf.extend(table.bytes());
        assert_eq!(check(&pdf), Ok(1));
        let document = load_document(&pdf).expect("a document");
        let content = document.get_object((4, 0)).expect("the content");
        let content = content.as_stream().expect("a stream");
        assert_eq!(content.content, b"0 0 9 9 re f");
        // An object with the wanted number still leads on.
        let ring = file(
            "5 0 R",
            &["<</Length 5 0 R>>stream\nendstream"],
            WIDTHS,
            &[],
        );
        assert_eq!(check(&ring), Err("malformed_container".to_string()));
    }

    #[test]
    fn a_number_larger_than_any_file_is_no_length() {
        for number in ["4294967290", "4294967295", "-1", "99999999999"] {
            let pdf = file("5 0 R", &[number], WIDTHS, &[]);
            assert_eq!(check(&pdf), Ok(1), "{number}");
        }
        let document = load_document(&file("12", &["4294967290", "12"], WIDTHS, &[]));
        let document = document.expect("a document");
        assert!(!document.objects.contains_key(&(5, 0)));
        assert!(document.objects.contains_key(&(6, 0)));
    }

    #[test]
    fn long_comments_and_many_sections_take_little_time() {
        let start = std::time::Instant::now();
        let comments = format!(
            "<</Length 1000000>>stream\n{}\nendstream",
            "/Length%".repeat(125_000)
        );
        assert_eq!(check(&file("12", &[&comments], WIDTHS, &[])), Ok(1));
        let mut pdf = file("12", &[], WIDTHS, &[]);
        let word = pdf.windows(9).rposition(|bytes| bytes == b"startxref");
        let word = word.expect("a place");
        let mut previous: usize = Words::new(&pdf, word + 9).number().expect("a number");
        pdf.truncate(word);
        for _ in 0..20_000 {
            let start = pdf.len();
            let table = format!(
                "xref\n0 1\n0000000000 65535 f \n\
                 trailer<</Size 61/Root 1 0 R/Prev {previous}>>\n"
            );
            pdf.extend(table.bytes());
            previous = start;
        }
        pdf.extend(format!("startxref\n{previous}\n%%EOF\n").bytes());
        assert_eq!(check(&pdf), Ok(1));
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    }

    /// The table of every file here must be the one the parser ends up with.
    #[test]
    fn sections_are_read_as_the_parser_does() {
        let mut folders = vec![std::path::PathBuf::from("../tests/fixtures")];
        let mut read = 0;
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                if path.extension().is_none_or(|end| end != "pdf") {
                    continue;
                }
                let pdf = std::fs::read(&path).expect("a fixture");
                let start = pdf.windows(5).position(|bytes| bytes == b"%PDF-");
                let entries = entries_of(&pdf[start.unwrap_or(0)..]);
                let Ok(document) = Document::load_mem(&pdf) else {
                    continue;
                };
                let entries = entries.unwrap_or_else(|error| panic!("{path:?}: {error}"));
                let texts = [&entries.entries, &document.reference_table.entries]
                    .map(|entries| format!("{entries:?}"));
                assert_eq!(texts[0], texts[1], "{path:?}");
                assert!(check_structure(&pdf).is_ok(), "{path:?}");
                read += 1;
            }
        }
        println!("{read} files");
    }

    #[test]
    fn unusable_fields_of_a_cross_reference_stream_are_refused() {
        let refused = Err("malformed_container".to_string());
        for widths in ["1 4294967295 2", "9999999999999 4 2", "0 0 0", "1 -4 2"] {
            assert_eq!(check(&file("12", &[], widths, &[])), refused, "{widths}");
        }
    }

    #[test]
    fn unusable_rows_of_a_cross_reference_stream_are_refused() {
        let pdf = file("12", &[], WIDTHS, &[]);
        let place = pdf
            .windows(3)
            .position(|bytes| bytes == b"/W[")
            .expect("the fields");
        for (columns, is_usable) in [(7, true), (2_000_000_000, false), (i64::MAX, false)] {
            let mut pdf = pdf.clone();
            let parms = format!("/DecodeParms<</Colors 1/Columns {columns}>>");
            pdf.splice(place..place, parms.bytes());
            assert_eq!(check(&pdf).is_ok(), is_usable, "{columns}");
        }
    }

    #[test]
    fn sections_before_the_last_one_are_read_too() {
        let mut pdf = file("9 0 R", &[], WIDTHS, &[(9, 9)]);
        let previous = pdf
            .windows(8)
            .position(|bytes| bytes == b"60 0 obj")
            .expect("the first section");
        let start = pdf.len();
        pdf.extend(
            format!(
                "xref\n0 1\n0000000000 65535 f \ntrailer\n\
                 <</Size 61/Info<</Prev 1>>/Prev {previous}/Root 1 0 R>>\n\
                 startxref\n{start}\n%%EOF\n"
            )
            .bytes(),
        );
        assert_eq!(check(&pdf), Err("malformed_container".to_string()));
    }
}
