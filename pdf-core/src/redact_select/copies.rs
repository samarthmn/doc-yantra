//! Finds copies of removed text on the page that no reader sees there: in
//! replacement texts and descriptions of marked content, and in letters that
//! are invisible, outside a clip or beside the page.
//!
//! A text that only says what its letters show is no such copy, and neither is
//! the recognised text of a picture. What a reader sees stays as it is.

use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;

use super::objects::Action;
use super::{Fate, INVISIBLE, Letter, Lines, Survey};
use crate::error::Result;
use crate::redact_copies::Matcher;
use crate::redact_ir::{ImageItem, Item, MarkedScope};
use crate::redact_shapes::{area_of, has_point};

impl Survey<'_> {
    /// Takes out what repeats the text that `matcher` looks for. Says whether
    /// there was anything.
    pub(super) fn choose_copies(&mut self, matcher: &Matcher, lines: &Lines) -> Result<bool> {
        let in_texts = self.choose_described(matcher)?;
        let in_letters = self.choose_unseen(matcher, lines)?;
        Ok(in_texts || in_letters)
    }

    fn choose_described(&mut self, matcher: &Matcher) -> Result<bool> {
        // By address, with the form each is in.
        let mut found: BTreeMap<usize, (usize, &[u8])> = BTreeMap::new();
        for (form, place) in self.forms.iter().enumerate() {
            for text in &place.content.described {
                if matcher.found_in(text)? {
                    found.insert(Rc::as_ptr(text) as usize, (form, text));
                }
            }
        }
        if found.is_empty() {
            return Ok(false);
        }
        let mut shown: BTreeMap<usize, String> = BTreeMap::new();
        for letter in &self.letters {
            if letter.fate != Fate::Stays || !letter.was_seen() {
                continue;
            }
            for scope in letter.glyph.run.context.marked.iter() {
                let MarkedScope::ActualText(text) = scope else {
                    continue;
                };
                let address = Rc::as_ptr(text) as usize;
                if found.contains_key(&address) {
                    let text = letter.glyph.text(self.document).unwrap_or("");
                    shown.entry(address).or_default().push_str(text);
                }
            }
        }
        found.retain(|address, (_, text)| {
            let shown = shown.get(address).map_or("", String::as_str);
            !has_letters_of(shown, &crate::meta::decode_pdf_text(text))
        });
        for (address, (form, _)) in &found {
            self.replaced.insert(*address);
            self.write_form(*form);
        }
        Ok(!found.is_empty())
    }

    fn choose_unseen(&mut self, matcher: &Matcher, lines: &Lines) -> Result<bool> {
        let is_unseen = |letter: &Letter<'_>| {
            let mode = letter.glyph.run.context.state.text_mode;
            letter.fate == Fate::Stays && (letter.is_unseen() || mode == INVISIBLE)
        };
        let repeats = |survey: &Self, pieces: &[Range<usize>]| -> Result<bool> {
            for text in survey.text_of(&lines.spots, pieces, is_unseen)? {
                if matcher.found_in(text.as_bytes())? {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        if !repeats(self, &lines.pieces)? {
            return Ok(false);
        }
        let mut found = Vec::new();
        for piece in &lines.pieces {
            self.spend(self.letters.len())?;
            if repeats(self, std::slice::from_ref(piece))? {
                let letters = lines.spots[piece.clone()].iter().map(|spot| spot.letter);
                found.extend(letters.filter(|letter| {
                    is_unseen(&self.letters[*letter]) && !self.is_on_picture(*letter)
                }));
            }
        }
        for letter in &found {
            self.letters[*letter].fate = Fate::Hidden;
            let glyph = self.letters[*letter].glyph;
            self.touch(self.letters[*letter].form, &glyph.run.context);
        }
        for index in 0..self.letters.len() {
            if let Some(base) = self.letters[index].base
                && self.letters[base].fate == Fate::Hidden
            {
                self.letters[index].fate = Fate::Hidden;
            }
        }
        Ok(!found.is_empty())
    }

    /// Whether the letter is recognised text of a picture that a reader sees.
    fn is_on_picture(&self, letter: usize) -> bool {
        let letter = self.letters[letter].glyph;
        let [left, right, bottom, top] = area_of(letter.bounds);
        let middle = ((left + right) / 2.0, (bottom + top) / 2.0);
        self.things.iter().any(|thing| {
            matches!(thing.action, Action::Stays)
                && matches!(thing.item, Item::Image(ImageItem { visible: Some(visible), .. })
                    if has_point(area_of(*visible), middle))
        })
    }
}

/// Whether the letters and digits of `text` are among those of `shown`, in any
/// order: letters that run from right to left can be drawn from either end.
fn has_letters_of(shown: &str, text: &str) -> bool {
    let mut left: BTreeMap<char, usize> = BTreeMap::new();
    for letter in shown.chars().flat_map(char::to_lowercase) {
        *left.entry(letter).or_default() += 1;
    }
    text.chars()
        .filter(|letter| letter.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .all(|letter| match left.get_mut(&letter) {
            Some(count) if *count > 0 => {
                *count -= 1;
                true
            }
            _ => false,
        })
}
