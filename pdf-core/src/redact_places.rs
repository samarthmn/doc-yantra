//! Compares the letters of a redacted file with those it was made from.
//!
//! Fonts that are written again give strings new codes, on pages without a
//! redaction as well. What stands on a page may not change with them: every
//! letter has to be at its place, and has to mean the same.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};

use lopdf::{Document, Object, ObjectId};

use crate::error::{PdfCoreError, Result};
use crate::page_text::{LetterReader, LoadedPdf};
use crate::pdf_load::load_document;
use crate::redact_fonts::RebuiltFonts;
use crate::redact_ir::{ContentList, Glyph, Item};
use crate::redact_lines::LEAST_GAP;
use crate::redact_pure::unsupported;
use crate::redact_rebuild::references_in;

/// How far a letter may be from its old place, in points. Numbers are written
/// to a hundredth, and a letter can follow others whose widths are rounded.
const PLACE_TOLERANCE: f64 = 0.03;
/// The precision of the stored places, as a part of their size.
const PLACE_PRECISION: f64 = 1e-6;
/// Letters held for all redacted pages.
const MAX_LETTERS: usize = 10_000_000;
/// Bytes that are read to compare the other pages, in both files.
const MAX_COMPARED_WORK: u64 = 4 << 30;

/// A letter: where its pen stands on the page, and what it means.
#[derive(Clone, Copy)]
pub(crate) struct PlacedLetter {
    x: f32,
    y: f32,
    /// Stands for its text; `None` when the font tells none.
    text: Option<u32>,
}

impl PlacedLetter {
    pub(crate) fn new((x, y): (f64, f64), text: Option<&str>) -> Self {
        Self {
            x: x as f32,
            y: y as f32,
            text: text.map(|text| {
                let mut hasher = DefaultHasher::new();
                text.hash(&mut hasher);
                hasher.finish() as u32
            }),
        }
    }
}

/// What the font step did to the strings of a page.
#[derive(Clone, Copy, Default)]
pub(crate) struct PageChange {
    /// Lines were joined, which moves letters a little.
    joined: bool,
    /// Tables have other texts for letters, which the page gave until now.
    retold: bool,
    /// The page has an area, or is a page with one that is listed again.
    redacted: bool,
}

impl PageChange {
    /// How far letters may have moved, in points.
    pub(crate) fn tolerance(&self) -> f64 {
        if self.joined { LEAST_GAP } else { 0.0 }
    }
}

/// The pages whose strings have new codes, by their index. `redacted`: the
/// pages with areas.
pub(crate) fn changed_pages(
    document: &Document,
    fonts: &RebuiltFonts,
    redacted: &BTreeSet<ObjectId>,
) -> Result<BTreeMap<u32, PageChange>> {
    if fonts.streams.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut users: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    let mut found = Vec::new();
    for (id, object) in &document.objects {
        let dict = match object {
            Object::Stream(stream) => &stream.dict,
            Object::Dictionary(dict) => dict,
            other => {
                references_in(other, &mut found, 0)?;
                note_users(&mut users, &mut found, *id);
                continue;
            }
        };
        for (key, value) in dict.iter() {
            // What holds an object does not draw with it.
            if key != b"Parent" {
                references_in(value, &mut found, 0)?;
            }
        }
        note_users(&mut users, &mut found, *id);
    }
    let pages: Vec<ObjectId> = document.get_pages().into_values().collect();
    let known: BTreeSet<ObjectId> = pages.iter().copied().collect();
    let using = |streams: &BTreeSet<ObjectId>| {
        let mut seen: BTreeSet<ObjectId> = streams.clone();
        let mut open: Vec<ObjectId> = streams.iter().copied().collect();
        while let Some(id) = open.pop() {
            // A page may stand in the links of other pages.
            if known.contains(&id) {
                continue;
            }
            for user in users.get(&id).into_iter().flatten() {
                if seen.insert(*user) {
                    open.push(*user);
                }
            }
        }
        seen
    };
    let [changed, joined, retold] = [&fonts.streams, &fonts.joined, &fonts.retold].map(using);
    Ok((0u32..)
        .zip(pages)
        .filter(|(_, page)| changed.contains(page))
        .map(|(index, page)| {
            let change = PageChange {
                joined: joined.contains(&page),
                retold: retold.contains(&page),
                redacted: redacted.contains(&page),
            };
            (index, change)
        })
        .collect())
}

fn note_users(
    users: &mut HashMap<ObjectId, Vec<ObjectId>>,
    found: &mut Vec<ObjectId>,
    user: ObjectId,
) {
    for id in found.drain(..) {
        users.entry(id).or_default().push(user);
    }
}

/// The letters of redacted pages, as they were written.
#[derive(Default)]
pub(crate) struct WrittenLetters(Vec<Vec<PlacedLetter>>);

impl WrittenLetters {
    /// Notes the letters of the next page.
    pub(crate) fn add(&mut self, document: &Document, content: &ContentList) -> Result<()> {
        let letters = letters_of(document, content);
        let held: usize = self.0.iter().map(Vec::len).sum();
        if held + letters.len() > MAX_LETTERS {
            return Err(PdfCoreError::ResourceLimit(
                "the redacted pages have too many letters".to_string(),
            ));
        }
        self.0.push(letters);
        Ok(())
    }

    /// Whether the output has the same letters on the redacted page `index`.
    pub(crate) fn are_in(
        &self,
        index: usize,
        document: &Document,
        content: &ContentList,
        change: Option<&PageChange>,
    ) -> bool {
        let change = change.copied().unwrap_or_default();
        self.0
            .get(index)
            .is_some_and(|letters| same_letters(letters, &letters_of(document, content), change))
    }
}

fn letters_of(document: &Document, content: &ContentList) -> Vec<PlacedLetter> {
    let mut letters = Vec::new();
    collect_letters(document, content, &mut letters);
    letters
}

/// Forms nest only as deep as they are read.
fn collect_letters(document: &Document, content: &ContentList, out: &mut Vec<PlacedLetter>) {
    let place = |glyph: &Glyph| {
        let pen = content.base.point(glyph.pen.0, glyph.pen.1);
        PlacedLetter::new(pen, glyph.text(document))
    };
    for item in &content.items {
        match item {
            Item::Glyph(glyph) => out.push(place(glyph)),
            Item::TextClip(_, glyphs) => out.extend(glyphs.iter().map(place)),
            Item::Form(form) => {
                if let Ok(content) = &form.content {
                    collect_letters(document, content, out);
                }
            }
            Item::Path(_) | Item::Image(_) | Item::Shading(_) => {}
        }
    }
}

fn same_letters(before: &[PlacedLetter], after: &[PlacedLetter], change: PageChange) -> bool {
    let tolerance = PLACE_TOLERANCE + change.tolerance();
    let near = |a: f32, b: f32| {
        let (a, b) = (f64::from(a), f64::from(b));
        (a - b).abs() <= tolerance + a.abs() * PLACE_PRECISION
    };
    before.len() == after.len()
        && before.iter().zip(after).all(|(old, new)| {
            near(old.x, new.x)
                && near(old.y, new.y)
                && (change.retold || old.text.is_none() || old.text == new.text)
        })
}

/// Checks that the changed pages without a redaction have the letters they had
/// in the source. A page that cannot be read there is left alone, because the
/// font step has checked its codes one by one.
pub(crate) fn compare_other_pages(
    source: &[u8],
    output: &LoadedPdf,
    changed: &BTreeMap<u32, PageChange>,
) -> Result<()> {
    let others: Vec<(u32, PageChange)> = changed
        .iter()
        .filter(|(_, change)| !change.redacted)
        .map(|(page, change)| (*page, *change))
        .collect();
    if others.is_empty() {
        return Ok(());
    }
    let source = LoadedPdf::of(load_document(source)?)?;
    let mut work = MAX_COMPARED_WORK;
    let (mut old, mut new) = (LetterReader::new(&source), LetterReader::new(output));
    for (page, change) in others {
        let Ok(before) = old.letters(page, &mut work) else {
            continue;
        };
        let after = new.letters(page, &mut work)?;
        if work == 0 {
            return Err(PdfCoreError::ResourceLimit(
                "the pages of the document have too much to compare".to_string(),
            ));
        }
        if !same_letters(&before, &after, change) {
            return Err(unsupported(
                page,
                "output verification found text that is not as it was",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use lopdf::dictionary;

    use super::*;

    fn letters(places: &[(f64, Option<&str>)]) -> Vec<PlacedLetter> {
        let place = |(x, text): &(f64, Option<&str>)| PlacedLetter::new((*x, 700.0), *text);
        places.iter().map(place).collect()
    }

    #[test]
    fn letters_have_to_stay_and_mean_the_same() {
        let unchanged = PageChange::default();
        let old = letters(&[(10.0, Some("a")), (16.0, None), (20.0, Some("b"))]);
        assert!(same_letters(&old, &old, unchanged));
        // A letter that had no text may get one.
        let new = letters(&[(10.01, Some("a")), (15.99, Some("x")), (20.0, Some("b"))]);
        assert!(same_letters(&old, &new, unchanged));

        assert!(!same_letters(&old, &old[..2], unchanged));
        let lost = letters(&[(10.0, None), (16.0, None), (20.0, Some("b"))]);
        assert!(!same_letters(&old, &lost, unchanged));
        let other = letters(&[(10.0, Some("a")), (16.0, None), (20.0, Some("c"))]);
        assert!(!same_letters(&old, &other, unchanged));
        let retold = PageChange {
            retold: true,
            ..unchanged
        };
        assert!(same_letters(&old, &other, retold));

        let moved = letters(&[(10.0, Some("a")), (16.0, None), (20.11, Some("b"))]);
        assert!(!same_letters(&old, &moved, unchanged));
        let joined = PageChange {
            joined: true,
            ..unchanged
        };
        assert!(same_letters(&old, &moved, joined));
        let far = letters(&[(10.0, Some("a")), (16.0, None), (20.2, Some("b"))]);
        assert!(!same_letters(&old, &far, joined));
    }

    /// Two pages that link to each other. The second draws a form.
    #[test]
    fn a_page_is_changed_when_something_it_draws_is() {
        let mut document = Document::with_version("1.7");
        let [tree, first, second] = [1, 2, 3].map(|number| (number, 0));
        document.max_id = 3;
        let form = document.add_object(lopdf::Stream::new(Default::default(), Vec::new()));
        let kids = vec![first.into(), second.into()];
        document.set_object(
            tree,
            dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2 },
        );
        for (page, other) in [(first, second), (second, first)] {
            let mut dict = dictionary! {
                "Type" => "Page",
                "Parent" => tree,
                "Annots" => vec![dictionary! { "Dest" => vec![other.into()] }.into()],
            };
            if page == second {
                let forms = dictionary! { "X1" => form };
                dict.set("Resources", dictionary! { "XObject" => forms });
            }
            document.set_object(page, dict);
        }
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
        document.trailer.set("Root", catalog);

        let fonts = RebuiltFonts {
            streams: BTreeSet::from([form]),
            ..RebuiltFonts::default()
        };
        let changed = changed_pages(&document, &fonts, &BTreeSet::new()).expect("find the pages");
        let pages: Vec<u32> = changed.keys().copied().collect();
        assert_eq!(pages, [1]);
        assert!(!changed[&1].joined && !changed[&1].retold && !changed[&1].redacted);
    }
}
