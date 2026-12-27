//! Checks a redacted file against its source.
//!
//! [`audit`] gets the two files, the areas and the warnings, and nothing that
//! the redaction found out on its way. It reads both files with the reader of
//! `page_text`, works out for itself what the areas take away, and refuses the
//! output when it does not fit:
//!
//! - *letters*: one in an area, or one that belongs to those, is still there; one
//!   that a reader sees is gone without a reason; one is new or has moved;
//! - *content*: a redacted page has an operator that redaction never writes, or
//!   one that shows nothing, such as a place without letters;
//! - *bars*: a black shape is no area, and there are more of these than removed
//!   runs of text, or a clip has a gap behind a bar;
//! - *fonts* (in [`fonts`]): a font lists a letter that the document no longer
//!   draws;
//! - *document*: tags, scripts, form data, hidden pages, a file identifier or
//!   resources that nothing uses.
//!
//! It only looks at the letters of a page that the reader can read in the
//! source. Letters in comments and form fields are not compared.

mod content;
mod fonts;

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

use lopdf::{Document, Object, ObjectId, Stream};

use crate::error::{PdfCoreError, Result};
use crate::page_text::{GlyphVisibility, LoadedPdf, PageScan, ScannedGlyph};
use crate::prune::{Leftovers, decode_bounded};
use crate::redact_bars::Rows;
use crate::redact_document::{
    own_resources, page_content_streams, page_resources, resolve_held, resource_category,
    verify_document_data_removed, verify_nothing_unused,
};
use crate::redact_pure::TextLine;
use crate::redact_shapes::{Area, area_of, has_point};
use crate::redact_types::{BoxPts, RedactArea, RedactionWarning, RedactionWarningCode};
use crate::redact_write::runs_leftward;

/// The detail codes of the refusals.
pub(crate) const LETTERS: &str = "audit_letters";
pub(crate) const CONTENT: &str = "audit_content";
pub(crate) const BARS: &str = "audit_bars";
pub(crate) const FONTS: &str = "audit_fonts";

/// Most bytes of decoded content that are read, in both files together.
const MAX_CONTENT_BYTES: usize = 2 * 1024 * 1024 * 1024;
/// Most comparisons of letters with areas on one page.
const MAX_STEPS: usize = 100_000_000;
/// How far a letter may be from its old place, in points. Lines that are joined
/// move their letters by up to 0.12.
const PLACE_TOLERANCE: f64 = 0.16;
/// The precision of places, as a part of their size.
const PLACE_PRECISION: f64 = 1e-6;
/// Boxes that overlap by less than this, in points, only touch.
const TOUCH: f32 = 0.05;
/// A letter this close to an area, in font sizes, may be gone with it.
const NEAR: f64 = 0.15;
/// Less than this share of a letter beside a removed one is a trace of it.
const TRACE: f32 = 0.4;
/// More than this share of a letter is worth a warning when it goes.
const WHOLE: f32 = 0.6;

/// Nothing before this character is an accent.
const FIRST_MODIFIER: char = '\u{2B0}';
/// An accent is on a letter this close to it, in font sizes.
const ON_LETTER: f64 = 0.25;

/// How far under a bar a gap in an underline is at most, and how high it is, in
/// heights of the bar.
const UNDERLINE: f64 = 0.28;
const LOW_GAP: f64 = 0.45;

type Point = (f64, f64);

fn refuse(code: &'static str, message: String) -> PdfCoreError {
    PdfCoreError::TextUnsupported { code, message }
}

/// Refuses `output` when it is not `source` without what lies in `areas`.
/// `warnings`: all that the redaction gives, before their number is limited.
pub(crate) fn audit(
    source: &[u8],
    output: &[u8],
    areas: &[RedactArea],
    warnings: &[RedactionWarning],
) -> Result<()> {
    let output = LoadedPdf::load(output)?;
    verify_document_data_removed(&output.document)?;
    verify_nothing_unused(&output.document)?;
    let source = LoadedPdf::load(source)?;
    let mut budget = Budget(MAX_CONTENT_BYTES);
    let page_tells_texts = fonts::check(&source.document, &output.document, &mut budget)?;

    let mut pages: BTreeMap<u32, Vec<&RedactArea>> = BTreeMap::new();
    for area in areas {
        pages.entry(area.page_index).or_default().push(area);
    }
    for (page, areas) in pages {
        let shapes = check_content(&source, &output, page, &mut budget)?;
        let Ok(before) = source.scan_page_for_text(page) else {
            continue;
        };
        let after = output.scan_page_for_text(page)?;
        let boxes = areas
            .iter()
            .map(|area| before.geometry.region_box(area))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| refuse(LETTERS, format!("page {page}: an area has no place")))?;
        let is_warned = warnings.iter().any(|warning| {
            let code = warning.code;
            warning.page == page
                && (code == RedactionWarningCode::OverRedaction
                    || code == RedactionWarningCode::HiddenTextRemoved)
        });
        let fail = |what: &str| refuse(LETTERS, format!("page {page}: {what}"));
        let letters = matched(&before, &after, &boxes, page_tells_texts).map_err(fail)?;
        check_letters(&letters, is_warned).map_err(fail)?;
        let bars = shapes.black.iter().filter(|shape| !is_area(shape, &boxes));
        let bars: Vec<Area> = bars.copied().collect();
        let runs = removed_runs(&letters);
        if bars.len() > runs {
            let bars = bars.len();
            return Err(refuse(
                BARS,
                format!("page {page}: {bars} black bars stand for {runs} runs of text"),
            ));
        }
        if has_gap_behind(&bars, &shapes.gaps) {
            return Err(refuse(
                BARS,
                format!("page {page}: a clip has a gap behind a black bar"),
            ));
        }
    }
    Ok(())
}

/// How many bytes may still be read.
struct Budget(usize);

impl Budget {
    /// `None` when the stream cannot be decoded.
    fn decode(&mut self, document: &Document, stream: &Stream) -> Result<Option<Vec<u8>>> {
        let Ok(bytes) = decode_bounded(document, stream, Leftovers::Skip) else {
            return Ok(None);
        };
        self.0 = self.0.checked_sub(bytes.len() + 64).ok_or_else(|| {
            PdfCoreError::ResourceLimit("the document has too much content to check".to_string())
        })?;
        Ok(Some(bytes))
    }
}

// ---------------------------------------------------------------------------
// Content
// ---------------------------------------------------------------------------

/// The content of a page as one piece; streams that cannot be decoded are left
/// out and counted.
fn page_content(
    document: &Document,
    page: ObjectId,
    budget: &mut Budget,
) -> Result<(Vec<u8>, usize)> {
    let (mut bytes, mut unread) = (Vec::new(), 0);
    let dict = document.get_dictionary(page)?;
    for id in page_content_streams(document, dict) {
        let Ok(Object::Stream(stream)) = document.get_object(id) else {
            continue;
        };
        match budget.decode(document, stream)? {
            Some(data) => bytes.extend(data),
            None => unread += 1,
        }
        bytes.push(b'\n');
    }
    Ok((bytes, unread))
}

/// Whether a black shape is one of the areas.
fn is_area(shape: &Area, areas: &[BoxPts]) -> bool {
    areas.iter().any(|area| {
        let sides = area_of(*area).into_iter().zip(shape);
        sides.into_iter().all(|(a, b)| (a - b).abs() < 0.02)
    })
}

/// Whether one of the `gaps` in a clip is where a letter behind a bar crossed its
/// underline.
fn has_gap_behind(bars: &[Area], gaps: &[Area]) -> bool {
    let rows = Rows::new(gaps.iter().map(|gap| (gap[2], gap[3])));
    bars.iter().any(|bar| {
        let height = (bar[1] - bar[0]).min(bar[3] - bar[2]);
        let place = [
            bar[0] + 0.1,
            bar[1] - 0.1,
            bar[2] - UNDERLINE * height,
            bar[3],
        ];
        rows.near(place[2], place[3]).any(|gap| {
            let [left, right, bottom, top] = gaps[gap];
            top - bottom < LOW_GAP * height
                && has_point(place, ((left + right) / 2.0, (bottom + top) / 2.0))
        })
    })
}

/// Checks the operators of a redacted page and of its forms that are not those
/// of the source. Returns what the page itself has of black
/// shapes at the end and of gaps in clips.
fn check_content(
    source: &LoadedPdf,
    output: &LoadedPdf,
    page: u32,
    budget: &mut Budget,
) -> Result<content::Shapes> {
    let fail = |what: &str| refuse(CONTENT, format!("page {page}: {what}"));
    let (bytes, unread) = page_content(&output.document, output.page_id(page)?, budget)?;
    if unread > 0 {
        return Err(fail("its content cannot be decoded"));
    }
    let shapes = content::check(&bytes).map_err(fail)?;
    let mut known = HashSet::new();
    for form in forms_of(&source.document, source.page_id(page)?) {
        if let Some(bytes) = budget.decode(&source.document, form)? {
            known.extend(content::skeleton(&bytes));
        }
    }
    for form in forms_of(&output.document, output.page_id(page)?) {
        if let Some(bytes) = budget.decode(&output.document, form)?
            && !content::skeleton(&bytes).is_some_and(|skeleton| known.contains(&skeleton))
        {
            content::check(&bytes).map_err(fail)?;
        }
    }
    Ok(shapes)
}

/// The forms that a page names, and those that these name.
fn forms_of(document: &Document, page: ObjectId) -> Vec<&Stream> {
    let mut seen = HashSet::new();
    let mut forms = Vec::new();
    let mut open = Vec::from_iter(page_resources(document, page));
    while let Some(resources) = open.pop() {
        let Some(entries) = resource_category(document, resources, b"XObject") else {
            continue;
        };
        for (_, entry) in entries.dict.iter() {
            let (object, id) = resolve_held(document, entry, entries.holder);
            if let Object::Stream(form) = object
                && form.dict.has(b"BBox")
                && seen.insert(id)
            {
                forms.push(form);
                open.extend(own_resources(document, &form.dict, id));
            }
        }
    }
    forms
}

// ---------------------------------------------------------------------------
// Letters
// ---------------------------------------------------------------------------

/// A letter of the source, and what became of it.
struct Letter<'a> {
    glyph: &'a ScannedGlyph,
    line: TextLine,
    /// It draws nothing.
    is_blank: bool,
    /// Its text is a letter or digit and no accent.
    is_word: bool,
    in_area: bool,
    /// It is so close to an area that it may be gone with it.
    near_area: bool,
    is_kept: bool,
}

impl Letter<'_> {
    /// The pen moves by nothing, as for an accent.
    fn is_mark(&self) -> bool {
        let (start, end) = self.glyph.pens();
        (end.0 - start.0).hypot(end.1 - start.1) < 1e-6
    }

    fn is_seen(&self) -> bool {
        self.glyph.visibility == GlyphVisibility::Visible && !self.is_blank
    }

    fn is_removed_from_area(&self) -> bool {
        self.in_area && !self.is_kept
    }

    /// Where the pen starts and ends along the line, and how high the line is.
    fn cell(&self) -> (f64, f64, f64) {
        let (x, y) = self.line.along;
        let (start, end) = self.glyph.pens();
        let along = |(a, b): Point| a * x + b * y;
        let across = self.glyph.baseline.1 * x - self.glyph.baseline.0 * y;
        let (from, to) = (along(start), along(end));
        (from.min(to), from.max(to), across)
    }

    /// The same, but it ends where the letter does when a gap follows.
    fn ink(&self) -> (f64, f64, f64) {
        let (from, to, across) = self.cell();
        let [left, right, bottom, top] = area_of(self.glyph.bounds);
        let (x, y) = self.line.along;
        let corners = [(left, bottom), (right, bottom), (left, top), (right, top)];
        let reached = corners.map(|corner| corner.0 * x + corner.1 * y);
        let reached = reached.into_iter().fold(f64::NEG_INFINITY, f64::max);
        (from, to.min(reached).max(from), across)
    }

    /// Whether `next` stands right behind this letter.
    fn touches(&self, next: &Self) -> bool {
        let ((_, end), (start, _)) = (self.glyph.pens(), next.glyph.pens());
        let em = self.line.em.max(next.line.em);
        let turn = self.line.along.0 * next.line.along.1 - self.line.along.1 * next.line.along.0;
        turn.abs() < 0.01 && (start.0 - end.0).hypot(start.1 - end.1) <= 0.25 * em
    }
}

/// Whether an area, `reach` font sizes larger, has a letter: its box, or the
/// middle of its cell where small letters have ink. The box of a turned or
/// slanted letter is larger than the letter and only says that it may be there. A mark counts by
/// its place alone.
fn is_in(glyph: &ScannedGlyph, line: &TextLine, area: &BoxPts, reach: f64) -> bool {
    let (start, end) = glyph.pens();
    let step = (end.0 - start.0, end.1 - start.1);
    let is_mark = step.0.hypot(step.1) < 1e-6;
    let reach = if is_mark && reach == 0.0 {
        -NEAR
    } else {
        reach
    };
    let wider = (reach * line.em) as f32;
    let area = BoxPts {
        left: area.left - wider,
        right: area.right + wider,
        bottom: area.bottom - wider,
        top: area.top + wider,
    };
    let is_straight = |(x, y): Point| x.abs().min(y.abs()) < 1e-6 * line.em.max(1.0);
    let is_upright = is_straight(line.along) && is_straight(glyph.up);
    let bounds = glyph.bounds;
    if (is_upright && !is_mark || reach > 0.0)
        && area.intersects(
            bounds.left + TOUCH,
            bounds.right - TOUCH,
            bounds.bottom + TOUCH,
            bounds.top - TOUCH,
        )
    {
        return true;
    }
    let [low, high] = line.band();
    let holds = |along: f64| {
        (0..=8).map(|part| f64::from(part) / 8.0).any(|share| {
            let place = |base: f64, step: f64, low: f64, high: f64| {
                (base + along * step + low + (high - low) * share) as f32
            };
            let x = place(glyph.baseline.0, line.along.0, low.0, high.0);
            let y = place(glyph.baseline.1, line.along.1, low.1, high.1);
            area.left < x && x < area.right && area.bottom < y && y < area.top
        })
    };
    // The step can have a gap behind the letter in it, and the box may be that of
    // the outline alone.
    let middle = (
        f64::from(bounds.left + bounds.right) / 2.0 - glyph.baseline.0,
        f64::from(bounds.bottom + bounds.top) / 2.0 - glyph.baseline.1,
    );
    let middle = middle.0 * line.along.0 + middle.1 * line.along.1;
    let half = step.0.hypot(step.1) / 2.0;
    if reach > 0.0 {
        holds(middle) || holds(half)
    } else {
        holds(middle) && holds(half)
    }
}

/// The letters of the output that were not found in the source yet.
struct Left<'a> {
    letters: Vec<(&'a ScannedGlyph, Option<&'a str>)>,
    /// What is left of each part that is in the order of the source. The parts of
    /// a line that runs from right to left can be in another one.
    parts: Vec<Range<usize>>,
    /// The first of them that is not used up, and the one used last.
    first: usize,
    last: usize,
}

impl<'a> Left<'a> {
    /// How many parts ahead the next letter may be.
    const AHEAD: usize = 8;

    fn new(scan: &'a PageScan) -> Self {
        let letters: Vec<_> = scan.letters().collect();
        let mut parts: Vec<Range<usize>> = Vec::new();
        let (mut start, mut has_leftward) = (0, false);
        for (index, (glyph, text)) in letters.iter().enumerate() {
            let is_leftward = text.is_some_and(|text| text.chars().any(runs_leftward));
            let (x, y) = scan.line_of(glyph).along;
            let last = letters[index.saturating_sub(1)].0.baseline;
            let step = (glyph.baseline.0 - last.0, glyph.baseline.1 - last.1);
            if (step.1 * x - step.0 * y).abs() > PLACE_TOLERANCE {
                has_leftward = false;
            } else if step.0 * x + step.1 * y < 0.0 && (is_leftward || has_leftward) {
                parts.push(start..index);
                start = index;
            }
            has_leftward |= is_leftward;
        }
        parts.push(start..letters.len());
        Self {
            letters,
            parts,
            first: 0,
            last: 0,
        }
    }

    /// Takes the next letter of one of the parts if it is the one looked for.
    fn next_if(
        &mut self,
        is_same: impl Fn(&ScannedGlyph, Option<&str>) -> bool,
    ) -> Option<&'a ScannedGlyph> {
        let ahead = self.first..self.parts.len().min(self.first + Self::AHEAD);
        let (part, glyph) = std::iter::once(self.last).chain(ahead).find_map(|part| {
            let (glyph, text) = *self.letters[self.parts[part].clone()].first()?;
            is_same(glyph, text).then_some((part, glyph))
        })?;
        self.parts[part].start += 1;
        self.last = part;
        while self.first + 1 < self.parts.len() && self.parts[self.first].is_empty() {
            self.first += 1;
        }
        Some(glyph)
    }
}

/// The letters of the source, with those marked that are in the output. All
/// letters there have to be among them, in the same order as far as [`Left`] says. `page_tells_texts`:
/// pages say what letters mean, so a font may say something else than before.
fn matched<'a>(
    before: &'a PageScan,
    after: &PageScan,
    areas: &[BoxPts],
    page_tells_texts: bool,
) -> std::result::Result<Vec<Letter<'a>>, &'static str> {
    let near = |a: Point, b: Point| {
        let near = |a: f64, b: f64| (a - b).abs() <= PLACE_TOLERANCE + a.abs() * PLACE_PRECISION;
        near(a.0, b.0) && near(a.1, b.1)
    };
    // The box can be that of the outline in one file and the cell in the other.
    let widths = |glyph: &ScannedGlyph| {
        let (start, end) = glyph.pens();
        let ink = f64::from(glyph.bounds.right - glyph.bounds.left);
        [ink, (end.0 - start.0).hypot(end.1 - start.1)]
    };
    let is_as_wide = |a: &ScannedGlyph, b: &ScannedGlyph, em: f64| {
        let pairs = widths(a).into_iter().zip(widths(b));
        pairs.into_iter().any(|(a, b)| (a - b).abs() < 0.3 * em)
    };
    let heights = |area: &BoxPts| (f64::from(area.bottom), f64::from(area.top));
    let rows = Rows::new(areas.iter().map(heights));
    let mut steps = 0usize;
    let mut left = Left::new(after);
    let mut letters = Vec::with_capacity(before.glyphs.len());
    for (index, (glyph, text)) in before.letters().enumerate() {
        let line = before.line_of(glyph);
        let same = left.next_if(|new, new_text| {
            if !near(glyph.baseline, new.baseline) {
                return false;
            }
            if text.is_some() && (text == new_text || !page_tells_texts) {
                return text == new_text;
            }
            // An accent and a letter can stand at the same place.
            let mut behind = before.glyphs[index + 1..].iter().take(3);
            is_as_wide(glyph, new, line.em)
                && !behind.any(|next| {
                    new_text.is_some()
                        && before.text_of(next) == new_text
                        && near(next.baseline, new.baseline)
                })
        });
        if let Some(new) = same
            && new.unclipped == 0.0
            && !new.in_form
        {
            return Err("a letter that nobody can see is still there");
        }
        let (mut in_area, mut near_area) = (false, false);
        let (foot, bounds) = (glyph.baseline.1, glyph.bounds);
        let low = foot.min(bounds.bottom.into()) - 2.0 * line.em;
        let high = foot.max(bounds.top.into()) + 2.0 * line.em;
        let (start, end) = glyph.pens();
        let sides = [glyph.baseline.0, start.0, end.0];
        let left_end = sides.into_iter().fold(bounds.left.into(), f64::min) - 2.0 * line.em;
        let right_end = sides.into_iter().fold(bounds.right.into(), f64::max) + 2.0 * line.em;
        for area in rows.near(low, high) {
            steps += 1;
            let place = &areas[area];
            if f64::from(place.right) < left_end || f64::from(place.left) > right_end {
                continue;
            }
            in_area |= is_in(glyph, &line, &areas[area], 0.0);
            near_area |= in_area || is_in(glyph, &line, &areas[area], NEAR);
            if in_area {
                break;
            }
        }
        if steps > MAX_STEPS {
            return Err("it has too many letters and areas to check");
        }
        letters.push(Letter {
            glyph,
            line,
            is_blank: text.is_some_and(|text| text.chars().all(char::is_whitespace)),
            is_word: text.is_some_and(|text| {
                let mut letters = text.chars();
                letters.any(|letter| letter < FIRST_MODIFIER && letter.is_alphanumeric())
            }),
            in_area,
            near_area,
            is_kept: same.is_some(),
        });
    }
    match left.next_if(|_, _| true) {
        Some(_) => Err("a letter is not as it was"),
        None => Ok(letters),
    }
}

fn check_letters(letters: &[Letter<'_>], is_warned: bool) -> std::result::Result<(), &'static str> {
    // The last letter that is no mark, and the last one before the blanks.
    let mut base: Option<&Letter<'_>> = None;
    let mut before_blanks: Option<&Letter<'_>> = None;
    for (index, letter) in letters.iter().enumerate() {
        let next = letters.get(index + 1);
        if letter.is_kept && letter.in_area {
            return Err("a letter in an area is still there");
        }
        if letter.is_mark() {
            if let Some(base) = base
                && stands_on(letter, base)
            {
                if letter.is_kept && base.is_removed_from_area() {
                    return Err("an accent is there without its letter");
                }
                if !letter.is_kept && base.is_kept && letter.is_seen() && !is_warned {
                    return Err("a letter has lost its accent");
                }
            }
            continue;
        }
        let previous = index.checked_sub(1).map(|previous| &letters[previous]);
        let gone_before = previous
            .is_some_and(|previous| previous.is_removed_from_area() && previous.touches(letter));
        let gone_after =
            next.is_some_and(|next| next.is_removed_from_area() && letter.touches(next));
        if letter.is_kept && letter.glyph.unclipped < TRACE && (gone_before || gone_after) {
            return Err("a hidden part of removed text is still there");
        }
        if letter.is_kept && letter.is_blank {
            let first = if gone_before { previous } else { None };
            let touches = previous.is_some_and(|previous| previous.touches(letter));
            before_blanks = first.or(before_blanks.filter(|_| touches));
            if before_blanks.is_some() && gone_after {
                return Err("a blank between removed letters is still there");
            }
        } else {
            before_blanks = None;
        }
        let is_near = |mark: &Letter<'_>| mark.near_area;
        let marks_before = letters[..index]
            .iter()
            .rev()
            .take_while(|mark| mark.is_mark());
        let marks_after = letters[index + 1..]
            .iter()
            .take_while(|mark| mark.is_mark());
        if !letter.is_kept
            && !letter.near_area
            && !marks_before.chain(marks_after).any(is_near)
            && letter.is_seen()
            && letter.glyph.unclipped > WHOLE
            && !is_warned
        {
            return Err("a letter is gone and no warning says so");
        }
        base = Some(letter);
    }
    Ok(())
}

/// Whether the middle of a mark is inside the cell of `base`.
fn stands_on(mark: &Letter<'_>, base: &Letter<'_>) -> bool {
    let bounds = mark.glyph.bounds;
    let middle = (
        f64::from(bounds.left + bounds.right) / 2.0,
        f64::from(bounds.bottom + bounds.top) / 2.0,
    );
    let (x, y) = base.line.along;
    let middle = middle.0 * x + middle.1 * y;
    let ((from, to, across), (.., own)) = (base.cell(), mark.cell());
    let margin = 0.05 * base.line.em;
    from + margin < middle && middle < to - margin && (across - own).abs() < 0.5 * base.line.em
}

/// Whether something without a width is no accent of the letter before or after
/// it.
fn stands_alone(letters: &[Letter<'_>], index: usize) -> bool {
    let mark = &letters[index];
    let is_on = |letter: Option<&Letter<'_>>| {
        letter.is_some_and(|letter| {
            let ((place, _, height), (from, to, across)) = (mark.cell(), letter.cell());
            let reach = ON_LETTER * letter.line.em;
            (across - height).abs() <= letter.line.em
                && from - reach <= place
                && place <= to + reach
        })
    };
    let is_letter = |letter: &&Letter<'_>| !letter.is_mark();
    let before = letters[..index].iter().rev().take(8).find(is_letter);
    let after = letters[index + 1..].iter().take(8).find(is_letter);
    mark.is_word || !is_on(before) && !is_on(after)
}

/// How many runs of removed letters there are, line by line. Counts rather too
/// many than too few: a run ends at a kept letter, at a gap of a font size, and
/// where the size of the letters changes. Letters at another height, such as
/// those of the next line, are a run of their own.
fn removed_runs(letters: &[Letter<'_>]) -> usize {
    const ONE_LINE: f64 = 0.6;
    const SAME_HEIGHT: f64 = 0.3;
    let turn = |letter: &Letter<'_>| {
        let (x, y) = letter.line.along;
        (y.atan2(x).to_degrees() * 10.0).round() as i64
    };
    let mut spots: Vec<_> = letters
        .iter()
        .enumerate()
        .filter(|(_, letter)| letter.is_kept || !letter.is_blank)
        .filter(|(index, letter)| !letter.is_mark() || stands_alone(letters, *index))
        .map(|(_, letter)| (turn(letter), letter.ink(), letter.line.em, letter.is_kept))
        .collect();
    spots.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.2.total_cmp(&b.1.2)));
    let mut runs = 0;
    let mut rest = spots.as_mut_slice();
    while let Some(&(turn, (.., mut foot), mut largest, _)) = rest.first() {
        let on_line = rest.iter().take_while(|(other, (.., across), em, _)| {
            let is_on_line = *other == turn && across - foot <= ONE_LINE * largest;
            if is_on_line && *em > largest {
                // The largest letter says where the line is.
                (foot, largest) = (*across, *em);
            }
            is_on_line
        });
        let count = on_line.count();
        let (line, after) = std::mem::take(&mut rest).split_at_mut(count);
        line.sort_by(|a, b| a.1.0.total_cmp(&b.1.0));
        // The runs that may go on: where they end, how high they are and the size
        // of their letters.
        let mut open: Vec<(f64, f64, f64)> = Vec::new();
        for (_, (from, to, across), em, is_kept) in line {
            open.retain(|(reached, height, size)| {
                let is_past = *from - reached > *size;
                let ends = *is_kept && (*across - height).abs() <= ONE_LINE * size.max(*em);
                !is_past && !ends
            });
            if *is_kept {
                continue;
            }
            let run = open.iter_mut().find(|(reached, height, size)| {
                *from - *reached <= size.min(*em)
                    && (*across - *height).abs() <= SAME_HEIGHT * size.min(*em)
                    && size.max(*em) <= 2.0 * size.min(*em)
            });
            match run {
                Some(run) => *run = (run.0.max(*to), *across, *em),
                None => {
                    runs += 1;
                    open.push((*to, *across, *em));
                }
            }
        }
        rest = after;
    }
    runs
}

#[cfg(test)]
mod tests {
    use lopdf::dictionary;

    use super::*;

    /// A page with a font of 500 units a letter, in which `*` is an accent.
    fn page(content: &str) -> LoadedPdf {
        let mut document = Document::with_version("1.7");
        let texts = "1 begincodespacerange <00> <FF> endcodespacerange\n\
                     1 beginbfrange <20> <7E> <0020> endbfrange\n\
                     1 beginbfchar <2A> <0301> endbfchar\n";
        let texts = document.add_object(Stream::new(Default::default(), texts.into()));
        let widths = (32..127).map(|code| if code == 42 { 0.into() } else { 500.into() });
        let font = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
            "FirstChar" => 32, "LastChar" => 126, "Widths" => widths.collect::<Vec<Object>>(),
            "ToUnicode" => texts,
        });
        let content = document.add_object(Stream::new(Default::default(), content.into()));
        let tree = document.new_object_id();
        let page = document.add_object(dictionary! {
            "Type" => "Page", "Parent" => tree, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        });
        document.set_object(
            tree,
            dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
        document.trailer.set("Root", catalog);
        LoadedPdf::of(document).expect("load the page")
    }

    /// Checks the letters of a page when the area goes from `left` to `right`
    /// and over the first line. Returns the number of removed runs.
    fn letters(
        [source, output]: [&str; 2],
        (left, right): (f32, f32),
        is_warned: bool,
    ) -> std::result::Result<usize, &'static str> {
        let scan = |content| page(content).scan_page_for_text(0).expect("read the page");
        let (before, after) = (scan(source), scan(output));
        let area = BoxPts {
            left,
            right,
            bottom: 51.0,
            top: 54.0,
        };
        let letters = matched(&before, &after, &[area], false)?;
        check_letters(&letters, is_warned)?;
        Ok(removed_runs(&letters))
    }

    // Each letter is five points wide.
    const LINE: &str = "BT /F1 10 Tf 10 50 Td (ab cd ef) Tj ET";

    #[test]
    fn letters_in_an_area_have_to_go_and_the_others_have_to_stay() {
        let area = (26.0, 34.0);
        let check = |output| letters([LINE, output], area, false);
        let good = "BT /F1 10 Tf 10 50 Td (ab ) Tj 25 0 Td ( ef) Tj ET";
        assert_eq!(check(good), Ok(1));
        for wrong in [
            LINE,
            // `c` stays, or `d`.
            "BT /F1 10 Tf 10 50 Td (ab c) Tj 25 0 Td ( ef) Tj ET",
            "BT /F1 10 Tf 10 50 Td (ab ) Tj 20 0 Td (d ef) Tj ET",
            // `b` goes, moves, becomes another letter or is there twice.
            "BT /F1 10 Tf 10 50 Td (a) Tj 10 0 Td ( ) Tj 15 0 Td ( ef) Tj ET",
            "BT /F1 10 Tf 10 50 Td (a) Tj 5.3 0 Td (b ) Tj 19.7 0 Td ( ef) Tj ET",
            "BT /F1 10 Tf 10 50 Td (ax ) Tj 25 0 Td ( ef) Tj ET",
            "BT /F1 10 Tf 10 50 Td (a) Tj 5 0 Td (b) Tj 0 0 Td (b ) Tj 20 0 Td ( ef) Tj ET",
        ] {
            assert!(check(wrong).is_err(), "{wrong}");
        }
        // A warning explains letters that are gone, but no others.
        let less = "BT /F1 10 Tf 10 50 Td (a) Tj 10 0 Td ( ) Tj 15 0 Td ( ef) Tj ET";
        assert_eq!(letters([LINE, less], area, true), Ok(2));
        assert!(letters([LINE, LINE], area, true).is_err());
    }

    #[test]
    fn what_belongs_to_removed_letters_goes_with_them() {
        // The blank between two removed words.
        let output = "BT /F1 10 Tf 20 50 Td ( ) Tj 15 0 Td ( ef) Tj ET";
        assert!(letters([LINE, output], (11.0, 34.0), false).is_err());
        let output = "BT /F1 10 Tf 35 50 Td ( ef) Tj ET";
        assert_eq!(letters([LINE, output], (11.0, 34.0), false), Ok(1));

        // One before an area stays, also when the pen goes on into the area.
        let source = "BT /F1 10 Tf 12 Tw 10 50 Td (a b) Tj ET";
        let output = "BT /F1 10 Tf 10 50 Td (a ) Tj ET";
        assert_eq!(letters([source, output], (22.0, 40.0), false), Ok(1));

        // A slanted letter can lean over an area without being in it.
        let slanted = "BT /F1 40 Tf 1 0 2 1 10 50 Tm (a) Tj ET";
        assert_eq!(letters([slanted, slanted], (60.0, 70.0), false), Ok(0));

        // The accent of a removed letter, and one that a kept letter lost.
        let source = "BT /F1 10 Tf 10 50 Td (ab) Tj -2 0 Td (*) Tj 12 0 Td (c) Tj ET";
        let source = source
            .replace("-2 0 Td", "7.5 0 Td")
            .replace("12 0 Td", "2.5 0 Td");
        let accent = "BT /F1 10 Tf 10 50 Td (a) Tj 7.5 0 Td (*) Tj 2.5 0 Td (c) Tj ET";
        assert!(letters([&source, accent], (16.0, 18.9), false).is_err());
        let none = "BT /F1 10 Tf 10 50 Td (a) Tj 10 0 Td (c) Tj ET";
        assert_eq!(letters([&source, none], (16.0, 18.9), false), Ok(1));
        let lost = "BT /F1 10 Tf 10 50 Td (ab) Tj ET";
        assert!(letters([&source, lost], (21.0, 24.0), false).is_err());

        // A letter that a clip hides, all of it or nearly.
        let clipped = |right: f64, text: &str| {
            format!("q 10 40 {right} 30 re W n BT /F1 10 Tf {text} Tj ET Q")
        };
        for right in [10.0, 11.5] {
            let source = clipped(right, "10 50 Td (abc)");
            let output = clipped(right, "20 50 Td (c)");
            assert!(letters([&source, &output], (11.0, 19.0), false).is_err());
        }
    }

    #[test]
    fn removed_runs_are_counted_line_by_line() {
        let all = (0.0, 200.0);
        let runs = |source| letters([source, ""], all, true);
        assert_eq!(runs(LINE), Ok(1));
        // Letter by letter, the other way round.
        let turned = "BT /F1 10 Tf 20 50 Td (c) Tj -5 0 Td (b) Tj -5 0 Td (a) Tj ET";
        assert_eq!(runs(turned), Ok(1));
        let far = "BT /F1 10 Tf 10 50 Td (ab) Tj 40 0 Td (cd) Tj ET";
        assert_eq!(runs(far), Ok(2));
        let spaced = "BT /F1 10 Tf 35 Tc 10 50 Td (ab) Tj ET";
        assert_eq!(runs(spaced), Ok(2));
        let lines = "BT /F1 10 Tf 10 50 Td (ab) Tj 0 12 Td (cd) Tj ET";
        assert_eq!(runs(lines), Ok(2));

        // A small raised letter stays between two removed ones, behind a small
        // lowered one.
        let kept = "/F1 6 Tf 5 -2 Td (a) Tj 3 6 Td (b) Tj";
        let source = format!("BT /F1 10 Tf 10 50 Td (c) Tj {kept} /F1 10 Tf 3 -4 Td (d) Tj ET");
        let output = format!("BT 10 50 Td {kept} ET");
        assert_eq!(letters([&source, &output], (22.0, 30.0), true), Ok(2));
    }
}
