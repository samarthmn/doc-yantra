//! Where a phrase is on its page.
//!
//! The search runs over the text [`crate::page_text::page_text`] returns, so
//! only visible letters count. Page and phrase are folded the same way first:
//! accents apart from their letter, ligatures, curly quotes and dashes as
//! their plain forms, any run of white space as one space. Each folded
//! character keeps the letter it came from, which gives the place on the page.

use std::collections::BTreeSet;
use std::ops::Range;

use unicode_normalization::char::{
    canonical_combining_class, decompose_canonical, decompose_compatible, is_combining_mark,
};

use crate::error::{PdfCoreError, Result};
use crate::page_images::{PercentRegion, PointRect, points_to_percent};
use crate::page_reason::PageReadReason;
use crate::page_text::{PageGeometry, PageScan, ScannedGlyph};
use crate::redact_ir::round;
use crate::redact_pure::{TextLine, intersect_box, union_box};
use crate::redact_types::BoxPts;

/// Most phrases one call looks for.
pub const MAX_PHRASES_PER_CALL: usize = 200;
/// Most characters one phrase may have.
pub const MAX_PHRASE_CHARS: usize = 500;
/// Most lines one call returns for all its phrases together.
pub const MAX_PHRASE_LINES_PER_CALL: usize = 2_000;

/// How far the strip stays inside both ends of the phrase: this many points, but
/// not more than this share of the font size and of its own length.
const STRIP_INSET: f64 = 1.1;
const STRIP_INSET_SIZES: f64 = 0.1;
const STRIP_INSET_SHARE: f64 = 0.4;
/// A gap wider than this many font sizes starts a new area on the same line,
/// so that no area spans a gutter between columns.
const LINE_GAP: f64 = 3.0;
/// Smallest side of an area, in percent of the page.
const MIN_PERCENT: f64 = 0.001;

/// One phrase to look for on one page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhraseQuery {
    /// Zero-based page index; must be among the pages read.
    pub page_index: u32,
    pub text: String,
}

/// The part of a found phrase on one line, in percent of the displayed page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhraseLine {
    /// The full letters, for showing.
    pub area: PercentRegion,
    /// A strip through the letters: redacting it removes only the phrase.
    pub redact_area: PercentRegion,
}

/// One place where a phrase is.
#[derive(Debug, Clone, PartialEq)]
pub struct PhrasePlace {
    /// One entry for each line it runs over, in reading order.
    pub lines: Vec<PhraseLine>,
}

/// The places of one phrase.
#[derive(Debug, Clone, PartialEq)]
pub struct PhraseResult {
    /// Position of the query in `PageTextOptions::phrases`.
    pub index: usize,
    /// Zero-based page index.
    pub page_index: u32,
    /// The page's reason.
    pub reason: Option<PageReadReason>,
    /// Empty when the phrase is not on the page, or is hidden.
    pub places: Vec<PhrasePlace>,
}

/// Refuses too many phrases, an empty or too long one, and pages not read.
pub(crate) fn validate_phrases(phrases: &[PhraseQuery], selected: &BTreeSet<u32>) -> Result<()> {
    if phrases.len() > MAX_PHRASES_PER_CALL {
        return Err(PdfCoreError::ResourceLimit(format!(
            "{} phrases exceed the limit of {MAX_PHRASES_PER_CALL}",
            phrases.len()
        )));
    }
    for (index, phrase) in phrases.iter().enumerate() {
        if !selected.contains(&phrase.page_index) {
            return Err(PdfCoreError::InvalidInput(format!(
                "phrases[{index}] names page {} which is not among the pages read",
                phrase.page_index
            )));
        }
        if phrase.text.chars().nth(MAX_PHRASE_CHARS).is_some() {
            return Err(PdfCoreError::InvalidInput(format!(
                "phrases[{index}] is longer than {MAX_PHRASE_CHARS} characters"
            )));
        }
        if FoldedText::new(&phrase.text, &[]).chars.is_empty() {
            return Err(PdfCoreError::InvalidInput(format!(
                "phrases[{index}] is empty"
            )));
        }
    }
    Ok(())
}

/// One page, prepared for any number of phrases.
pub(crate) struct PhraseSearch<'a> {
    scan: &'a PageScan,
    text: FoldedText,
}

impl<'a> PhraseSearch<'a> {
    pub(crate) fn new(scan: &'a PageScan) -> Result<Self> {
        let page = scan.text_letters()?;
        Ok(Self {
            scan,
            text: FoldedText::new(&page.text, &page.letters),
        })
    }

    /// All places of `phrase`, left to right, none overlapping another.
    /// `lines_left` is what the call may still return; going past it is a
    /// resource limit.
    pub(crate) fn find(&self, phrase: &str, lines_left: &mut usize) -> Result<Vec<PhrasePlace>> {
        let mut places = Vec::new();
        let Some(mut matcher) = Matcher::new(FoldedText::new(phrase, &[]).chars) else {
            return Ok(places);
        };
        let mut from = 0;
        while let Some(found) = matcher.next_match(&self.text, from) {
            from = found.end;
            let lines = self.lines(found, lines_left)?;
            if !lines.is_empty() {
                places.push(PhrasePlace { lines });
            }
        }
        Ok(places)
    }

    /// The areas of one match, line by line.
    fn lines(&self, found: Range<usize>, lines_left: &mut usize) -> Result<Vec<PhraseLine>> {
        let page = self.scan.geometry.bounds();
        let mut lines = Vec::new();
        let mut run: Vec<Letter<'_>> = Vec::new();
        let mut last = NO_LETTER;
        for position in found {
            if self.text.has(position, LINE_BREAK) {
                self.close_line(&mut run, lines_left, &mut lines)?;
                last = NO_LETTER;
                continue;
            }
            let index = self.text.letters[position];
            if index == NO_LETTER || index == last {
                continue;
            }
            last = index;
            let Some(glyph) = self.scan.glyphs.get(index as usize) else {
                continue;
            };
            let Some(bounds) = intersect_box(glyph.bounds, page) else {
                continue;
            };
            let letter = Letter {
                glyph,
                line: self.scan.line_of(glyph),
                bounds,
            };
            if let Some(last) = run.last()
                && gap(last, &letter) > LINE_GAP * letter.line.em
            {
                self.close_line(&mut run, lines_left, &mut lines)?;
            }
            run.push(letter);
        }
        self.close_line(&mut run, lines_left, &mut lines)?;
        Ok(lines)
    }

    /// Turns the letters collected so far into one entry and forgets them.
    fn close_line(
        &self,
        run: &mut Vec<Letter<'_>>,
        lines_left: &mut usize,
        lines: &mut Vec<PhraseLine>,
    ) -> Result<()> {
        let Some(area) = run
            .iter()
            .map(|letter| letter.bounds)
            .reduce(union_box)
            .map(Rect::from)
        else {
            return Ok(());
        };
        *lines_left = lines_left.checked_sub(1).ok_or_else(|| {
            PdfCoreError::ResourceLimit(format!(
                "the phrases are on more than {MAX_PHRASE_LINES_PER_CALL} lines; ask for fewer phrases"
            ))
        })?;
        let geometry = &self.scan.geometry;
        lines.push(PhraseLine {
            area: area.percent(geometry)?,
            redact_area: redact_strip(run).unwrap_or(area).percent(geometry)?,
        });
        run.clear();
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Folding
// ---------------------------------------------------------------------------

/// A folded character without a letter, such as a space.
const NO_LETTER: u32 = u32::MAX;

/// A space that holds a line break.
const LINE_BREAK: u8 = 1;
/// A space at a line break that a phrase need not have: after a dash, or in a
/// script without spaces.
const OPTIONAL_BREAK: u8 = 1 << 1;
/// Drawn as a hyphen, not as a longer dash.
const HYPHEN: u8 = 1 << 2;
/// A hyphen at a line end that a phrase need not have.
const OPTIONAL_HYPHEN: u8 = 1 << 3;
/// An optional hyphen inside what looks like one word broken over two lines.
const JOINS_WORD: u8 = 1 << 4;
/// A single no-break space, which can group the digits of a number.
const NO_BREAK_SPACE: u8 = 1 << 5;

/// Text in the form in which page and phrase are compared.
struct FoldedText {
    chars: Vec<char>,
    /// The letter behind each character, or [`NO_LETTER`].
    letters: Vec<u32>,
    flags: Vec<u8>,
}

impl FoldedText {
    /// Folds `text`. `letters` are byte ranges in it with their letter, in
    /// order.
    fn new(text: &str, letters: &[(Range<usize>, usize)]) -> Self {
        let mut folded = Self {
            chars: Vec::with_capacity(text.len()),
            letters: Vec::with_capacity(text.len()),
            flags: Vec::with_capacity(text.len()),
        };
        let mut at = 0;
        let mut space = false;
        let mut space_flags = 0;
        for (offset, c) in text.char_indices() {
            if c.is_whitespace() {
                if c == '\n' {
                    space_flags |= LINE_BREAK;
                }
                if !space && matches!(c, '\u{A0}' | '\u{202F}') {
                    space_flags |= NO_BREAK_SPACE;
                } else {
                    space_flags &= !NO_BREAK_SPACE;
                }
                space = true;
                continue;
            }
            if is_ignorable(c) {
                continue;
            }
            if space && !folded.chars.is_empty() {
                folded.push(' ', NO_LETTER, space_flags);
            }
            space = false;
            space_flags = 0;
            while letters
                .get(at + 1)
                .is_some_and(|(range, _)| range.start <= offset)
            {
                at += 1;
            }
            let letter = letters
                .get(at)
                .filter(|(range, _)| range.contains(&offset))
                .and_then(|(_, index)| u32::try_from(*index).ok())
                .unwrap_or(NO_LETTER);
            match c {
                '\u{2018}'..='\u{201B}' => folded.push('\'', letter, 0),
                '\u{201C}'..='\u{201F}' => folded.push('"', letter, 0),
                '-' | '\u{AD}' | '\u{2010}' | '\u{2011}' => folded.push('-', letter, HYPHEN),
                '\u{2012}'..='\u{2015}' | '\u{2212}' => folded.push('-', letter, 0),
                _ if c.is_ascii() => folded.push(c, letter, 0),
                _ if is_ligature(c) => {
                    decompose_compatible(c, |part| folded.push(part, letter, 0));
                }
                _ => decompose_canonical(c, |part| folded.push(part, letter, 0)),
            }
        }
        folded.order_marks();
        folded.mark_line_ends();
        folded
    }

    fn push(&mut self, c: char, letter: u32, flags: u8) {
        self.chars.push(c);
        self.letters.push(letter);
        self.flags.push(flags);
    }

    fn has(&self, position: usize, flag: u8) -> bool {
        self.flags
            .get(position)
            .is_some_and(|flags| flags & flag != 0)
    }

    /// Puts several marks on one letter into canonical order, so that the
    /// order in which they were drawn does not matter.
    fn order_marks(&mut self) {
        let mut marks: Vec<(u8, char, u32)> = Vec::new();
        for position in 0..=self.chars.len() {
            let class = match self.chars.get(position) {
                Some(&c) if c >= '\u{300}' => canonical_combining_class(c),
                _ => 0,
            };
            if class != 0 {
                marks.push((class, self.chars[position], self.letters[position]));
                continue;
            }
            if marks.len() > 1 {
                marks.sort_by_key(|mark| mark.0);
                let start = position - marks.len();
                for (offset, &(_, c, letter)) in marks.iter().enumerate() {
                    self.chars[start + offset] = c;
                    self.letters[start + offset] = letter;
                }
            }
            marks.clear();
        }
    }

    /// Notes at each line break what a phrase may leave out there.
    fn mark_line_ends(&mut self) {
        // Spaces only ever stand between two other characters.
        for position in 1..self.chars.len().saturating_sub(1) {
            if !self.has(position, LINE_BREAK) {
                continue;
            }
            let end = self.chars[position - 1];
            let next = self.chars[position + 1];
            let before = position
                .checked_sub(2)
                .map_or(' ', |before| self.chars[before]);
            if end == '-' && before != ' ' {
                self.flags[position] |= OPTIONAL_BREAK;
                if self.has(position - 1, HYPHEN) && is_word(before) && is_word(next) {
                    self.flags[position - 1] |= OPTIONAL_HYPHEN;
                    if !before.is_numeric() && next.is_alphabetic() && !next.is_uppercase() {
                        self.flags[position - 1] |= JOINS_WORD;
                    }
                }
            } else if breaks_anywhere(end) || breaks_anywhere(next) {
                self.flags[position] |= OPTIONAL_BREAK;
            }
        }
    }

    /// Whether the cut before `position` goes through a number written with
    /// separators, such as "1,000" or "3.14", right before or after one.
    fn cuts_number(&self, position: usize) -> bool {
        let digit = |at: usize| self.chars.get(at).is_some_and(|&c| is_digit(c));
        let separates = |at: usize| {
            at > 0
                && (self.has(at, NO_BREAK_SPACE)
                    || matches!(self.chars.get(at), Some('.' | ',' | '\'')))
                && digit(at - 1)
                && digit(at + 1)
        };
        separates(position) || position.checked_sub(1).is_some_and(separates)
    }

    /// Whether a phrase may start at `position` without cutting a word or a
    /// number.
    fn starts_word(&self, position: usize) -> bool {
        if self.cuts_number(position) {
            return false;
        }
        let (Some(&first), Some(before)) = (self.chars.get(position), position.checked_sub(1))
        else {
            return true;
        };
        if !is_word(first) || is_spaceless(first) {
            return true;
        }
        let previous = self.chars[before];
        if is_word(previous) {
            return is_spaceless(previous);
        }
        !(self.has(before, LINE_BREAK) && before > 0 && self.has(before - 1, JOINS_WORD))
    }

    /// Whether a phrase may end before `end` without cutting a word or a
    /// number, or an accent from its letter.
    fn ends_word(&self, end: usize) -> bool {
        if self.cuts_number(end) {
            return false;
        }
        let Some(&next) = self.chars.get(end) else {
            return true;
        };
        if is_combining_mark(next) {
            return false;
        }
        let Some(&last) = end.checked_sub(1).and_then(|last| self.chars.get(last)) else {
            return true;
        };
        if !is_word(last) || is_spaceless(last) {
            return true;
        }
        if is_word(next) {
            return is_spaceless(next);
        }
        !self.has(end, JOINS_WORD)
    }
}

/// Characters that show nothing and only steer layout: joiners, zero-width
/// spaces, writing-direction marks and variation selectors.
fn is_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

/// Letters joined into one character, and the joined forms of Arabic. Other
/// compatibility characters keep their meaning: "10²" is not "102".
fn is_ligature(c: char) -> bool {
    matches!(
        c,
        '\u{0132}' | '\u{0133}'
            | '\u{01C4}'..='\u{01CC}'
            | '\u{01F1}'..='\u{01F3}'
            | '\u{0587}'
            | '\u{FB00}'..='\u{FB06}'
            | '\u{FB13}'..='\u{FB17}'
            | '\u{FB4F}'..='\u{FBB1}'
            | '\u{FBD3}'..='\u{FC5D}'
            | '\u{FC64}'..='\u{FD3D}'
            | '\u{FD50}'..='\u{FDC7}'
            | '\u{FE80}'..='\u{FEFC}'
    )
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || is_combining_mark(c)
}

/// A digit that can be part of a longer number. Raised, circled and fraction
/// characters are not: "2024.²" ends in a note, not in decimals.
fn is_digit(c: char) -> bool {
    c.is_numeric()
        && !matches!(
            c,
            '\u{B2}' | '\u{B3}' | '\u{B9}' | '\u{BC}'..='\u{BE}'
                | '\u{2070}'..='\u{209F}'
                | '\u{2150}'..='\u{218F}'
                | '\u{2460}'..='\u{24FF}'
                | '\u{2776}'..='\u{2793}'
        )
}

/// Scripts that do not put spaces between words.
fn is_spaceless(c: char) -> bool {
    matches!(
        c,
        // Thai, Lao, Tibetan, Myanmar, Khmer.
        '\u{0E00}'..='\u{0FFF}'
            | '\u{1000}'..='\u{109F}'
            | '\u{1780}'..='\u{17FF}'
            // Tai Le, New Tai Lue, Khmer symbols, Tai Tham.
            | '\u{1950}'..='\u{19FF}'
            | '\u{1A20}'..='\u{1AAF}'
            // Myanmar extensions, Tai Viet.
            | '\u{A9E0}'..='\u{A9FF}'
            | '\u{AA60}'..='\u{AADF}'
            // Han, Hiragana, Katakana, Bopomofo.
            | '\u{2E80}'..='\u{2FDF}'
            | '\u{3005}'..='\u{3007}'
            | '\u{3021}'..='\u{302F}'
            | '\u{3031}'..='\u{303C}'
            | '\u{3041}'..='\u{312F}'
            | '\u{31A0}'..='\u{31BF}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF66}'..='\u{FF9F}'
            | '\u{1AFF0}'..='\u{1B16F}'
            | '\u{20000}'..='\u{3FFFF}'
    )
}

/// Whether a line may break next to `c` without a space being meant.
fn breaks_anywhere(c: char) -> bool {
    is_spaceless(c) || matches!(c, '\u{3001}'..='\u{303F}' | '\u{FF01}'..='\u{FF65}')
}

// ---------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------

/// Looks for one phrase by following all ways to read the page text at once:
/// bit `n` of `state` says that the phrase's first `n + 1` characters end at
/// the current position. One pass over the page, whatever repeats in it.
struct Matcher {
    phrase: Vec<char>,
    /// The phrase's distinct characters, sorted.
    alphabet: Vec<char>,
    /// For each of them, `words` words with a bit for each of its positions.
    masks: Vec<u64>,
    words: usize,
    state: Vec<u64>,
    /// The state before an optional hyphen, and before an optional break.
    before_hyphen: Vec<u64>,
    before_break: Vec<u64>,
}

impl Matcher {
    /// `None` for a phrase without characters.
    fn new(phrase: Vec<char>) -> Option<Self> {
        if phrase.is_empty() {
            return None;
        }
        let words = phrase.len().div_ceil(64);
        let mut alphabet = phrase.clone();
        alphabet.sort_unstable();
        alphabet.dedup();
        let mut masks = vec![0u64; alphabet.len() * words];
        for (position, c) in phrase.iter().enumerate() {
            if let Ok(class) = alphabet.binary_search(c) {
                masks[class * words + position / 64] |= 1 << (position % 64);
            }
        }
        Some(Self {
            phrase,
            alphabet,
            masks,
            words,
            state: vec![0; words],
            before_hyphen: vec![0; words],
            before_break: vec![0; words],
        })
    }

    /// The first match in `text` at or after `from`.
    fn next_match(&mut self, text: &FoldedText, from: usize) -> Option<Range<usize>> {
        let first = self.phrase[0];
        let last = self.phrase.len() - 1;
        self.state.fill(0);
        // Whether any bit of `state` is set.
        let mut active = false;
        // Whether `before_hyphen` waits for the line break after the hyphen.
        // The state itself may be empty then.
        let mut waiting = false;
        for position in from..text.chars.len() {
            let c = text.chars[position];
            let starts = c == first && text.starts_word(position);
            if !active && !starts && !waiting {
                continue;
            }
            if active && text.has(position, OPTIONAL_HYPHEN) {
                self.before_hyphen.copy_from_slice(&self.state);
                waiting = true;
            }
            let optional_break = text.has(position, OPTIONAL_BREAK);
            if optional_break {
                self.before_break.copy_from_slice(&self.state);
            }
            active = self.step(c, starts);
            if optional_break {
                active = false;
                for word in 0..self.words {
                    self.state[word] |= self.before_break[word];
                    if waiting {
                        self.state[word] |= self.before_hyphen[word];
                    }
                    active |= self.state[word] != 0;
                }
                waiting = false;
                // A phrase never ends in a space.
                continue;
            }
            let complete = self.state[last / 64] >> (last % 64) & 1 == 1;
            if complete && text.ends_word(position + 1) {
                let end = position + 1;
                // The state only holds matches that have a start.
                let start = self.start_of(text, from, end).unwrap_or(position);
                return Some(start..end);
            }
        }
        None
    }

    /// Moves every partial match on by `c`. Says whether any is left.
    fn step(&mut self, c: char, starts: bool) -> bool {
        let Ok(class) = self.alphabet.binary_search(&c) else {
            self.state.fill(0);
            return false;
        };
        let masks = &self.masks[class * self.words..(class + 1) * self.words];
        let mut carry = u64::from(starts);
        let mut any = 0;
        for (state, mask) in self.state.iter_mut().zip(masks) {
            let next = *state >> 63;
            *state = (*state << 1 | carry) & mask;
            carry = next;
            any |= *state;
        }
        any != 0
    }

    /// Where the match that ends before `end` starts: the nearest place, read
    /// backwards with the same optional characters.
    fn start_of(&self, text: &FoldedText, from: usize, end: usize) -> Option<usize> {
        // How many characters of the phrase may still be to the left.
        let mut open = vec![self.phrase.len()];
        let consume = |open: &[usize], c: char| -> Vec<usize> {
            open.iter()
                .filter_map(|&left| left.checked_sub(1))
                .filter(|&left| self.phrase[left] == c)
                .collect()
        };
        let mut position = end;
        while position > from && !open.is_empty() {
            position -= 1;
            let mut next = consume(&open, text.chars[position]);
            if text.has(position, OPTIONAL_BREAK) {
                next.extend_from_slice(&open);
                if position > from && text.has(position - 1, OPTIONAL_HYPHEN) {
                    position -= 1;
                    next = consume(&next, text.chars[position]);
                    next.extend_from_slice(&open);
                }
                next.sort_unstable();
                next.dedup();
            }
            if next.contains(&0) {
                if text.starts_word(position) {
                    return Some(position);
                }
                next.retain(|&left| left != 0);
            }
            open = next;
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Areas
// ---------------------------------------------------------------------------

struct Letter<'a> {
    glyph: &'a ScannedGlyph,
    line: TextLine,
    /// Its box, cut to the page.
    bounds: BoxPts,
}

/// A rectangle in PDF points.
#[derive(Clone, Copy)]
struct Rect {
    left: f64,
    right: f64,
    bottom: f64,
    top: f64,
}

impl From<BoxPts> for Rect {
    fn from(bounds: BoxPts) -> Self {
        Self {
            left: f64::from(bounds.left),
            right: f64::from(bounds.right),
            bottom: f64::from(bounds.bottom),
            top: f64::from(bounds.top),
        }
    }
}

impl Rect {
    /// In percent of the displayed page: inside it and never empty, as
    /// redaction wants its areas.
    fn percent(self, geometry: &PageGeometry) -> Result<PercentRegion> {
        let region = points_to_percent(
            geometry,
            PointRect {
                left: self.left,
                bottom: self.bottom,
                width: self.right - self.left,
                height: self.top - self.bottom,
            },
        )?;
        let (left, width) = percent_span(region.left, region.width);
        let (top, height) = percent_span(region.top, region.height);
        Ok(PercentRegion {
            left,
            top,
            width,
            height,
        })
    }
}

/// Start and size cut to 0..100, at least [`MIN_PERCENT`] long.
fn percent_span(start: f64, size: f64) -> (f64, f64) {
    let mut from = start.clamp(0.0, 100.0);
    let mut to = (start + size).clamp(0.0, 100.0);
    if to - from < MIN_PERCENT {
        from = ((from + to - MIN_PERCENT) / 2.0).clamp(0.0, 100.0 - MIN_PERCENT);
        to = from + MIN_PERCENT;
    }
    let mut size = to - from;
    if from + size > 100.0 {
        // Rounding only: the sum must not pass the page edge either.
        size -= 1e-12;
    }
    (from, size)
}

/// The way from one letter to the next, between the nearer ends of their pen
/// cells.
fn gap(a: &Letter<'_>, b: &Letter<'_>) -> f64 {
    let (a, b) = (a.glyph.pens(), b.glyph.pens());
    let way = |from: (f64, f64), to: (f64, f64)| (to.0 - from.0).hypot(to.1 - from.1);
    way(a.0, b.0)
        .min(way(a.0, b.1))
        .min(way(a.1, b.0))
        .min(way(a.1, b.1))
}

/// The strip to redact for the letters of one line. Redacting it removes every
/// one of them and stays clear of the lines above and below and of the letters
/// next to the phrase. For text at an angle no upright rectangle can do that;
/// the strip then follows the middle of the letters as closely as one can.
///
/// It is made from pen positions and font sizes only. The shape of a letter, and
/// how wide the first or last one is, must not show in it.
fn redact_strip(letters: &[Letter<'_>]) -> Option<Rect> {
    // A mark without a width of its own does not know the direction.
    let has_width = |letter: &&Letter<'_>| {
        let (start, end) = letter.glyph.pens();
        start != end
    };
    let main = letters.iter().find(has_width).or(letters.first())?;
    let direction = main.line.along;
    let horizontal = direction.0.abs() >= direction.1.abs();
    // The same view for lines along x and along y.
    let view = |(x, y): (f64, f64)| if horizontal { (x, y) } else { (y, x) };
    let (ahead, aside) = view(direction);
    let slope = aside / ahead;

    let (mut start, mut end, mut size) = (f64::INFINITY, f64::NEG_INFINITY, 0.0f64);
    for letter in letters {
        let glyph = letter.glyph;
        let (from, to) = glyph.pens();
        // At an angle, the middle of a letter is not right above its pen.
        let [low, high] = letter.line.band().map(view);
        let raised = view(glyph.baseline).0 - view(from).0;
        let middle = (low.0 + high.0) / 2.0 + raised;
        let (from, to) = (view(from).0 + middle, view(to).0 + middle);
        start = start.min(from).min(to);
        end = end.max(from).max(to);
        size = size.max(letter.line.em);
    }
    let inset = STRIP_INSET
        .min(STRIP_INSET_SIZES * size)
        .min(STRIP_INSET_SHARE * (end - start));
    (start, end) = (start + inset, end - inset);

    // Across: where the middles of all letters agree, at both ends of the line,
    // else through the middle of each (raised letters, text at an angle).
    let bands: Vec<(f64, f64)> = letters
        .iter()
        .flat_map(|letter| {
            let pen = view(letter.glyph.baseline);
            let [low, high] = letter.line.band().map(view);
            [start, end].map(|place| {
                let edge = |step: (f64, f64)| pen.1 + step.1 + (place - pen.0 - step.0) * slope;
                let (low, high) = (edge(low), edge(high));
                (low.min(high), low.max(high))
            })
        })
        .collect();
    let mut low = bands
        .iter()
        .map(|band| band.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let mut high = bands
        .iter()
        .map(|band| band.1)
        .fold(f64::INFINITY, f64::min);
    if high - low < 0.05 * size {
        let middles = bands.iter().map(|band| (band.0 + band.1) / 2.0);
        (low, high) = middles.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), middle| {
            (low.min(middle), high.max(middle))
        });
        let missing = (0.1 * size - (high - low)).max(0.0);
        low -= missing / 2.0;
        high += missing / 2.0;
    }

    // Widths added up in another order end a tiny bit elsewhere.
    let [start, end, low, high] = [start, end, low, high].map(|value| round(value, 3));
    let strip = if horizontal {
        Rect {
            left: start,
            right: end,
            bottom: low,
            top: high,
        }
    } else {
        Rect {
            left: low,
            right: high,
            bottom: start,
            top: end,
        }
    };
    [strip.left, strip.right, strip.bottom, strip.top]
        .iter()
        .all(|value| value.is_finite())
        .then_some(strip)
}
