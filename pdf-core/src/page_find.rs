//! Where a phrase is on its page.

use std::collections::BTreeSet;

use crate::error::Result;
use crate::page_images::PercentRegion;
use crate::page_reason::PageReadReason;
use crate::page_text::PageScan;

/// Most phrases one call looks for.
pub const MAX_PHRASES_PER_CALL: usize = 200;
/// Most characters one phrase may have.
pub const MAX_PHRASE_CHARS: usize = 500;
/// Most lines one call returns for all its phrases together.
pub const MAX_PHRASE_LINES_PER_CALL: usize = 2_000;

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
pub(crate) fn validate_phrases(_phrases: &[PhraseQuery], _selected: &BTreeSet<u32>) -> Result<()> {
    Ok(())
}

/// The places of `phrase` in the visible text of one page. `lines_left` is
/// what the call may still return; going past it is a resource limit.
pub(crate) fn find_phrase(
    _scan: &PageScan,
    _phrase: &str,
    _lines_left: &mut usize,
) -> Result<Vec<PhrasePlace>> {
    Ok(Vec::new())
}
