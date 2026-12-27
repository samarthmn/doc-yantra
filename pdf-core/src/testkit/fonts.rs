//! Runs the font step on its own, so tests can edit a document freely and look
//! at the fonts that come out.

use lopdf::Document;

use crate::redact_fonts::{Extent, census, font_verdicts, name_fonts, rebuild_fonts};

/// Loads `pdf`, lets `edit` drop content from it, writes the fonts again if one
/// of them lost letters, and returns a file with only what its pages use.
pub fn rebuild_fonts_after(pdf: &[u8], edit: impl FnOnce(&mut Document)) -> crate::Result<Vec<u8>> {
    let mut document = Document::load_mem(pdf)?;
    name_fonts(&mut document)?;
    let before = census(&document, Extent::WholeFile)?;
    edit(&mut document);
    rebuild_fonts(&before, &mut document)?;
    let mut rebuilt = Vec::new();
    document.save_to(&mut rebuilt)?;
    let pages: Vec<u32> = document.get_pages().into_keys().collect();
    crate::assembly::extract_pages(&rebuilt, &pages)
}

/// Every font the pages draw: its kind, and why it could not be written again
/// if it lost letters.
pub fn font_refusals(pdf: &[u8]) -> crate::Result<Vec<(String, Option<String>)>> {
    let mut document = Document::load_mem(pdf)?;
    name_fonts(&mut document)?;
    font_verdicts(&document)
}
