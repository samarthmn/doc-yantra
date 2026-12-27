//! Zone 1 page text: the visible text of each page, with its page size,
//! rotation and counts of the text that was left out.
//!
//! Pages are read with the same pure-Rust fonts, encodings, ToUnicode maps,
//! glyph geometry and content-stream decoding that redaction uses
//! ([`crate::redact_pure`]), so text is placed exactly where redaction places
//! it. Only what a reader sees is returned.
//!
//! # What a reader sees
//!
//! Each letter is judged by the part where every letter has ink: a strip from
//! its baseline to 0.4 font sizes above it, a fifth in from each side, or two
//! fifths for thin letters such as `l` or a full stop. The strip follows turned
//! text. When the font gives the letter's own outline, the middle of the
//! outline's box is taken instead, and in vertical writing the middle of the
//! letter's cell. `page_visibility.rs` works out how much of that part lies
//! inside every clip at once, and under nothing that is painted later and
//! hides it. When less than a fifth of the strip, or a tenth of the outline's
//! middle, can be seen the letter is hidden: it is left out and counted. When
//! that much can be seen for certain it shows. Otherwise the answer depends on
//! something the engine does not know, and the letter is unclear.
//!
//! When the strip is covered but the part above it, up to 0.6 font sizes, can
//! still be seen, a capital, a digit or a letter with an ascender is unclear.
//!
//! A line that is cut off at the bottom, as in a table cell, is judged by its
//! small letters, also when the font gives outlines: every letter of it shows
//! as long as the strip or the part just above it, up to 0.45 font sizes, does.
//! Otherwise all are left out. Letters of Arabic, Syriac, Mandaic, N'Ko and Thaana
//! can be lower than that: in such a line they are left out once it is cut higher
//! than about 0.25 font sizes. What covers such a line, most often the border of
//! the cell, never makes it unclear.
//!
//! One unclear letter makes the page unreadable: it has no text and
//! the reason `visibility_unclear`. Letters that show nothing, such as spaces,
//! never do this.
//!
//! *Painted later* means every fill, line, picture, form and comment or form
//! field, with its real outline and all of them together, layer by layer.
//! Layers that together pass at most 10% of the light hide a letter, more than
//! 30% lets it show, and in between it is unclear. Plain colours and pictures
//! pass what their opacity leaves. Under Multiply or Darken a light colour
//! passes light and a dark one does not. A picture's own mask is read. The
//! drawing of a comment or form field is walked like a form. Not known are
//! patterns, shadings, dashed lines, other blend modes, active soft masks,
//! masks that cannot be read, block letters such as U+2588, outlines and clips
//! of too many points, and comments and form fields without a drawing of their
//! own, and layers whose state cannot be told. Such a layer is either there or
//! not, also when it lies behind a letter. Highlights, underlines, strike-outs, links and note icons without a
//! drawing of their own, and hidden comments, cover nothing.
//!
//! The letters that are left out are counted as:
//!
//! - `invisible`: rendering mode 3 (invisible) or 7 (clip only, when nothing
//!   is painted through the letters), an opacity of up to 3%, letters under
//!   1 pt, a zero horizontal scale or transform, optional content that is off
//!   in the document's default configuration or that a viewer turns off
//!   through `/AS` (a print-only layer; one that only `/AS` turns on is
//!   unclear), and letters in the colour of what is
//!   directly behind them: their opacity times the largest difference in red,
//!   green or blue is at most 0.03. Behind them are the plain fills and lines
//!   painted before, on a white page. Letters drawn only as outlines are
//!   judged by their line colour. ICC-based and calibrated colours count by
//!   their number of components;
//! - `clipped`: outside the clipping paths, applied exactly under their
//!   nonzero or even-odd rule and all together;
//! - `covered`: under what is painted later;
//! - `outside_page`: outside the page box (CropBox, else MediaBox);
//! - `unmapped`: visible glyphs whose font gives no Unicode text.
//!
//! Known limits: a letter over a picture, a pattern or a shading, or in a
//! colour space that is not one of the above, counts as standing out from it,
//! even in the same colour. So does a letter that is itself drawn with a blend
//! mode or a transfer function. A letter drawn through a soft mask is unclear.
//!
//! The text of comments and form fields is not page content and is not read;
//! a page only says whether there is any that a reader can see.
//! Constructs the reader cannot prove fail closed: the page reports a failure
//! and no text, while other pages are still read. A page past a limit on size,
//! memory or time does the same, with the reason `too_complex`.

use std::cell::{Cell, OnceCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use flate2::{Decompress, FlushDecompress, Status};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use unicode_normalization::char::is_combining_mark;

use crate::error::{PdfCoreError, Result};
use crate::page_find::{self, PhraseQuery, PhraseResult, PhraseSearch};
use crate::page_images::ascii_85;
use crate::page_reason::{PageFacts, PageReadReason, decide};
use crate::page_visibility::{
    Area, Blend, Cap, Clip, ClipShape, Colour, Group, Ink, InkPlace, Join, Judge, LetterLook,
    MAX_PATH_POINTS, Mask, Outline, Paint, PathOutline, Pen, PictureLook, Shape, area_of, common,
    is_faint,
};
use crate::prune::{DecodeError, Leftovers, decode_bounded};
use crate::redact_places::PlacedLetter;
use crate::redact_pure::{
    self as rp, ClipRule, CodeKey, ContentRefusal, GraphicsState, Matrix, PathGeometry, TextLine,
};
use crate::redact_types::{BoxPts, PageRotation, RedactArea, derotate_box, resolve_rect};

/// Most pages one call reads. Larger documents are read in page batches.
pub const MAX_PAGES_PER_CALL: usize = 2_000;
/// Most region queries one call answers.
pub const MAX_REGION_QUERIES: usize = 800;
/// Most glyphs one page may show (Form XObject repeats included).
const MAX_GLYPHS_PER_PAGE: usize = 500_000;
/// Most content operations walked for one page, Form XObject repeats included.
const MAX_OPERATIONS_PER_PAGE: usize = 2_000_000;
/// Most decoded content bytes one page may walk, Form XObject repeats included.
const MAX_CONTENT_BYTES_PER_PAGE: usize = 256 * 1024 * 1024;
/// Most images one page may draw.
pub(crate) const MAX_IMAGES_PER_PAGE: usize = 2_000;
/// Longest side of a page, in points (about 350 m). Coordinates are exact to
/// about 0.1 pt up to here; past it a page cannot be judged.
const MAX_PAGE_SIDE: f64 = 1_000_000.0;
/// Most bytes in the name of a font or of a picture's filter. Font names are
/// kept with every saved graphics state, and filter names are listed for every
/// place the picture stands. PDF itself allows 127.
pub(crate) const MAX_NAME_BYTES: usize = 1024;
/// Counted for each form that is drawn, next to its data: also an empty one
/// takes time.
const FORM_DRAW_BYTES: usize = 1024;
/// Most bytes of font data (character maps, drawn letters) one page reads. A
/// stream counts for every font that uses it.
pub(crate) const MAX_FONT_BYTES_PER_PAGE: u64 = 128 * 1024 * 1024;
/// Most bytes one font program may unpack to. The largest fonts in use, with
/// every Chinese, Japanese and Korean letter, have about half of this.
const MAX_FONT_PROGRAM_BYTES: usize = 64 * 1024 * 1024;
/// Most bytes of font programs one page unpacks. A program counts once to be
/// measured and once for every font that uses it. Past it, fonts are read
/// without their programs.
const MAX_FONT_PROGRAM_BYTES_PER_PAGE: u64 = 512 * 1024 * 1024;
/// Counted at least for font data that cannot be decoded: a part of it may
/// have been unpacked before that shows.
const BROKEN_FONT_DATA_BYTES: u64 = 8 * 1024 * 1024;
/// Most steps one page takes to look up fonts, layers and other resources and
/// to look through the values of form fields.
const MAX_LOOKUP_STEPS_PER_PAGE: u64 = 20_000_000;
/// Most fills, lines and pictures one page keeps to tell what shows.
const MAX_PAINTS_PER_PAGE: usize = 400_000;
/// Most points of their outlines one page keeps, curves flattened.
const MAX_PAINT_POINTS_PER_PAGE: usize = 4_000_000;
/// Most text bytes one page's letters may stand for, hidden ones included.
const MAX_GLYPH_TEXT_BYTES_PER_PAGE: usize = 64 * 1024 * 1024;
/// Most text bytes one page returns, the text of its regions included.
const MAX_TEXT_BYTES_PER_PAGE: usize = 8 * 1024 * 1024;
/// Most text bytes one call returns, the text of regions included.
const MAX_TEXT_BYTES_PER_CALL: usize = 64 * 1024 * 1024;
/// Deepest Form XObject nesting.
const MAX_FORM_DEPTH: usize = 64;
/// Deepest `q` nesting.
const MAX_GRAPHICS_STACK: usize = 10_000;
/// Deepest optional-content visibility expression.
const MAX_VISIBILITY_DEPTH: usize = 16;
/// Most annotations one page may have.
const MAX_ANNOTATIONS_PER_PAGE: usize = 10_000;
/// Most objects a page's `/Contents` may be made of.
const MAX_CONTENT_PARTS: usize = 100_000;
/// Most levels a form field's value is looked for above it.
const MAX_FIELD_DEPTH: usize = 32;
/// Most points of clipping paths one page keeps. The shape of further
/// clipping paths is not known, so letters under them are unclear.
const MAX_CLIP_POINTS_PER_PAGE: usize = 2_000_000;
/// Letters are looked up again when something is painted through them as a
/// clip. Most such steps on one page.
const MAX_LETTER_CLIP_CHECKS_PER_PAGE: usize = 50_000_000;
/// The bounds of clipping rectangles are kept this much wider, in points, so
/// that rounding never loses anything.
const CLIP_EDGE_MARGIN: f64 = 0.01;
/// Smallest size, in points, at which a reader can see a letter.
const SMALLEST_LETTER: f64 = 1.0;

/// Which pages to read and which regions to query.
#[derive(Debug, Clone, Default)]
pub struct PageTextOptions {
    /// Zero-based page indexes, in output order. `None` reads every page.
    pub pages: Option<Vec<u32>>,
    /// Regions as percentages of the displayed page; each answers the text
    /// inside it. Their pages must be among the pages read.
    pub regions: Vec<RedactArea>,
    /// Phrases to find in the visible text. Their pages must be among the
    /// pages read.
    pub phrases: Vec<PhraseQuery>,
}

/// A page's box and rotation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageGeometry {
    /// Left edge of the page box (CropBox, else MediaBox) in PDF points.
    pub box_left: f64,
    /// Bottom edge of the page box in PDF points.
    pub box_bottom: f64,
    /// Unrotated page box width in points.
    pub width: f64,
    /// Unrotated page box height in points.
    pub height: f64,
    /// The page's `/Rotate`, clockwise.
    pub rotation: PageRotation,
}

impl PageGeometry {
    /// Rotation in clockwise degrees: 0, 90, 180 or 270.
    pub fn rotation_degrees(&self) -> u16 {
        match self.rotation {
            PageRotation::None => 0,
            PageRotation::Degrees90 => 90,
            PageRotation::Degrees180 => 180,
            PageRotation::Degrees270 => 270,
        }
    }

    /// Width and height of the page as displayed, after rotation.
    pub fn displayed_size(&self) -> (f64, f64) {
        match self.rotation {
            PageRotation::Degrees90 | PageRotation::Degrees270 => (self.height, self.width),
            _ => (self.width, self.height),
        }
    }

    pub(crate) fn bounds(&self) -> BoxPts {
        BoxPts {
            left: self.box_left as f32,
            right: (self.box_left + self.width) as f32,
            bottom: self.box_bottom as f32,
            top: (self.box_bottom + self.height) as f32,
        }
    }

    /// A displayed-percentage region in PDF user space, as redaction maps it.
    pub(crate) fn region_box(&self, area: &RedactArea) -> Option<BoxPts> {
        let (displayed_width, displayed_height) = self.displayed_size();
        let bounds = resolve_rect(&area.rect(), displayed_width, displayed_height)?;
        let mut bounds = derotate_box(
            bounds,
            self.rotation,
            displayed_width as f32,
            displayed_height as f32,
        );
        bounds.left += self.box_left as f32;
        bounds.right += self.box_left as f32;
        bounds.bottom += self.box_bottom as f32;
        bounds.top += self.box_bottom as f32;
        bounds.is_finite_and_nonempty().then_some(bounds)
    }
}

/// How a page failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageFailureKind {
    /// The page uses a construct the reader cannot prove.
    Unsupported,
    /// The page exceeds a size or complexity limit.
    TooLarge,
    /// The page's data cannot be read.
    Unreadable,
}

impl PageFailureKind {
    /// Stable snake_case status for API consumers.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::TooLarge => "too_large",
            Self::Unreadable => "unreadable",
        }
    }
}

/// Why a page gave no result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageFailure {
    /// Page status.
    pub kind: PageFailureKind,
    /// The engine's stable error code ([`PdfCoreError::stable_code`]).
    pub code: &'static str,
    /// Human-readable context; consumers must not branch on this prose.
    pub message: String,
}

impl PageFailure {
    pub(crate) fn from_error(error: &PdfCoreError) -> Self {
        let kind = match error {
            PdfCoreError::ResourceLimit(_) => PageFailureKind::TooLarge,
            PdfCoreError::Unsupported(_) | PdfCoreError::TextUnsupported { .. } => {
                PageFailureKind::Unsupported
            }
            _ => PageFailureKind::Unreadable,
        };
        let mut message = error.to_string();
        if message.len() > 512 {
            let mut end = 512;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message.truncate(end);
        }
        Self {
            kind,
            code: error.stable_code(),
            message,
        }
    }
}

/// Counts of glyphs left out of a page's text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LeftOutText {
    /// Invisible mode, transparent, too small, hidden optional content, or in
    /// the colour of what is behind it.
    pub invisible: u64,
    /// Outside the clipping paths.
    pub clipped: u64,
    /// Painted over by later content.
    pub covered: u64,
    /// Outside the page box.
    pub outside_page: u64,
    /// Visible, but the font gives no Unicode text.
    pub unmapped: u64,
}

/// The text of one page.
#[derive(Debug, Clone, PartialEq)]
pub struct PageText {
    /// Zero-based page index.
    pub page_index: u32,
    /// Page box and rotation; `None` only when they cannot be read.
    pub geometry: Option<PageGeometry>,
    /// Set when the page could not be read, or when it cannot be told what a
    /// reader sees on it; the text is then empty.
    pub failure: Option<PageFailure>,
    /// Visible text in content order; lines end with `\n`.
    pub text: String,
    /// At least one visible glyph has non-blank text.
    pub has_visible_text: bool,
    /// The page shows images and no visible text.
    pub image_only: bool,
    /// The page shows something but no readable text (images, drawings,
    /// outlined text or glyphs without Unicode), its images cover at least a
    /// quarter of the page (a scanned body with a native text header), a good
    /// part of its letters are glyphs without Unicode, or it could not be read.
    pub needs_recognition: bool,
    /// Why the page needs recognition; set exactly when it does.
    pub reason: Option<PageReadReason>,
    /// A comment or form field a reader can see has text of its own, which is
    /// not read.
    pub has_comment_text: bool,
    /// Nothing visible is drawn on the page.
    pub empty: bool,
    /// Visible images on the page.
    pub visible_images: u64,
    /// Glyphs left out of [`Self::text`].
    pub left_out: LeftOutText,
}

/// The text inside one queried region.
#[derive(Debug, Clone, PartialEq)]
pub struct RegionText {
    /// Position of the query in [`PageTextOptions::regions`].
    pub index: usize,
    /// Zero-based page index.
    pub page_index: u32,
    /// Set when the region's page could not be read. Not set when it cannot
    /// be told what a reader sees there: the text is then empty, but the
    /// letters are still counted.
    pub failure: Option<PageFailure>,
    /// Visible text of the glyphs that touch the region.
    pub text: String,
    /// Every glyph touching the region, visible or not, mapped or not.
    pub glyph_count: u64,
    /// Glyphs touching the region that are not visible, or may not be.
    pub hidden_glyph_count: u64,
}

/// The result of [`page_text`].
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentText {
    /// Pages in the document.
    pub page_count: u32,
    /// One entry per requested page.
    pub pages: Vec<PageText>,
    /// One entry per region query.
    pub regions: Vec<RegionText>,
    /// One entry per phrase.
    pub phrases: Vec<PhraseResult>,
}

/// Reads the visible text of the requested pages.
///
/// Document-level problems (not a PDF, password protected, more than
/// [`MAX_PAGES_PER_CALL`] pages requested) return an error. A page that cannot
/// be read reports a [`PageFailure`] and no text.
pub fn page_text(pdf: &[u8], options: &PageTextOptions) -> Result<DocumentText> {
    let loaded = LoadedPdf::load(pdf)?;
    let pages = loaded.select_pages(options.pages.as_deref())?;
    if options.regions.len() > MAX_REGION_QUERIES {
        return Err(PdfCoreError::ResourceLimit(format!(
            "{} region queries exceed the limit of {MAX_REGION_QUERIES}",
            options.regions.len()
        )));
    }
    let selected: BTreeSet<u32> = pages.iter().copied().collect();
    for (index, region) in options.regions.iter().enumerate() {
        if !selected.contains(&region.page_index) {
            return Err(PdfCoreError::InvalidInput(format!(
                "regions[{index}] names page {} which is not among the pages read",
                region.page_index
            )));
        }
        let values = [region.left, region.top, region.width, region.height];
        if values.iter().any(|value| !value.is_finite())
            || region.left < 0.0
            || region.top < 0.0
            || region.width <= 0.0
            || region.height <= 0.0
            || region.left + region.width > 100.0 + 1e-9
            || region.top + region.height > 100.0 + 1e-9
        {
            return Err(PdfCoreError::InvalidInput(format!(
                "regions[{index}] must be a positive area within 0..100 of the displayed page"
            )));
        }
    }

    page_find::validate_phrases(&options.phrases, &selected)?;

    let mut out_pages = Vec::with_capacity(pages.len());
    let mut phrases: Vec<Option<PhraseResult>> = vec![None; options.phrases.len()];
    let mut phrase_lines_left = page_find::MAX_PHRASE_LINES_PER_CALL;
    let mut regions: Vec<Option<RegionText>> = vec![None; options.regions.len()];
    let mut total_text = 0usize;
    for page_index in pages {
        let scan;
        let read = match loaded.scan_page_for_text(page_index) {
            Ok(scanned) => {
                scan = scanned;
                read_page(&scan, page_index, options)
            }
            Err(error) => Err(error),
        };
        let page = match read {
            Ok(read) => {
                total_text = total_text.saturating_add(read.text_bytes);
                if total_text > MAX_TEXT_BYTES_PER_CALL {
                    return Err(PdfCoreError::ResourceLimit(format!(
                        "page text exceeds the {MAX_TEXT_BYTES_PER_CALL} byte limit for one call; read fewer pages or regions"
                    )));
                }
                for region in read.regions {
                    let index = region.index;
                    regions[index] = Some(region);
                }
                for (index, phrase) in options.phrases.iter().enumerate() {
                    if phrase.page_index == page_index {
                        phrases[index] = Some(PhraseResult {
                            index,
                            page_index,
                            reason: read.page.reason,
                            places: match &read.search {
                                Some(search) => {
                                    search.find(&phrase.text, &mut phrase_lines_left)?
                                }
                                None => Vec::new(),
                            },
                        });
                    }
                }
                read.page
            }
            Err(error) => {
                let failure = PageFailure::from_error(&error);
                let reason = PageReadReason::from_error(&error);
                for (index, phrase) in options.phrases.iter().enumerate() {
                    if phrase.page_index == page_index {
                        phrases[index] = Some(PhraseResult {
                            index,
                            page_index,
                            reason: Some(reason),
                            places: Vec::new(),
                        });
                    }
                }
                for (index, region) in options.regions.iter().enumerate() {
                    if region.page_index == page_index {
                        regions[index] = Some(RegionText {
                            index,
                            page_index,
                            failure: Some(failure.clone()),
                            text: String::new(),
                            glyph_count: 0,
                            hidden_glyph_count: 0,
                        });
                    }
                }
                PageText {
                    page_index,
                    geometry: loaded.geometry(page_index).ok(),
                    failure: Some(failure),
                    text: String::new(),
                    has_visible_text: false,
                    image_only: false,
                    needs_recognition: true,
                    reason: Some(reason),
                    has_comment_text: false,
                    empty: false,
                    visible_images: 0,
                    left_out: LeftOutText::default(),
                }
            }
        };
        out_pages.push(page);
    }
    Ok(DocumentText {
        page_count: loaded.page_count(),
        pages: out_pages,
        regions: regions.into_iter().flatten().collect(),
        phrases: phrases.into_iter().flatten().collect(),
    })
}

/// What one page answers.
struct ReadPage<'a> {
    page: PageText,
    regions: Vec<RegionText>,
    /// Bytes of its text and of the text of its regions.
    text_bytes: usize,
    /// Set when there are phrases to find on the page.
    search: Option<PhraseSearch<'a>>,
}

/// The text of a page and of its regions, which together may not pass the
/// page's limit, and the page prepared for its phrases.
fn read_page<'a>(
    scan: &'a PageScan,
    page_index: u32,
    options: &PageTextOptions,
) -> Result<ReadPage<'a>> {
    let summary = scan.summary();
    let text = scan.visible_text()?;
    let mut text_bytes = text.len();
    let mut regions = Vec::new();
    for (index, area) in options.regions.iter().enumerate() {
        if area.page_index == page_index {
            let region = scan.region_text(
                index,
                area,
                MAX_TEXT_BYTES_PER_PAGE.saturating_sub(text_bytes),
            )?;
            text_bytes += region.text.len();
            regions.push(region);
        }
    }
    // Without a clear view of the page no phrase has a place.
    let has_phrases = !scan.unclear
        && options
            .phrases
            .iter()
            .any(|phrase| phrase.page_index == page_index);
    let search = has_phrases.then(|| PhraseSearch::new(scan)).transpose()?;
    Ok(ReadPage {
        search,
        page: PageText {
            page_index,
            geometry: Some(scan.geometry),
            image_only: summary.failure.is_none()
                && !summary.has_visible_text
                && summary.visible_images > 0,
            failure: summary.failure,
            text,
            has_visible_text: summary.has_visible_text,
            needs_recognition: summary.needs_recognition,
            reason: summary.reason,
            has_comment_text: summary.has_comment_text,
            empty: summary.empty,
            visible_images: summary.visible_images,
            left_out: summary.left_out,
        },
        regions,
        text_bytes,
    })
}

// ---------------------------------------------------------------------------
// Decoding for page text and page images
//
// Redaction refuses everything it cannot prove with one kind of error. A page
// that is only read says which of three it was: past a limit, broken, or not
// known.
// ---------------------------------------------------------------------------

fn too_complex(page_index: u32, message: impl std::fmt::Display) -> PdfCoreError {
    PdfCoreError::ResourceLimit(format!("page {page_index}: {message}"))
}

fn damaged(page_index: u32, message: impl std::fmt::Display) -> PdfCoreError {
    PdfCoreError::Lopdf(lopdf::Error::Syntax(format!(
        "page {page_index}: {message}"
    )))
}

/// How a compressed stream ends.
enum Inflated {
    Complete,
    TooLong,
    Broken,
}

/// Inflates a zlib stream without keeping it: how it ends, and its length.
fn inflate_check(input: &[u8], limit: usize) -> (Inflated, u64) {
    let mut decoder = Decompress::new(true);
    let mut buffer = vec![0u8; 32 * 1024];
    loop {
        let read = usize::try_from(decoder.total_in()).unwrap_or(usize::MAX);
        let written = decoder.total_out();
        let rest = input.get(read..).unwrap_or_default();
        let status = decoder.decompress(rest, &mut buffer, FlushDecompress::None);
        if decoder.total_out() > limit as u64 {
            return (Inflated::TooLong, decoder.total_out());
        }
        match status {
            Ok(Status::StreamEnd) if decoder.total_in() == input.len() as u64 => {
                return (Inflated::Complete, decoder.total_out());
            }
            Ok(Status::Ok | Status::BufError)
                if decoder.total_in() > read as u64 || decoder.total_out() > written => {}
            _ => return (Inflated::Broken, decoder.total_out()),
        }
    }
}

/// The decoded data of one content stream, as redaction decodes it. Flate
/// data written as ASCII 85 text is read too, as ReportLab makes it; redaction
/// refuses that.
fn stream_content(stream: &Stream, page_index: u32, label: &str, limit: usize) -> Result<Vec<u8>> {
    let as_text = !stream.dict.has(b"DecodeParms")
        && stream.filters().is_ok_and(|filters| {
            filters.as_slice() == [b"ASCII85Decode".as_slice(), b"FlateDecode"]
        });
    if as_text {
        let data = ascii_85(&stream.content, limit)
            .map_err(|_| damaged(page_index, format!("{label} is broken or cut off")))?;
        if data.len() > limit {
            return Err(too_complex(page_index, format!("{label} is too long")));
        }
        let mut dict = Dictionary::new();
        dict.set("Filter", "FlateDecode");
        return flate_content(&Stream::new(dict, data), page_index, label, limit);
    }
    flate_content(stream, page_index, label, limit)
}

/// The decoded data of a content stream that is plain or Flate data.
fn flate_content(stream: &Stream, page_index: u32, label: &str, limit: usize) -> Result<Vec<u8>> {
    let error = match rp::strict_stream_content(stream, page_index, label, limit) {
        Ok(data) => return Ok(data),
        Err(error) => error,
    };
    if !stream.dict.has(b"Filter") {
        // Plain data is only ever refused for its size.
        return Err(too_complex(page_index, format!("{label} is too long")));
    }
    let known = !stream.dict.has(b"DecodeParms")
        && stream
            .filters()
            .is_ok_and(|filters| filters.as_slice() == [b"FlateDecode".as_slice()]);
    if !known {
        return Err(error);
    }
    Err(match inflate_check(&stream.content, limit).0 {
        Inflated::TooLong => too_complex(page_index, format!("{label} is too long")),
        Inflated::Broken => damaged(page_index, format!("{label} is broken or cut off")),
        // Complete, and still refused: it is made of too many parts.
        Inflated::Complete => too_complex(page_index, format!("{label} has too many blocks")),
    })
}

/// How many bytes a stream of a font decodes to, its stored ones included.
/// Data in other filters than one Flate is decoded for that, within a limit.
fn decoded_length(document: &Document, stream: &Stream) -> u64 {
    let length = stream.content.len() as u64;
    if !stream.dict.has(b"Filter") {
        return length;
    }
    match stream.filters() {
        Ok(filters) if filters.as_slice() == [b"FlateDecode".as_slice()] => {
            let limit = usize::try_from(MAX_FONT_BYTES_PER_PAGE).unwrap_or(usize::MAX);
            length + inflate_check(&stream.content, limit).1
        }
        _ => match decode_bounded(document, stream, Leftovers::Skip) {
            Ok(data) => length + data.len() as u64,
            Err(DecodeError::Limit) => u64::MAX,
            Err(DecodeError::Unsupported(_)) => {
                length.saturating_mul(16).max(BROKEN_FONT_DATA_BYTES)
            }
        },
    }
}

/// The bytes of data that reading `font` unpacks: its character maps, its drawn
/// letters and its program, where boxes or codes come from it. The size of its lists is added.
/// More than [`MAX_FONT_BYTES_PER_PAGE`] is a font that must not be read.
pub(crate) fn font_data_bytes(document: &Document, font: &Object) -> u64 {
    let Ok(font) = document
        .dereference(font)
        .and_then(|(_, font)| font.as_dict())
    else {
        return 0;
    };
    let descendant = entry(document, font, b"DescendantFonts")
        .and_then(|object| object.as_array().ok())
        .and_then(|fonts| document.dereference(fonts.first()?).ok())
        .and_then(|(_, object)| object.as_dict().ok());
    let mut bytes = 0u64;
    let mut add = |object: Option<&Object>| {
        bytes = bytes.saturating_add(match object {
            Some(Object::Stream(stream)) => decoded_length(document, stream),
            Some(Object::Array(items)) => items
                .iter()
                .map(|item| match document.dereference(item) {
                    Ok((_, Object::Array(inner))) => 16 * (1 + inner.len() as u64),
                    _ => 16,
                })
                .sum(),
            _ => 0,
        });
    };
    for dict in [Some(font), descendant].into_iter().flatten() {
        for key in [
            b"ToUnicode".as_slice(),
            b"Encoding",
            b"CIDToGIDMap",
            b"Widths",
            b"W",
            b"W2",
        ] {
            add(entry(document, dict, key));
        }
        for (part, key) in [
            (b"Encoding".as_slice(), b"Differences".as_slice()),
            (b"FontDescriptor", b"FontFile2"),
        ] {
            let part = entry(document, dict, part).and_then(|object| object.as_dict().ok());
            add(part.and_then(|part| entry(document, part, key)));
        }
    }
    add(descendant
        .and_then(|font| entry(document, font, b"FontDescriptor")?.as_dict().ok())
        .and_then(|descriptor| entry(document, descriptor, b"FontFile3")));
    add(crate::redact_fonts::encoding_program(document, font)
        .and_then(|program| document.dereference(program).ok())
        .map(|(_, program)| program));
    let letters = entry(document, font, b"CharProcs").and_then(|object| object.as_dict().ok());
    for (_, letter) in letters.into_iter().flat_map(|letters| letters.iter()) {
        add(document.dereference(letter).ok().map(|(_, letter)| letter));
    }
    bytes
}

/// The work of unpacking a font program, and whether page reading opens it:
/// only plain and simple Flate data of a length measured here.
fn program_size(stream: &Stream) -> (u64, bool) {
    let length = stream.content.len() as u64;
    let plain = (length, length <= MAX_FONT_PROGRAM_BYTES as u64);
    if !stream.dict.has(b"Filter") {
        return plain;
    }
    let predicted = stream
        .dict
        .get(b"DecodeParms")
        .and_then(Object::as_dict)
        .is_ok_and(|parms| parms.has(b"Predictor"));
    match stream.filters() {
        Ok(filters) if filters.as_slice() == [b"FlateDecode".as_slice()] && !predicted => {
            let (end, unpacked) = inflate_check(&stream.content, MAX_FONT_PROGRAM_BYTES);
            // Data without a readable start is not a font.
            let fits = !matches!(end, Inflated::TooLong) && unpacked > 0;
            (length + unpacked, fits)
        }
        Ok(_) => (length, false),
        // The filter is not a name: the data is taken as it is.
        Err(_) => plain,
    }
}

/// A copy of a Type 0 font that is read without its font program: its letters
/// then have the size the PDF gives them, as in fonts of other types. `None`
/// when the font is not built as it should be; it is refused before its program
/// matters.
fn without_program(document: &Document, font: &Dictionary) -> Option<Object> {
    let fonts = entry(document, font, b"DescendantFonts")?.as_array().ok()?;
    let [descendant] = fonts.as_slice() else {
        return None;
    };
    let mut descendant = document
        .dereference(descendant)
        .ok()?
        .1
        .as_dict()
        .ok()?
        .clone();
    let descriptor = entry(document, &descendant, b"FontDescriptor");
    if let Some(mut descriptor) = descriptor.and_then(|object| object.as_dict().cloned().ok()) {
        descriptor.remove(b"FontFile2");
        descriptor.remove(b"FontFile3");
        descendant.set("FontDescriptor", descriptor);
    }
    let mut font = font.clone();
    font.set(
        "DescendantFonts",
        Object::Array(vec![Object::Dictionary(descendant)]),
    );
    Some(Object::Dictionary(font))
}

/// The decoded content of a page, its parts joined.
fn page_content(document: &Document, page_id: ObjectId, page_index: u32) -> Result<Vec<u8>> {
    let page = document
        .get_dictionary(page_id)
        .map_err(|error| damaged(page_index, format!("page cannot be read: {error}")))?;
    let mut bytes = Vec::new();
    let Ok(contents) = page.get(b"Contents") else {
        return Ok(bytes);
    };
    let mut seen = BTreeSet::new();
    let mut parts = 0usize;
    let mut waiting = vec![contents];
    while let Some(object) = waiting.pop() {
        parts += 1;
        if parts > MAX_CONTENT_PARTS {
            return Err(too_complex(page_index, "/Contents has too many parts"));
        }
        let (id, resolved) = document.dereference(object).map_err(|error| {
            damaged(
                page_index,
                format!("a part of /Contents is missing: {error}"),
            )
        })?;
        match resolved {
            Object::Stream(stream) => {
                if id.is_some_and(|id| !seen.insert(id)) {
                    return Err(rp::unsupported(
                        page_index,
                        "page /Contents repeats the same stream reference",
                    ));
                }
                let room = rp::MAX_DECODED_CONTENT_BYTES
                    .checked_sub(bytes.len() + 1)
                    .ok_or_else(|| too_complex(page_index, "page content is too long"))?;
                let data = stream_content(stream, page_index, "page content stream", room)?;
                bytes
                    .try_reserve(data.len() + 1)
                    .map_err(|_| too_complex(page_index, "page content is too long"))?;
                bytes.extend_from_slice(&data);
                bytes.push(b'\n');
            }
            Object::Array(items) => {
                if waiting.len() + items.len() > MAX_CONTENT_PARTS {
                    return Err(too_complex(page_index, "/Contents has too many parts"));
                }
                waiting.extend(items.iter().rev());
            }
            _ => {
                return Err(rp::unsupported(
                    page_index,
                    "page /Contents contains an object that is neither a stream nor an array of streams",
                ));
            }
        }
    }
    Ok(bytes)
}

/// The operations of decoded content, as redaction reads them.
fn content_operations(bytes: &[u8], page_index: u32, label: &str) -> Result<Content> {
    rp::decode_content_strict(bytes, page_index, label).map_err(|error| {
        match rp::content_refusal(bytes) {
            ContentRefusal::Limit => {
                too_complex(page_index, format!("{label} has too many operations"))
            }
            ContentRefusal::Damaged => damaged(page_index, format!("{label} is broken or cut off")),
            ContentRefusal::Unsupported => error,
        }
    })
}

// ---------------------------------------------------------------------------
// Document loading shared with page images
// ---------------------------------------------------------------------------

pub(crate) struct LoadedPdf {
    pub(crate) document: Document,
    pages: Vec<ObjectId>,
    optional_content: OptionalContent,
}

impl LoadedPdf {
    pub(crate) fn load(pdf: &[u8]) -> Result<Self> {
        Self::of(crate::meta::load_for_read(pdf)?)
    }

    pub(crate) fn of(document: Document) -> Result<Self> {
        let pages: Vec<ObjectId> = document.get_pages().values().copied().collect();
        if pages.is_empty() {
            return Err(PdfCoreError::InvalidInput("PDF has zero pages".to_string()));
        }
        if u32::try_from(pages.len()).is_err() {
            return Err(PdfCoreError::Unsupported(
                "PDF has more pages than the page API can address".to_string(),
            ));
        }
        let optional_content = OptionalContent::read(&document);
        Ok(Self {
            document,
            pages,
            optional_content,
        })
    }

    pub(crate) fn page_count(&self) -> u32 {
        self.pages.len() as u32
    }

    /// Validates a page selection; `None` selects every page.
    pub(crate) fn select_pages(&self, requested: Option<&[u32]>) -> Result<Vec<u32>> {
        let count = self.pages.len();
        let pages: Vec<u32> = match requested {
            None => (0..self.page_count()).collect(),
            Some(pages) => {
                if pages.is_empty() {
                    return Err(PdfCoreError::InvalidInput(
                        "pages must list at least one page".to_string(),
                    ));
                }
                let mut seen = BTreeSet::new();
                for page in pages {
                    if *page as usize >= count {
                        let label = if count == 1 { "page" } else { "pages" };
                        return Err(PdfCoreError::InvalidInput(format!(
                            "page index {page} is out of range (document has {count} {label})"
                        )));
                    }
                    if !seen.insert(*page) {
                        return Err(PdfCoreError::InvalidInput(format!(
                            "page index {page} is listed more than once"
                        )));
                    }
                }
                pages.to_vec()
            }
        };
        if pages.len() > MAX_PAGES_PER_CALL {
            return Err(PdfCoreError::ResourceLimit(format!(
                "{} pages requested; read at most {MAX_PAGES_PER_CALL} pages per call",
                pages.len()
            )));
        }
        Ok(pages)
    }

    pub(crate) fn page_id(&self, page_index: u32) -> Result<ObjectId> {
        self.pages.get(page_index as usize).copied().ok_or_else(|| {
            PdfCoreError::InvalidInput(format!(
                "page index {page_index} is out of range (document has {} pages)",
                self.pages.len()
            ))
        })
    }

    pub(crate) fn geometry(&self, page_index: u32) -> Result<PageGeometry> {
        let page_id = self.page_id(page_index)?;
        let (box_left, box_bottom, width, height) =
            rp::page_box(&self.document, page_id, page_index)?;
        let rotation = rp::page_rotation(&self.document, page_id, page_index)?;
        let geometry = PageGeometry {
            box_left,
            box_bottom,
            width,
            height,
            rotation,
        };
        if !geometry.bounds().is_finite_and_nonempty() {
            return Err(rp::unsupported(
                page_index,
                "page dimensions exceed supported coordinate precision",
            ));
        }
        Ok(geometry)
    }

    /// Walks everything one page draws, Form XObjects and the drawings of
    /// comments and form fields included.
    pub(crate) fn scan_page(&self, page_index: u32) -> Result<PageScan> {
        self.scan(page_index, true)
    }

    /// The same without judging what a reader sees of each picture.
    pub(crate) fn scan_page_for_text(&self, page_index: u32) -> Result<PageScan> {
        self.scan(page_index, false)
    }

    fn scan(&self, page_index: u32, judge_pictures: bool) -> Result<PageScan> {
        let geometry = self.geometry(page_index)?;
        let mut scanner = self.scanner(page_index, geometry)?;
        scanner.walk_page()?;
        scanner.judge(judge_pictures)?;
        let scan = PageScan {
            page_index,
            geometry,
            unclear: scanner
                .glyphs
                .iter()
                .any(|glyph| glyph.visibility == GlyphVisibility::Unclear),
            glyphs: scanner.glyphs,
            glyph_text: scanner.glyph_text,
            lines: scanner.lines,
            images: scanner.images,
            left_out_images: scanner.left_out_images,
            other_content: scanner.other_content,
            comment_text: scanner.comment_text,
        };
        scan.check_text_size()?;
        Ok(scan)
    }

    /// Reads a page from its start. Nothing is read yet.
    fn scanner(&self, page_index: u32, geometry: PageGeometry) -> Result<Scanner<'_>> {
        if geometry.width.max(geometry.height) > MAX_PAGE_SIDE {
            return Err(too_complex(page_index, "the page is too large"));
        }
        Ok(Scanner {
            document: &self.document,
            page_id: self.page_id(page_index)?,
            page_index,
            page_bounds: geometry.bounds(),
            optional_content: &self.optional_content,
            seq: 0,
            operations: 0,
            content_bytes: 0,
            steps: Cell::new(0),
            fonts: BTreeMap::new(),
            font_stream_bytes: BTreeMap::new(),
            font_bytes: 0,
            programs: BTreeMap::new(),
            program_bytes: 0,
            letters: 0,
            glyphs: Vec::new(),
            glyph_text: String::new(),
            looks: Vec::new(),
            lines: Vec::new(),
            images: Vec::new(),
            picture_places: Vec::new(),
            left_out_images: 0,
            paints: Vec::new(),
            paint_points: 0,
            groups: vec![Group::PAGE],
            masks: Vec::new(),
            clip_points: 0,
            letter_clip_checks: 0,
            other_content: false,
            unclear_layers: 0,
            in_comment: false,
            keeps_comment_letters: false,
            comment_letters: false,
            comment_text: false,
            form_stack: Vec::new(),
        })
    }
}

/// Font data kept from page to page while letters are read.
const MAX_KEPT_FONT_BYTES: u64 = 64 * 1024 * 1024;
/// How much work an operation is, counted as bytes.
const OPERATION_WORK: u64 = 64;

/// Reads where the letters of pages stand and what they mean, without judging
/// what a reader sees. The letters of comments and form fields count too.
pub(crate) struct LetterReader<'a> {
    pdf: &'a LoadedPdf,
    fonts: BTreeMap<*const Object, Option<Rc<PageFont<'a>>>>,
    kept_bytes: u64,
}

impl<'a> LetterReader<'a> {
    pub(crate) fn new(pdf: &'a LoadedPdf) -> Self {
        Self {
            pdf,
            fonts: BTreeMap::new(),
            kept_bytes: 0,
        }
    }

    /// The letters of a page in drawing order. Takes what they cost from
    /// `work`, also when the page cannot be read.
    pub(crate) fn letters(&mut self, page_index: u32, work: &mut u64) -> Result<Vec<PlacedLetter>> {
        if *work == 0 {
            return Ok(Vec::new());
        }
        let mut scanner = self
            .pdf
            .scanner(page_index, self.pdf.geometry(page_index)?)?;
        scanner.keeps_comment_letters = true;
        scanner.fonts = std::mem::take(&mut self.fonts);
        let walked = scanner.walk_page();
        let font_bytes = scanner.font_bytes.saturating_add(scanner.program_bytes);
        let done = (scanner.content_bytes as u64)
            .saturating_add(scanner.operations as u64 * OPERATION_WORK)
            .saturating_add(font_bytes)
            .saturating_add(scanner.steps.get());
        *work = work.saturating_sub(done);
        self.kept_bytes = self.kept_bytes.saturating_add(font_bytes);
        if self.kept_bytes <= MAX_KEPT_FONT_BYTES {
            self.fonts = std::mem::take(&mut scanner.fonts);
        } else {
            self.kept_bytes = 0;
        }
        walked?;
        Ok(scanner
            .glyphs
            .iter()
            .map(|glyph| {
                let text = glyph.text.and_then(|(start, length)| {
                    let start = start as usize;
                    scanner.glyph_text.get(start..start + length as usize)
                });
                PlacedLetter::new(glyph.baseline, text)
            })
            .collect())
    }
}

// ---------------------------------------------------------------------------
// Optional content
// ---------------------------------------------------------------------------

/// The default optional-content configuration (`/OCProperties /D`).
struct OptionalContent {
    on: BTreeSet<ObjectId>,
    off: BTreeSet<ObjectId>,
    /// Groups a viewer turns off by itself because of what they are for
    /// (`/AS`), such as layers that are only printed.
    off_in_viewer: BTreeSet<ObjectId>,
    /// Groups that `/AS` turns on instead. Not every viewer follows it, so one
    /// that is off otherwise may show or not.
    on_in_viewer: BTreeSet<ObjectId>,
    base_off: bool,
}

impl OptionalContent {
    fn read(document: &Document) -> Self {
        let mut config = Self {
            on: BTreeSet::new(),
            off: BTreeSet::new(),
            off_in_viewer: BTreeSet::new(),
            on_in_viewer: BTreeSet::new(),
            base_off: false,
        };
        let Some(default) = document
            .catalog()
            .ok()
            .and_then(|catalog| catalog.get(b"OCProperties").ok())
            .and_then(|object| document.dereference(object).ok())
            .and_then(|(_, object)| object.as_dict().ok())
            .and_then(|properties| properties.get(b"D").ok())
            .and_then(|object| document.dereference(object).ok())
            .and_then(|(_, object)| object.as_dict().ok())
        else {
            return config;
        };
        config.base_off = default
            .get(b"BaseState")
            .ok()
            .and_then(|object| document.dereference(object).ok())
            .and_then(|(_, object)| object.as_name().ok())
            == Some(b"OFF".as_slice());
        for (key, set) in [
            (b"ON".as_slice(), &mut config.on),
            (b"OFF", &mut config.off),
        ] {
            if let Some(array) = default
                .get(key)
                .ok()
                .and_then(|object| document.dereference(object).ok())
                .and_then(|(_, object)| object.as_array().ok())
            {
                for item in array.iter().take(100_000) {
                    set.extend(layer_id(document, item));
                }
            }
        }
        config.read_usage(document, default);
        config
    }

    /// Reads the usage application dictionaries (`/AS`) for viewing: the groups
    /// whose usage says OFF in one of the named categories, and those where one
    /// says ON. What depends on the zoom, the language or the user is left
    /// alone.
    fn read_usage(&mut self, document: &Document, default: &Dictionary) {
        let Some(rules) = entry(document, default, b"AS").and_then(|object| object.as_array().ok())
        else {
            return;
        };
        let mut left = 100_000usize;
        for rule in rules {
            let Some(rule) = document
                .dereference(rule)
                .ok()
                .and_then(|(_, object)| object.as_dict().ok())
            else {
                continue;
            };
            if entry(document, rule, b"Event").and_then(|object| object.as_name().ok())
                != Some(b"View".as_slice())
            {
                continue;
            }
            let categories: Vec<(&[u8], &[u8])> = entry(document, rule, b"Category")
                .and_then(|object| object.as_array().ok())
                .into_iter()
                .flatten()
                .take(16)
                .filter_map(|name| match name.as_name().ok()? {
                    b"View" => Some((b"View".as_slice(), b"ViewState".as_slice())),
                    b"Print" => Some((b"Print".as_slice(), b"PrintState".as_slice())),
                    b"Export" => Some((b"Export".as_slice(), b"ExportState".as_slice())),
                    _ => None,
                })
                .collect();
            let groups = entry(document, rule, b"OCGs")
                .and_then(|object| object.as_array().ok())
                .into_iter()
                .flatten();
            for group in groups {
                if left == 0 {
                    return;
                }
                left -= 1;
                let Some(id) = layer_id(document, group) else {
                    continue;
                };
                let usage = document
                    .get_dictionary(id)
                    .ok()
                    .and_then(|group| entry(document, group, b"Usage"))
                    .and_then(|object| object.as_dict().ok());
                let says = |wanted: &[u8]| {
                    usage.is_some_and(|usage| {
                        categories.iter().any(|(category, state)| {
                            entry(document, usage, category)
                                .and_then(|object| object.as_dict().ok())
                                .and_then(|category| entry(document, category, state))
                                .and_then(|object| object.as_name().ok())
                                == Some(wanted)
                        })
                    })
                };
                if says(b"OFF") {
                    self.off_in_viewer.insert(id);
                } else if says(b"ON") {
                    self.on_in_viewer.insert(id);
                }
            }
        }
    }

    /// Whether the layer `object` refers to is on. `None` when that cannot be
    /// told: it is not a layer, or only viewers that follow `/AS` turn it on.
    /// With `follows` false, the viewer does not turn layers off through `/AS`.
    fn layer(&self, document: &Document, object: &Object, follows: bool) -> Option<bool> {
        let (id, resolved) = document.dereference(object).ok()?;
        let off = id.is_some_and(|id| self.off.contains(&id));
        let on = id.is_some_and(|id| self.on.contains(&id));
        let is_layer = match entry(document, resolved.as_dict().ok()?, b"Type") {
            Some(kind) => kind.as_name().ok() == Some(b"OCG".as_slice()),
            // Without a type it is one when the configuration lists it.
            None => off || on,
        };
        if !is_layer {
            return None;
        }
        if id.is_some_and(|id| self.off_in_viewer.contains(&id)) && follows {
            return Some(false);
        }
        if !off && (on || !self.base_off) {
            return Some(true);
        }
        if id.is_some_and(|id| self.on_in_viewer.contains(&id)) {
            return None;
        }
        Some(false)
    }

    /// Whether an optional-content group or membership dictionary is visible.
    /// `None` when that cannot be told: it may then show or not.
    /// Every group and expression looked at is counted in `steps`; past the
    /// page's limit the answer means nothing and the page is refused.
    fn visible(&self, document: &Document, object: &Object, steps: &Cell<u64>) -> Option<bool> {
        let shows = self.visible_in(document, object, true, steps)?;
        // A layer that `/AS` turns off can turn another one on, by a rule such
        // as `/Not`. A viewer that does not follow `/AS` then hides that one.
        if shows
            && !self.off_in_viewer.is_empty()
            && self.visible_in(document, object, false, steps) != Some(true)
        {
            return None;
        }
        Some(shows)
    }

    /// The same for one kind of viewer: see [`Self::layer`] for `follows`.
    fn visible_in(
        &self,
        document: &Document,
        object: &Object,
        follows: bool,
        steps: &Cell<u64>,
    ) -> Option<bool> {
        let (_, resolved) = document.dereference(object).ok()?;
        if matches!(resolved, Object::Null) {
            // The same as no entry at all.
            return Some(true);
        }
        let dict = resolved.as_dict().ok()?;
        let kind = entry(document, dict, b"Type").and_then(|kind| kind.as_name().ok());
        if kind != Some(b"OCMD".as_slice()) {
            return self.layer(document, object, follows);
        }
        if let Ok(expression) = dict.get(b"VE") {
            let (_, resolved) = document.dereference(expression).ok()?;
            match resolved {
                Object::Null => {}
                Object::Array(_) => return self.expression(document, resolved, 1, follows, steps),
                _ => return None,
            }
        }
        let groups: Vec<&Object> = match dict.get(b"OCGs") {
            Err(_) => Vec::new(),
            Ok(object) => match document.dereference(object) {
                Ok((_, Object::Array(items))) => items.iter().collect(),
                _ => vec![object],
            },
        };
        if !take_steps(steps, groups.len()) {
            return None;
        }
        // Empty entries and references to nothing do not count.
        let mut states = groups
            .into_iter()
            .filter(|group| {
                !matches!(
                    document.dereference(group),
                    Ok((_, Object::Null)) | Err(lopdf::Error::ObjectNotFound(_))
                )
            })
            .map(|group| self.layer(document, group, follows))
            .peekable();
        if states.peek().is_none() {
            return Some(true);
        }
        match entry(document, dict, b"P").map(|policy| policy.as_name().ok()) {
            None | Some(Some(b"AnyOn")) => any_on(states),
            Some(Some(b"AllOn")) => all_on(states),
            Some(Some(b"AnyOff")) => all_on(states).map(|on| !on),
            Some(Some(b"AllOff")) => any_on(states).map(|on| !on),
            Some(_) => None,
        }
    }

    /// The value of a visibility expression: a layer, or a list of an operator
    /// and its operands. `None` when it cannot be told, also past the depth
    /// limit and for an operator that is not known. It is never `false` then,
    /// as `/Not` would turn that into "visible".
    fn expression(
        &self,
        document: &Document,
        object: &Object,
        depth: usize,
        follows: bool,
        steps: &Cell<u64>,
    ) -> Option<bool> {
        if depth > MAX_VISIBILITY_DEPTH || !take_steps(steps, 1) {
            return None;
        }
        let (_, resolved) = document.dereference(object).ok()?;
        let Object::Array(items) = resolved else {
            return self.layer(document, object, follows);
        };
        let (operator, operands) = items.split_first()?;
        let operator = document.dereference(operator).ok()?.1.as_name().ok()?;
        if operands.is_empty() {
            return None;
        }
        let mut values = operands
            .iter()
            .map(|item| self.expression(document, item, depth + 1, follows, steps));
        match operator {
            b"And" => all_on(values),
            b"Or" => any_on(values),
            b"Not" if operands.len() == 1 => values.next()?.map(|value| !value),
            _ => None,
        }
    }
}

/// Whether all of `states` are on. One that cannot be told matters only when
/// none of the others is off.
fn all_on(states: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    let mut all = Some(true);
    for state in states {
        match state {
            Some(true) => {}
            Some(false) => return Some(false),
            None => all = None,
        }
    }
    all
}

/// Whether any of `states` is on, in the same way.
fn any_on(states: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    all_on(states.map(|state| state.map(|on| !on))).map(|none| !none)
}

/// The object a list of layers names, followed to its end.
fn layer_id(document: &Document, item: &Object) -> Option<ObjectId> {
    document.dereference(item).ok()?.0
}

// ---------------------------------------------------------------------------
// Page scan
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GlyphVisibility {
    Visible,
    Invisible,
    Clipped,
    OutsidePage,
    Covered,
    /// It cannot be told whether a reader sees it.
    Unclear,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ScannedGlyph {
    /// Where it comes in the painting order.
    seq: u64,
    /// Its string's index in [`Scanner::looks`].
    look: u32,
    /// Used only as a clip (rendering mode 7): it is seen when something is
    /// painted through it.
    clip_only: bool,
    pub(crate) bounds: BoxPts,
    /// Where it is judged.
    ink: InkPlace,
    pub(crate) visibility: GlyphVisibility,
    /// Start and length in [`PageScan::glyph_text`]; `None` when unmapped.
    text: Option<(u32, u32)>,
    origin: (f64, f64),
    end: (f64, f64),
    em: f64,
    /// Where the letter stands on its baseline, text rise included.
    pub(crate) baseline: (f64, f64),
    /// From the baseline to one font size above it, in user space.
    pub(crate) up: (f64, f64),
    /// How much of its box the bounds of the clip and the page leave, up to 1.
    pub(crate) unclipped: f32,
    /// A form draws it, not the page itself.
    pub(crate) in_form: bool,
}

impl ScannedGlyph {
    /// Where the pen stands before and after the letter, without text rise.
    pub(crate) fn pens(&self) -> ((f64, f64), (f64, f64)) {
        (self.origin, self.end)
    }

    pub(crate) fn direction(&self) -> (f64, f64) {
        let dx = self.end.0 - self.origin.0;
        let dy = self.end.1 - self.origin.1;
        let length = dx.hypot(dy);
        if length > 1e-9 && length.is_finite() {
            (dx / length, dy / length)
        } else {
            (1.0, 0.0)
        }
    }
}

/// Where an image's data lives.
#[derive(Debug, Clone)]
pub(crate) enum ImageData {
    /// An indirect image XObject.
    Indirect(ObjectId),
    /// A direct image XObject or an inline image.
    Owned(Box<Stream>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageKind {
    XObject,
    Inline,
}

/// How much of a picture a reader sees. Its own mask does not count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageVisibility {
    /// All of it, a strip of up to 1 pt aside.
    Shown,
    /// Something cuts a part away or is painted over it.
    PartlyHidden,
    /// It cannot be told.
    Unclear,
}

/// One visible image drawn on a page.
#[derive(Debug, Clone)]
pub(crate) struct ScannedImage {
    pub(crate) kind: ImageKind,
    pub(crate) data: ImageData,
    /// The CTM at the time of drawing: image space (unit square) to user space.
    pub(crate) matrix: Matrix,
    /// Bounding box of the placed unit square in user space.
    pub(crate) placed: BoxPts,
    /// The part of [`Self::placed`] that can show: inside the page box and
    /// the bounds of the clipping in force. Never smaller than what shows.
    shown: BoxPts,
    pub(crate) visibility: ImageVisibility,
}

impl ScannedImage {
    pub(crate) fn stream<'a>(&'a self, document: &'a Document) -> Result<&'a Stream> {
        match &self.data {
            ImageData::Owned(stream) => Ok(stream.as_ref()),
            ImageData::Indirect(id) => document
                .get_object(*id)
                .and_then(Object::as_stream)
                .map_err(|error| {
                    PdfCoreError::Unsupported(format!("image object cannot be read: {error}"))
                }),
        }
    }
}

pub(crate) struct PageSummary {
    pub(crate) has_visible_text: bool,
    /// Whether the page has a reason.
    pub(crate) needs_recognition: bool,
    pub(crate) reason: Option<PageReadReason>,
    /// Set when the page was walked but cannot be read, because a letter on
    /// it is unclear. The pictures of such a page are still listed.
    pub(crate) failure: Option<PageFailure>,
    pub(crate) has_comment_text: bool,
    pub(crate) empty: bool,
    pub(crate) visible_images: u64,
    pub(crate) left_out: LeftOutText,
}

/// Everything one page draws that the page APIs need.
pub(crate) struct PageScan {
    page_index: u32,
    pub(crate) geometry: PageGeometry,
    pub(crate) glyphs: Vec<ScannedGlyph>,
    glyph_text: String,
    /// The line of each shown string.
    lines: Vec<TextLine>,
    pub(crate) images: Vec<ScannedImage>,
    pub(crate) left_out_images: u64,
    other_content: bool,
    /// Whether a reader sees some letter cannot be told.
    unclear: bool,
    comment_text: bool,
}

impl PageScan {
    pub(crate) fn text_of(&self, glyph: &ScannedGlyph) -> Option<&str> {
        let (start, len) = glyph.text?;
        self.glyph_text
            .get(start as usize..start as usize + len as usize)
    }

    /// The line that a letter of this page stands on.
    pub(crate) fn line_of(&self, glyph: &ScannedGlyph) -> TextLine {
        self.lines[glyph.look as usize]
    }

    /// Every letter in painting order, hidden ones included: its text, where
    /// it stands and one font size up from there.
    pub(crate) fn letters(&self) -> impl Iterator<Item = (&ScannedGlyph, Option<&str>)> {
        self.glyphs.iter().map(|glyph| (glyph, self.text_of(glyph)))
    }

    pub(crate) fn summary(&self) -> PageSummary {
        let mut left_out = LeftOutText::default();
        let mut known_letters = 0u64;
        let mut visible_glyphs = false;
        for glyph in &self.glyphs {
            match glyph.visibility {
                GlyphVisibility::Visible => {
                    visible_glyphs = true;
                    match self.text_of(glyph) {
                        Some(text) => known_letters += u64::from(!text.trim().is_empty()),
                        None => left_out.unmapped += 1,
                    }
                }
                GlyphVisibility::Invisible => left_out.invisible += 1,
                GlyphVisibility::Clipped => left_out.clipped += 1,
                GlyphVisibility::OutsidePage => left_out.outside_page += 1,
                GlyphVisibility::Covered => left_out.covered += 1,
                GlyphVisibility::Unclear => {}
            }
        }
        let has_visible_text = known_letters > 0;
        let visible_images = self.images.len() as u64;
        let empty = !visible_glyphs && !self.unclear && visible_images == 0 && !self.other_content;
        let reason = decide(PageFacts {
            unclear: self.unclear,
            empty,
            image_share: self.image_share(),
            known_letters,
            unknown_letters: left_out.unmapped,
        });
        PageSummary {
            has_visible_text: has_visible_text && !self.unclear,
            needs_recognition: reason.is_some(),
            reason,
            failure: self.unclear.then(|| {
                PageFailure::from_error(&rp::unsupported(
                    self.page_index,
                    "it cannot be told which letters a reader sees",
                ))
            }),
            has_comment_text: self.comment_text,
            empty,
            visible_images,
            left_out,
        }
    }

    /// Fails a page whose text is past the limit, so that page text and page
    /// images say the same about it.
    fn check_text_size(&self) -> Result<()> {
        let most: usize = self
            .glyphs
            .iter()
            .filter(|glyph| glyph.visibility == GlyphVisibility::Visible)
            .map(|glyph| 1 + glyph.text.map_or(0, |(_, length)| length as usize))
            .sum();
        if most > MAX_TEXT_BYTES_PER_PAGE {
            self.visible_text()?;
        }
        Ok(())
    }

    /// The share (0 to 1) of the page box that visible images cover, by the
    /// union of the parts of them that can show (each placed box cut to the
    /// page and to the bounds of its clipping), so overlapping images count
    /// once. Where a clipping shape is not exactly a rectangle its bounds are
    /// used, so the share is never smaller than what shows.
    fn image_share(&self) -> f64 {
        let page = self.geometry.bounds();
        let page_area = f64::from(page.right - page.left) * f64::from(page.top - page.bottom);
        if !page_area.is_finite() || page_area <= 0.0 {
            return 0.0;
        }
        let boxes: Vec<BoxPts> = self
            .images
            .iter()
            .filter_map(|image| rp::intersect_box(image.shown, page))
            .collect();
        let mut edges: Vec<f32> = boxes.iter().flat_map(|b| [b.left, b.right]).collect();
        edges.sort_by(f32::total_cmp);
        edges.dedup();
        let mut covered = 0.0f64;
        let mut spans: Vec<(f32, f32)> = Vec::new();
        for slab in edges.windows(2) {
            let (left, right) = (slab[0], slab[1]);
            spans.clear();
            spans.extend(
                boxes
                    .iter()
                    .filter(|b| b.left <= left && b.right >= right)
                    .map(|b| (b.bottom, b.top)),
            );
            spans.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut height = 0.0f64;
            let mut current: Option<(f32, f32)> = None;
            for &(bottom, top) in &spans {
                match current {
                    Some((start, end)) if bottom <= end => current = Some((start, end.max(top))),
                    _ => {
                        if let Some((start, end)) = current {
                            height += f64::from(end - start);
                        }
                        current = Some((bottom, top));
                    }
                }
            }
            if let Some((start, end)) = current {
                height += f64::from(end - start);
            }
            covered += f64::from(right - left) * height;
            if covered >= page_area {
                break;
            }
        }
        (covered / page_area).min(1.0)
    }

    /// The visible text, as [`Self::visible_text`] returns it, with the letter
    /// behind each piece of it: `(byte range, index in Self::glyphs)`, in
    /// order. Spaces and line breaks added between letters have no entry.
    pub(crate) fn text_letters(&self) -> Result<TextLetters> {
        let mut builder = TextBuilder {
            keep_letters: true,
            ..TextBuilder::default()
        };
        self.build_text(&mut builder)?;
        let letters = std::mem::take(&mut builder.letters);
        let text = builder.finish();
        Ok(TextLetters { text, letters })
    }

    /// The visible text in content order. Empty when it cannot be told what a
    /// reader sees.
    pub(crate) fn visible_text(&self) -> Result<String> {
        let mut builder = TextBuilder::default();
        self.build_text(&mut builder)?;
        Ok(builder.finish())
    }

    fn build_text(&self, builder: &mut TextBuilder) -> Result<()> {
        if self.unclear {
            return Ok(());
        }
        for (index, glyph) in self.glyphs.iter().enumerate() {
            if glyph.visibility == GlyphVisibility::Visible {
                builder.push(index, glyph, self.text_of(glyph));
                if builder.text.len() > MAX_TEXT_BYTES_PER_PAGE {
                    return Err(too_complex(
                        self.page_index,
                        format!("text exceeds the {MAX_TEXT_BYTES_PER_PAGE} byte page limit"),
                    ));
                }
            } else {
                builder.left_out(glyph, self.text_of(glyph));
            }
        }
        Ok(())
    }

    /// The text of one region, of at most `room` bytes, and its letters.
    fn region_text(&self, index: usize, area: &RedactArea, room: usize) -> Result<RegionText> {
        let mut result = RegionText {
            index,
            page_index: area.page_index,
            failure: None,
            text: String::new(),
            glyph_count: 0,
            hidden_glyph_count: 0,
        };
        let Some(region) = self.geometry.region_box(area) else {
            return Ok(result);
        };
        let mut builder = TextBuilder::default();
        for (index, glyph) in self.glyphs.iter().enumerate() {
            let bounds = glyph.bounds;
            if !region.intersects(bounds.left, bounds.right, bounds.bottom, bounds.top) {
                continue;
            }
            result.glyph_count += 1;
            if glyph.visibility != GlyphVisibility::Visible {
                result.hidden_glyph_count += 1;
                builder.left_out(glyph, self.text_of(glyph));
            } else if !self.unclear {
                builder.push(index, glyph, self.text_of(glyph));
                if builder.text.len() > room {
                    return Err(too_complex(
                        self.page_index,
                        format!(
                            "text and region text exceed the {MAX_TEXT_BYTES_PER_PAGE} byte page limit"
                        ),
                    ));
                }
            }
        }
        result.text = builder.finish();
        Ok(result)
    }
}

/// A page's visible text with the letter behind each piece of it.
pub(crate) struct TextLetters {
    pub(crate) text: String,
    /// Byte range in `text` and index in [`PageScan::glyphs`]. The last
    /// ranges may lie past the end of `text`, whose trailing space is cut.
    pub(crate) letters: Vec<(std::ops::Range<usize>, usize)>,
}

/// Joins glyphs into lines: a glyph more than half an em off the previous
/// glyph's baseline starts a new line, and a gap wider than 0.15 em (or a jump
/// back) adds a space. So does a space between them that was left out.
#[derive(Default)]
struct TextBuilder {
    text: String,
    keep_letters: bool,
    letters: Vec<(std::ops::Range<usize>, usize)>,
    last: Option<(f64, f64, f64, (f64, f64))>,
    /// A space that was left out follows the last glyph.
    space_left_out: bool,
}

impl TextBuilder {
    /// Takes note of a glyph that is not part of the text. A space right after
    /// the last glyph still ends its word: nobody sees a space, and the edge
    /// of a table cell often cuts off the one at the end of the cell.
    fn left_out(&mut self, glyph: &ScannedGlyph, text: Option<&str>) {
        let Some((end_x, end_y, em, _)) = self.last else {
            return;
        };
        if text.is_some_and(|text| text.trim().is_empty()) {
            let distance = (glyph.origin.0 - end_x).hypot(glyph.origin.1 - end_y);
            self.space_left_out |= distance <= 0.5 * em.max(glyph.em);
        }
    }

    fn push(&mut self, index: usize, glyph: &ScannedGlyph, text: Option<&str>) {
        if let Some((end_x, end_y, em, direction)) = self.last {
            let dx = glyph.origin.0 - end_x;
            let dy = glyph.origin.1 - end_y;
            let along = dx * direction.0 + dy * direction.1;
            let across = (dx * direction.1 - dy * direction.0).abs();
            let em = em.max(glyph.em).max(f64::EPSILON);
            let starts_blank = text.is_some_and(|text| text.starts_with(char::is_whitespace));
            let space_left_out = std::mem::take(&mut self.space_left_out);
            if across > 0.5 * em {
                while self.text.ends_with([' ', '\t']) {
                    self.text.pop();
                }
                if !self.text.is_empty() && !self.text.ends_with('\n') {
                    self.text.push('\n');
                }
            } else if (along > 0.15 * em || along < -0.5 * em || space_left_out)
                && !self.text.is_empty()
                && !self.text.ends_with(char::is_whitespace)
                && !starts_blank
            {
                self.text.push(' ');
            }
        }
        if let Some(text) = text {
            let blank = text.trim().is_empty();
            if !(blank && (self.text.is_empty() || self.text.ends_with(char::is_whitespace))) {
                let start = self.text.len();
                if blank {
                    self.text.push(' ');
                } else {
                    self.text.push_str(text);
                }
                if self.keep_letters {
                    self.letters.push((start..self.text.len(), index));
                }
            }
        }
        self.last = Some((glyph.end.0, glyph.end.1, glyph.em, glyph.direction()));
    }

    fn finish(mut self) -> String {
        let trimmed = self.text.trim_end().len();
        self.text.truncate(trimmed);
        self.text
    }
}

/// A box grown by `margin` on every side.
fn inflate(bounds: BoxPts, margin: f64) -> BoxPts {
    BoxPts {
        left: (f64::from(bounds.left) - margin) as f32,
        right: (f64::from(bounds.right) + margin) as f32,
        bottom: (f64::from(bounds.bottom) - margin) as f32,
        top: (f64::from(bounds.top) + margin) as f32,
    }
}

/// The colour spaces whose colours are known. ICC-based and calibrated ones
/// count by their number of components.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColourSpace {
    Gray,
    Rgb,
    Cmyk,
    Pattern,
    Other,
}

/// What fills or lines are painted with.
#[derive(Debug, Clone, Copy)]
struct Brush {
    space: ColourSpace,
    /// A pattern, not one colour.
    pattern: bool,
    colour: Colour,
}

impl Brush {
    const BLACK: Self = Self {
        space: ColourSpace::Gray,
        pattern: false,
        colour: Some([0.0; 3]),
    };

    fn new(space: ColourSpace, values: &[f64]) -> Self {
        let part = |value: f64| value.clamp(0.0, 1.0);
        let colour = match (space, values) {
            (ColourSpace::Gray, [gray]) => Some([part(*gray); 3]),
            (ColourSpace::Rgb, [red, green, blue]) => Some([part(*red), part(*green), part(*blue)]),
            (ColourSpace::Cmyk, [cyan, magenta, yellow, black]) => {
                Some([cyan, magenta, yellow].map(|ink| (1.0 - part(*ink)) * (1.0 - part(*black))))
            }
            _ => None,
        };
        Self {
            space,
            pattern: space == ColourSpace::Pattern,
            colour,
        }
    }

    fn is_white(&self) -> bool {
        self.colour == Some([1.0; 3])
    }
}

#[derive(Debug, Clone)]
struct ScanState {
    /// Its clip holds bounds only, never smaller than what shows; the exact
    /// shapes are in [`Self::clip`].
    graphics: GraphicsState,
    clip: Clip,
    fill: Brush,
    stroke: Brush,
    fill_alpha: f64,
    stroke_alpha: f64,
    soft_mask: bool,
    blend: Blend,
    /// A transfer function (`/TR`, `/TR2`) other than the identity is set.
    transfer: bool,
    cap: Cap,
    join: Join,
    dashed: bool,
    /// The transparency group it is drawn in, an index in
    /// [`Scanner::groups`].
    group: usize,
    /// The selected font holds signs, not letters.
    dingbats: bool,
}

impl Default for ScanState {
    fn default() -> Self {
        Self {
            graphics: GraphicsState::default(),
            clip: Clip::default(),
            fill: Brush::BLACK,
            stroke: Brush::BLACK,
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            soft_mask: false,
            blend: Blend::Normal,
            transfer: false,
            cap: Cap::Butt,
            join: Join::Miter,
            dashed: false,
            group: 0,
            dingbats: false,
        }
    }
}

impl ScanState {
    /// Clips to an axis-aligned rectangle known exactly.
    fn clip_rect(&mut self, rect: BoxPts) {
        self.graphics
            .clip
            .intersect(Some(inflate(rect, CLIP_EDGE_MARGIN)), ClipRule::NonZero);
        self.clip.rect(rect);
    }

    /// The colour something painted with `brush` has, when it is known.
    fn colour_of(&self, brush: Brush) -> Colour {
        if self.transfer { None } else { brush.colour }
    }
}

struct TextObject {
    matrix: Matrix,
    line_matrix: Matrix,
    /// The bounds of the letters it uses as a clip, and the first of them.
    clip: Option<(BoxPts, usize)>,
}

/// Something to paint, before it is clipped.
struct Painted {
    shape: Shape,
    bounds: Area,
    alpha: f64,
    /// `false` when it may leave parts of its shape free.
    solid: bool,
    colour: Colour,
    mask: Option<Mask>,
}

/// How a listed picture is drawn, next to the picture itself.
struct PicturePlace {
    seq: u64,
    clip: Clip,
    group: usize,
    /// It is painted through a soft mask, or in a layer that may be off.
    unclear: bool,
}

/// The resources in force in a form: its own first, then those of what it is
/// drawn in. They are looked through in this order, not copied together for
/// every form that is drawn.
#[derive(Clone, Default)]
struct Resources<'a>(Vec<&'a Dictionary>);

impl<'a> Resources<'a> {
    /// The resources in a form that has `own` ones.
    fn with(&self, own: Option<&'a Dictionary>) -> Self {
        let outer = self
            .0
            .iter()
            .copied()
            .filter(|outer| own.is_none_or(|own| !std::ptr::eq(own, *outer)));
        Self(own.into_iter().chain(outer).collect())
    }
}

/// A font, read once for the whole page.
struct PageFont<'a> {
    object: &'a Object,
    metrics: rp::FontMetrics,
    /// The text of its codes, worked out when it shows letters.
    text: OnceCell<BTreeMap<CodeKey, String>>,
}

/// The fonts one content stream has used, by name.
struct NamedFonts<'a> {
    resources: Resources<'a>,
    known: BTreeMap<Vec<u8>, Rc<PageFont<'a>>>,
}

/// Counts steps that cannot fail where they are taken. `false` once there are
/// more than a page may take; [`Scanner::check_steps`] then refuses the page.
fn take_steps(steps: &Cell<u64>, count: usize) -> bool {
    steps.set(steps.get().saturating_add(count as u64));
    steps.get() <= MAX_LOOKUP_STEPS_PER_PAGE
}

struct Scanner<'a> {
    document: &'a Document,
    page_id: ObjectId,
    page_index: u32,
    page_bounds: BoxPts,
    optional_content: &'a OptionalContent,
    seq: u64,
    operations: usize,
    content_bytes: usize,
    /// Steps taken to look things up.
    steps: Cell<u64>,
    /// Fonts by where they are in the document; `None` when one cannot be
    /// read.
    fonts: BTreeMap<*const Object, Option<Rc<PageFont<'a>>>>,
    /// Decoded length of the font streams met.
    font_stream_bytes: BTreeMap<ObjectId, u64>,
    font_bytes: u64,
    /// The size of the font programs met, and whether they may be unpacked.
    programs: BTreeMap<ObjectId, (u64, bool)>,
    program_bytes: u64,
    /// Letters seen so far, those in comments included.
    letters: usize,
    glyphs: Vec<ScannedGlyph>,
    glyph_text: String,
    looks: Vec<LetterLook>,
    /// One for each of [`Self::looks`].
    lines: Vec<TextLine>,
    images: Vec<ScannedImage>,
    /// One for each of [`Self::images`].
    picture_places: Vec<PicturePlace>,
    left_out_images: u64,
    /// Everything painted that can hide something, or be behind a letter.
    paints: Vec<Paint>,
    paint_points: usize,
    /// The transparency groups met, the page itself first.
    groups: Vec<Group>,
    masks: Vec<Mask>,
    /// Points of clipping paths kept on the page.
    clip_points: usize,
    letter_clip_checks: usize,
    other_content: bool,
    /// How many layers around what is being walked may be on or off. What is
    /// in them may show or not.
    unclear_layers: usize,
    /// The drawing of a comment or form field is being walked: its letters
    /// and pictures are not page content.
    in_comment: bool,
    /// The letters of comments are read like others.
    keeps_comment_letters: bool,
    /// That drawing shows letters.
    comment_letters: bool,
    comment_text: bool,
    form_stack: Vec<ObjectId>,
}

fn axis_aligned(matrix: Matrix) -> bool {
    const EPSILON: f64 = 1e-9;
    (matrix.b.abs() < EPSILON && matrix.c.abs() < EPSILON)
        || (matrix.a.abs() < EPSILON && matrix.d.abs() < EPSILON)
}

/// The exact user-space box of a rectangle under an axis-aligned matrix.
fn exact_box(matrix: Matrix, values: [f64; 4]) -> Option<BoxPts> {
    if !axis_aligned(matrix) {
        return None;
    }
    let corners = [
        matrix.point(values[0], values[1]),
        matrix.point(values[2], values[3]),
    ];
    let bounds = BoxPts {
        left: corners[0].0.min(corners[1].0) as f32,
        right: corners[0].0.max(corners[1].0) as f32,
        bottom: corners[0].1.min(corners[1].1) as f32,
        top: corners[0].1.max(corners[1].1) as f32,
    };
    bounds.is_finite_and_nonempty().then_some(bounds)
}

fn name_operand<'o>(operation: &'o Operation, page_index: u32) -> Result<&'o [u8]> {
    operation
        .operands
        .first()
        .and_then(|operand| operand.as_name().ok())
        .ok_or_else(|| {
            rp::unsupported(
                page_index,
                format!("{} operand is not a name", operation.operator),
            )
        })
}

impl<'a> Scanner<'a> {
    /// Walks everything the page draws, comments and form fields last.
    fn walk_page(&mut self) -> Result<()> {
        let (document, page_index) = (self.document, self.page_index);
        let page_id = self.page_id;
        let bytes = page_content(document, page_id, page_index)?;
        self.content_bytes = bytes.len();
        let content = content_operations(&bytes, page_index, "page content stream")?;
        drop(bytes);
        let resources = rp::find_inherited(document, page_id, b"Resources")?
            .map(|object| rp::deref(document, object))
            .transpose()?
            .map(|object| {
                object
                    .as_dict()
                    .map_err(|_| rp::unsupported(page_index, "page /Resources is not a dictionary"))
            })
            .transpose()?;
        self.walk(
            Resources(resources.into_iter().collect()),
            &content.operations,
            ScanState::default(),
            false,
        )?;
        drop(content);
        self.draw_comments(page_id)?;
        self.check_steps()
    }

    /// Refuses the page once it took too many steps to look things up.
    fn check_steps(&self) -> Result<()> {
        if self.steps.get() > MAX_LOOKUP_STEPS_PER_PAGE {
            return Err(too_complex(
                self.page_index,
                "too much work to look up its fonts, layers and other resources",
            ));
        }
        Ok(())
    }

    /// Counts content before it is decoded or read.
    fn take_content(&mut self, bytes: usize) -> Result<()> {
        self.content_bytes = self.content_bytes.saturating_add(bytes);
        if self.content_bytes > MAX_CONTENT_BYTES_PER_PAGE {
            return Err(too_complex(
                self.page_index,
                format!("content exceeds {MAX_CONTENT_BYTES_PER_PAGE} bytes"),
            ));
        }
        Ok(())
    }

    /// An entry of the resources in force, the innermost one with this name.
    fn resource(
        &self,
        resources: &Resources<'a>,
        category: &[u8],
        name: &[u8],
    ) -> Option<&'a Object> {
        for resources in &resources.0 {
            take_steps(&self.steps, 1 + name.len() / 64);
            let Ok(entries) = resources.get(category) else {
                continue;
            };
            // Something else in its place hides the entries further out.
            let entries = self.document.dereference(entries).ok()?.1.as_dict().ok()?;
            if let Ok(object) = entries.get(name) {
                return Some(object);
            }
        }
        None
    }

    /// Whether a layer is on, or `None` when that cannot be told. Counted in
    /// [`Self::steps`].
    fn layer_visible(&self, layer: &Object) -> Option<bool> {
        self.optional_content
            .visible(self.document, layer, &self.steps)
    }

    /// Whether the layer that a picture, form or comment names in `/OC` is on.
    fn own_layer_visible(&self, dict: &Dictionary) -> Option<bool> {
        dict.get(b"OC")
            .map_or(Some(true), |layer| self.layer_visible(layer))
    }

    /// The opacity of `group` and of the groups it is in, together.
    fn group_alpha(&self, mut group: usize) -> f64 {
        let mut alpha = 1.0;
        while group != 0 {
            alpha *= self.groups[group].alpha;
            group = self.groups[group].parent;
        }
        alpha
    }

    /// The font a content stream calls `name`.
    fn font(&mut self, fonts: &mut NamedFonts<'a>, name: &[u8]) -> Result<Rc<PageFont<'a>>> {
        if let Some(font) = fonts.known.get(name) {
            return Ok(Rc::clone(font));
        }
        let page_index = self.page_index;
        if name.len() > MAX_NAME_BYTES {
            return Err(too_complex(
                page_index,
                format!("a font name is over {MAX_NAME_BYTES} bytes"),
            ));
        }
        let refused = |why: &str| {
            rp::unsupported(
                page_index,
                format!("font /{} {why}", String::from_utf8_lossy(name)),
            )
        };
        let object = self
            .resource(&fonts.resources, b"Font", name)
            .ok_or_else(|| refused("is not in the resources"))?;
        let object = rp::deref(self.document, object)?;
        let place = std::ptr::from_ref(object);
        let font = match self.fonts.get(&place) {
            Some(Some(font)) => Rc::clone(font),
            Some(None) => return Err(refused("cannot be read")),
            None => {
                let plain = if self.take_font(object)? {
                    None
                } else {
                    object
                        .as_dict()
                        .ok()
                        .and_then(|font| without_program(self.document, font))
                };
                match rp::parse_font(self.document, plain.as_ref().unwrap_or(object), page_index) {
                    Ok(metrics) => {
                        let font = Rc::new(PageFont {
                            object,
                            metrics,
                            text: OnceCell::new(),
                        });
                        self.fonts.insert(place, Some(Rc::clone(&font)));
                        font
                    }
                    Err(error) => {
                        self.fonts.insert(place, None);
                        return Err(error);
                    }
                }
            }
        };
        fonts.known.insert(name.to_vec(), Rc::clone(&font));
        Ok(font)
    }

    /// Counts the work of reading a font before it is read: many fonts can
    /// name the same large character map, list of widths or drawn letter.
    /// `false` when the font must be read without its font program.
    fn take_font(&mut self, font: &'a Object) -> Result<bool> {
        let document = self.document;
        let Ok(font) = font.as_dict() else {
            return Ok(true);
        };
        let descendant = entry(document, font, b"DescendantFonts")
            .and_then(|object| object.as_array().ok())
            .and_then(|fonts| document.dereference(fonts.first()?).ok())
            .and_then(|(_, object)| object.as_dict().ok());
        let mut streams: Vec<&Object> = Vec::new();
        for dict in [Some(font), descendant].into_iter().flatten() {
            for key in [b"ToUnicode".as_slice(), b"Encoding", b"CIDToGIDMap"] {
                streams.extend(dict.get(key).ok());
            }
            for key in [b"Widths".as_slice(), b"W", b"W2"] {
                self.take_array(entry(document, dict, key));
            }
            if let Some(encoding) =
                entry(document, dict, b"Encoding").and_then(|object| object.as_dict().ok())
            {
                self.take_array(entry(document, encoding, b"Differences"));
            }
        }
        streams.extend(crate::redact_fonts::encoding_program(document, font));
        if let Some(letters) =
            entry(document, font, b"CharProcs").and_then(|object| object.as_dict().ok())
        {
            take_steps(&self.steps, letters.len());
            self.check_steps()?;
            streams.extend(letters.iter().map(|(_, letter)| letter));
        }
        self.check_steps()?;
        for object in streams {
            let Ok((id, Object::Stream(stream))) = document.dereference(object) else {
                continue;
            };
            let bytes = match id.and_then(|id| self.font_stream_bytes.get(&id)) {
                Some(bytes) => *bytes,
                None => decoded_length(document, stream),
            };
            if let Some(id) = id {
                self.font_stream_bytes.insert(id, bytes);
            }
            self.font_bytes = self.font_bytes.saturating_add(bytes);
            if self.font_bytes > MAX_FONT_BYTES_PER_PAGE {
                return Err(too_complex(
                    self.page_index,
                    format!("font data exceeds {MAX_FONT_BYTES_PER_PAGE} bytes"),
                ));
            }
        }
        Ok(descendant.is_none_or(|descendant| self.take_program(descendant)))
    }

    /// Whether the program of a Type 0 font, which gives the exact size of its
    /// letters, may be unpacked. It is counted before that.
    fn take_program(&mut self, descendant: &'a Dictionary) -> bool {
        let document = self.document;
        let name =
            |key: &[u8]| entry(document, descendant, key).and_then(|object| object.as_name().ok());
        // The outlines of a CFF program take more work than its size.
        let (key, weight): (&[u8], u64) = if name(b"Subtype") == Some(b"CIDFontType0") {
            (b"FontFile3", 4)
        } else if !descendant.has(b"CIDToGIDMap") || name(b"CIDToGIDMap") == Some(b"Identity") {
            (b"FontFile2", 1)
        } else {
            return true;
        };
        let program = entry(document, descendant, b"FontDescriptor")
            .and_then(|object| object.as_dict().ok())
            .and_then(|descriptor| descriptor.get(key).ok())
            .and_then(|object| document.dereference(object).ok());
        let Some((id, Object::Stream(stream))) = program else {
            return true;
        };
        if self.program_bytes >= MAX_FONT_PROGRAM_BYTES_PER_PAGE {
            return false;
        }
        let known = id.and_then(|id| self.programs.get(&id)).copied();
        let (bytes, fits) = known.unwrap_or_else(|| {
            let (bytes, fits) = program_size(stream);
            let size = (bytes * weight, fits);
            // Measuring it is work too, also when it is not unpacked then.
            self.program_bytes = self.program_bytes.saturating_add(size.0);
            size
        });
        if let Some(id) = id {
            self.programs.insert(id, (bytes, fits));
        }
        if !fits {
            return false;
        }
        self.program_bytes = self.program_bytes.saturating_add(bytes);
        self.program_bytes <= MAX_FONT_PROGRAM_BYTES_PER_PAGE
    }

    /// Counts the items of an array and of the arrays in it.
    fn take_array(&self, array: Option<&Object>) {
        let Some(Object::Array(items)) = array else {
            return;
        };
        if take_steps(&self.steps, items.len()) {
            for item in items {
                if let Ok((_, Object::Array(inner))) = self.document.dereference(item)
                    && !take_steps(&self.steps, inner.len())
                {
                    return;
                }
            }
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn walk(
        &mut self,
        resources: Resources<'a>,
        operations: &[Operation],
        initial: ScanState,
        hidden: bool,
    ) -> Result<()> {
        let page_index = self.page_index;
        let document = self.document;
        let mut fonts = NamedFonts {
            resources: resources.clone(),
            known: BTreeMap::new(),
        };
        let mut state = initial;
        let mut stack: Vec<ScanState> = Vec::new();
        // Whether each marked part being walked shows, as far as its layer
        // says.
        let mut marked: Vec<Option<bool>> = Vec::new();
        let mut hidden_depth = 0usize;
        let unclear_outside = self.unclear_layers;
        let mut text: Option<TextObject> = None;
        let mut path = PathGeometry::default();
        let mut outline = PathOutline::default();

        for operation in operations {
            self.operations += 1;
            if self.operations > MAX_OPERATIONS_PER_PAGE {
                return Err(PdfCoreError::ResourceLimit(format!(
                    "page {page_index}: content exceeds {MAX_OPERATIONS_PER_PAGE} operations"
                )));
            }
            self.check_steps()?;
            let hidden_now = hidden || hidden_depth > 0;
            match operation.operator.as_str() {
                "BT" => {
                    if text.is_some() {
                        return Err(rp::unsupported(page_index, "nested BT text object"));
                    }
                    text = Some(TextObject {
                        matrix: Matrix::IDENTITY,
                        line_matrix: Matrix::IDENTITY,
                        clip: None,
                    });
                }
                "ET" => {
                    let completed = text
                        .take()
                        .ok_or_else(|| rp::unsupported(page_index, "ET without matching BT"))?;
                    if let Some((bounds, first)) = completed.clip {
                        state
                            .graphics
                            .clip
                            .intersect(Some(bounds), ClipRule::NonZero);
                        state.clip.push(ClipShape::Letters(
                            area_of(bounds),
                            first..self.glyphs.len(),
                        ));
                    }
                }
                "q" => {
                    if stack.len() >= MAX_GRAPHICS_STACK {
                        return Err(too_complex(
                            page_index,
                            "graphics-state nesting exceeds safe limits",
                        ));
                    }
                    stack.push(state.clone());
                }
                "Q" => {
                    if let Some(previous) = stack.pop() {
                        state = previous;
                    }
                }
                "cm" => {
                    let matrix = rp::operation_matrix(document, operation, page_index)?;
                    state.graphics.ctm = state.graphics.ctm.concat(matrix);
                    if !state.graphics.ctm.is_finite() {
                        return Err(rp::unsupported(
                            page_index,
                            "non-finite current transformation matrix",
                        ));
                    }
                }
                "Tf" => {
                    rp::require_operands(operation, 2, page_index)?;
                    let name = operation.operands[0].as_name().map_err(|_| {
                        rp::unsupported(page_index, "Tf font operand is not a name")
                    })?;
                    let size =
                        rp::number(document, &operation.operands[1], page_index, "Tf font size")?;
                    match self.font(&mut fonts, name) {
                        Ok(_) => {}
                        // The letters of a comment are not read, so its font
                        // need not be either.
                        Err(error) if !self.skips_font_error(&error) => return Err(error),
                        Err(_) => {}
                    }
                    if self.in_comment {
                        state.dingbats = self.is_dingbats(&resources, name);
                    }
                    state.graphics.text.font = Some(name.to_vec());
                    state.graphics.text.size = size;
                }
                "Tc" => {
                    state.graphics.text.char_spacing =
                        rp::single_number(document, operation, page_index)?;
                }
                "Tw" => {
                    state.graphics.text.word_spacing =
                        rp::single_number(document, operation, page_index)?;
                }
                "Tz" => {
                    state.graphics.text.horizontal_scale =
                        rp::single_number(document, operation, page_index)? / 100.0;
                }
                "TL" => {
                    state.graphics.text.leading =
                        rp::single_number(document, operation, page_index)?;
                }
                "Ts" => {
                    state.graphics.text.rise = rp::single_number(document, operation, page_index)?;
                }
                "Tr" => {
                    rp::require_operands(operation, 1, page_index)?;
                    let mode = rp::deref(document, &operation.operands[0])?
                        .as_i64()
                        .map_err(|_| {
                            rp::unsupported(page_index, "Tr rendering mode is not an integer")
                        })?;
                    if !(0..=7).contains(&mode) {
                        return Err(rp::unsupported(
                            page_index,
                            format!("Tr rendering mode {mode} is invalid"),
                        ));
                    }
                    state.graphics.text.rendering_mode = mode;
                }
                "Tm" | "Td" | "TD" | "T*" | "Tj" | "TJ" | "'" | "\"" => {
                    let current = text.as_mut().ok_or_else(|| {
                        rp::unsupported(
                            page_index,
                            format!(
                                "text operator {} appears outside BT..ET",
                                operation.operator
                            ),
                        )
                    })?;
                    self.text_operation(operation, current, &mut state, &mut fonts, hidden_now)?;
                }
                "Do" => {
                    self.draw_xobject(&resources, operation, &state, hidden_now)?;
                }
                "BI" => {
                    let stream = rp::inline_image_stream(operation, page_index)?;
                    self.draw_image(
                        ImageKind::Inline,
                        ImageData::Owned(Box::new(stream.clone())),
                        stream,
                        &state,
                        hidden_now,
                    )?;
                }
                "m" | "l" | "c" | "v" | "y" | "h" | "re" => {
                    let ctm = state.graphics.ctm;
                    let bounds = rp::analyze_path_construction(
                        document, operation, ctm, &mut path, page_index,
                    )?;
                    path.stroke_scale_x = path.stroke_scale_x.max(ctm.a.abs() + ctm.c.abs());
                    path.stroke_scale_y = path.stroke_scale_y.max(ctm.b.abs() + ctm.d.abs());
                    if let Some(bounds) = bounds {
                        path.bounds = Some(match path.bounds {
                            Some(existing) => rp::union_box(existing, bounds),
                            None => bounds,
                        });
                    }
                    match operation.operator.as_str() {
                        "m" => {
                            let [x, y] = rp::two_numbers(document, operation, page_index)?;
                            outline.move_to(ctm.point(x, y));
                        }
                        "l" => {
                            let [x, y] = rp::two_numbers(document, operation, page_index)?;
                            outline.line_to(ctm.point(x, y));
                        }
                        "h" => outline.close(),
                        "c" | "v" | "y" => {
                            let values = operation
                                .operands
                                .iter()
                                .map(|operand| {
                                    rp::number(document, operand, page_index, "curve operand")
                                })
                                .collect::<Result<Vec<_>>>()?;
                            let point = |index: usize| ctm.point(values[index], values[index + 1]);
                            match operation.operator.as_str() {
                                "c" => outline.curve_to(Some(point(0)), point(2), point(4)),
                                "v" => outline.curve_to(None, point(0), point(2)),
                                _ => outline.curve_to(Some(point(0)), point(2), point(2)),
                            }
                        }
                        "re" => {
                            let values = [
                                rp::number(document, &operation.operands[0], page_index, "re")?,
                                rp::number(document, &operation.operands[1], page_index, "re")?,
                                rp::number(document, &operation.operands[2], page_index, "re")?,
                                rp::number(document, &operation.operands[3], page_index, "re")?,
                            ];
                            let (x0, y0) = (values[0], values[1]);
                            let (x1, y1) = (values[0] + values[2], values[1] + values[3]);
                            outline.rect([
                                ctm.point(x0, y0),
                                ctm.point(x1, y0),
                                ctm.point(x1, y1),
                                ctm.point(x0, y1),
                            ]);
                        }
                        _ => outline.make_inexact(),
                    }
                }
                "W" | "W*" => {
                    path.pending_clip = Some(if operation.operator == "W" {
                        ClipRule::NonZero
                    } else {
                        ClipRule::EvenOdd
                    });
                }
                "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                    let operator = operation.operator.as_str();
                    let fills = !matches!(operator, "S" | "s");
                    let strokes = matches!(operator, "S" | "s" | "B" | "B*" | "b" | "b*");
                    if matches!(operator, "s" | "b" | "b*") {
                        outline.close();
                    }
                    let mut bounds = path.bounds;
                    if strokes {
                        bounds = bounds
                            .map(|bounds| {
                                rp::inflate_stroked_path_bounds(
                                    bounds,
                                    &state.graphics,
                                    &path,
                                    page_index,
                                )
                            })
                            .transpose()?;
                    }
                    let visible = !hidden_now
                        && bounds.is_some_and(|bounds| {
                            rp::visible_graphics_bounds(
                                bounds,
                                state.graphics.clip,
                                self.page_bounds,
                            )
                            .is_some()
                        });
                    if let Some(bounds) = bounds.filter(|_| visible) {
                        let fill_shows = fills && !state.fill.is_white() && state.fill_alpha > 0.0;
                        let stroke_shows =
                            strokes && !state.stroke.is_white() && state.stroke_alpha > 0.0;
                        self.other_content |= fill_shows || stroke_shows;
                        if fills {
                            let rule = if operator.ends_with('*') {
                                ClipRule::EvenOdd
                            } else {
                                ClipRule::NonZero
                            };
                            self.paint_fill(&state, &outline, rule, area_of(bounds))?;
                        }
                        if strokes {
                            self.paint_line(&state, &outline, area_of(bounds))?;
                        }
                    }
                    finish_path(&mut state, &mut path, &mut outline, &mut self.clip_points);
                }
                "n" => finish_path(&mut state, &mut path, &mut outline, &mut self.clip_points),
                "sh" => {
                    if !hidden_now
                        && let Some(bounds) =
                            state.graphics.clip.conservative_bounds(self.page_bounds)
                    {
                        self.other_content = true;
                        self.add_paint(
                            &state,
                            Painted {
                                shape: Shape::Bounds,
                                bounds: area_of(bounds),
                                alpha: state.fill_alpha,
                                solid: false,
                                colour: None,
                                mask: None,
                            },
                        )?;
                    }
                }
                "gs" => self.apply_ext_gstate(&resources, operation, &mut state)?,
                "g" | "rg" | "k" | "sc" | "scn" => {
                    self.set_colour(operation, &mut state.fill)?;
                }
                "G" | "RG" | "K" | "SC" | "SCN" => {
                    self.set_colour(operation, &mut state.stroke)?;
                }
                "cs" | "CS" => {
                    let name = name_operand(operation, page_index)?;
                    let brush = self.colour_space(&resources, name);
                    if operation.operator == "cs" {
                        state.fill = brush;
                    } else {
                        state.stroke = brush;
                    }
                }
                "J" => {
                    if let Some(cap) = operation.operands.first() {
                        state.cap = self.cap(cap);
                    }
                }
                "j" => {
                    if let Some(join) = operation.operands.first() {
                        state.join = self.join(join);
                    }
                }
                "d" => {
                    state.dashed = operation
                        .operands
                        .first()
                        .is_none_or(|dashes| self.is_dashed(dashes));
                }
                "w" => {
                    let width = rp::single_number(document, operation, page_index)?;
                    state.graphics.line_width = width.max(0.0);
                }
                "M" => {
                    let limit = rp::single_number(document, operation, page_index)?;
                    state.graphics.miter_limit = limit.max(1.0);
                }
                "BMC" => {
                    marked.push(Some(true));
                }
                "BDC" => {
                    rp::require_operands(operation, 2, page_index)?;
                    let tag = rp::deref(document, &operation.operands[0])?
                        .as_name()
                        .map_err(|_| {
                            rp::unsupported(page_index, "marked-content tag is not a name")
                        })?;
                    let shows = if tag == b"OC" {
                        self.marked_content_visible(&resources, &operation.operands[1])
                    } else {
                        Some(true)
                    };
                    match shows {
                        Some(true) => {}
                        Some(false) => hidden_depth += 1,
                        None => self.unclear_layers += 1,
                    }
                    marked.push(shows);
                }
                "EMC" => match marked.pop() {
                    Some(Some(false)) => hidden_depth -= 1,
                    Some(None) => self.unclear_layers -= 1,
                    Some(Some(true)) | None => {}
                },
                _ => {}
            }
        }
        // A part that is not closed ends with the content it is in.
        self.unclear_layers = unclear_outside;
        Ok(())
    }

    /// Reads the colour of a fill or line operator into `brush`.
    fn set_colour(&self, operation: &Operation, brush: &mut Brush) -> Result<()> {
        let space = match operation.operator.as_str() {
            "g" | "G" => ColourSpace::Gray,
            "rg" | "RG" => ColourSpace::Rgb,
            "k" | "K" => ColourSpace::Cmyk,
            _ => brush.space,
        };
        if operation
            .operands
            .last()
            .is_some_and(|operand| operand.as_name().is_ok())
        {
            brush.pattern = true;
            brush.colour = None;
            return Ok(());
        }
        let values = operation
            .operands
            .iter()
            .map(|operand| rp::number(self.document, operand, self.page_index, "color"))
            .collect::<Result<Vec<_>>>()?;
        *brush = Brush::new(space, &values);
        Ok(())
    }

    /// A colour space selected by name, with its first colour.
    fn colour_space(&self, resources: &Resources<'a>, name: &[u8]) -> Brush {
        let named = |name: &[u8]| match name {
            b"DeviceGray" | b"G" | b"CalGray" => Some(ColourSpace::Gray),
            b"DeviceRGB" | b"RGB" | b"CalRGB" => Some(ColourSpace::Rgb),
            b"DeviceCMYK" | b"CMYK" => Some(ColourSpace::Cmyk),
            b"Pattern" => Some(ColourSpace::Pattern),
            _ => None,
        };
        let document = self.document;
        let mut icc = false;
        let space = named(name).or_else(|| {
            let object = self.resource(resources, b"ColorSpace", name)?;
            let object = rp::deref(document, object).ok()?;
            let items = match object {
                Object::Name(name) => return named(name),
                Object::Array(items) => items,
                _ => return None,
            };
            let family = rp::deref(document, items.first()?).ok()?.as_name().ok()?;
            if family != b"ICCBased" {
                return named(family);
            }
            icc = true;
            let profile = rp::deref(document, items.get(1)?).ok()?.as_stream().ok()?;
            let components = profile.dict.get(b"N").ok()?;
            match rp::deref(document, components).ok()?.as_i64().ok()? {
                1 => Some(ColourSpace::Gray),
                3 => Some(ColourSpace::Rgb),
                4 => Some(ColourSpace::Cmyk),
                _ => None,
            }
        });
        let space = space.unwrap_or(ColourSpace::Other);
        // Every space starts with black, except that viewers do not agree on
        // the first colour of an ICC profile for four inks.
        let first: &[f64] = match space {
            ColourSpace::Gray => &[0.0],
            ColourSpace::Rgb => &[0.0; 3],
            ColourSpace::Cmyk if !icc => &[0.0, 0.0, 0.0, 1.0],
            _ => &[],
        };
        Brush::new(space, first)
    }

    fn cap(&self, object: &Object) -> Cap {
        match rp::deref(self.document, object).map(Object::as_i64) {
            Ok(Ok(1)) => Cap::Round,
            Ok(Ok(2)) => Cap::Square,
            _ => Cap::Butt,
        }
    }

    fn join(&self, object: &Object) -> Join {
        match rp::deref(self.document, object).map(Object::as_i64) {
            Ok(Ok(1)) => Join::Round,
            Ok(Ok(2)) => Join::Bevel,
            _ => Join::Miter,
        }
    }

    /// Whether a dash array leaves gaps, as far as can be told.
    fn is_dashed(&self, dashes: &Object) -> bool {
        let Ok(Ok(dashes)) = rp::deref(self.document, dashes).map(Object::as_array) else {
            return true;
        };
        !dashes.iter().all(|length| {
            rp::number(self.document, length, self.page_index, "dash")
                .is_ok_and(|length| length == 0.0)
        })
    }

    /// The letters of a comment are not read: a font that cannot be read does
    /// not matter there.
    fn skips_font_error(&self, error: &PdfCoreError) -> bool {
        self.in_comment && !matches!(error, PdfCoreError::ResourceLimit(_))
    }

    /// Whether a font holds signs instead of letters, such as the tick of a
    /// check box.
    fn is_dingbats(&self, resources: &Resources<'a>, name: &[u8]) -> bool {
        self.resource(resources, b"Font", name)
            .and_then(|font| rp::deref(self.document, font).ok())
            .and_then(|font| font.as_dict().ok())
            .and_then(|font| font.get(b"BaseFont").ok())
            .and_then(|base| base.as_name().ok())
            .is_some_and(|base| base.ends_with(b"ZapfDingbats"))
    }

    /// Records a fill. `rough` are bounds that hold all of it.
    fn paint_fill(
        &mut self,
        state: &ScanState,
        outline: &PathOutline,
        rule: ClipRule,
        rough: Area,
    ) -> Result<()> {
        if state.fill_alpha <= 0.0 {
            return Ok(());
        }
        let (shape, bounds) = if let Some(rect) = outline.rectangle() {
            (Shape::Bounds, area_of(rect))
        } else {
            let filled = outline.filled(rule, MAX_PATH_POINTS);
            self.spend_paint_points(filled.as_ref().map(Outline::points), outline)?;
            match filled {
                Some(filled) => {
                    let bounds = filled.bounds();
                    (Shape::Fill(Box::new(filled)), bounds)
                }
                None => (Shape::Unknown, rough),
            }
        };
        self.add_paint(
            state,
            Painted {
                shape,
                bounds,
                alpha: state.fill_alpha,
                solid: !state.fill.pattern,
                colour: state.colour_of(state.fill),
                mask: None,
            },
        )
    }

    /// Records a line along a path. `rough` are bounds that hold all of it.
    fn paint_line(&mut self, state: &ScanState, outline: &PathOutline, rough: Area) -> Result<()> {
        if state.stroke_alpha <= 0.0 {
            return Ok(());
        }
        // A line without a width is as thin as the screen allows and hides
        // nothing.
        let Some(pen) = Pen::new(
            state.graphics.ctm,
            state.graphics.line_width,
            state.graphics.miter_limit,
            state.cap,
            state.join,
        ) else {
            return Ok(());
        };
        let line = outline.stroked(pen, MAX_PATH_POINTS);
        self.spend_paint_points(line.as_ref().map(|line| line.points()), outline)?;
        let (shape, bounds) = match line {
            Some(line) => {
                let bounds = line.bounds();
                (Shape::Line(Box::new(line)), bounds)
            }
            None => (Shape::Unknown, rough),
        };
        self.add_paint(
            state,
            Painted {
                shape,
                bounds,
                alpha: state.stroke_alpha,
                solid: !state.stroke.pattern && !state.dashed,
                colour: state.colour_of(state.stroke),
                mask: None,
            },
        )
    }

    /// Counts the points of an outline that is kept. One that turned out too
    /// long counts in full, so that the work of flattening stays bounded.
    fn spend_paint_points(&mut self, points: Option<usize>, outline: &PathOutline) -> Result<()> {
        self.paint_points += match points {
            Some(points) => points,
            None if outline.is_exact() => MAX_PATH_POINTS,
            None => 0,
        };
        if self.paint_points > MAX_PAINT_POINTS_PER_PAGE {
            return Err(too_complex(
                self.page_index,
                format!("drawings of more than {MAX_PAINT_POINTS_PER_PAGE} points"),
            ));
        }
        Ok(())
    }

    /// Records something painted under `state`'s clipping, blend mode, soft
    /// mask and group.
    fn add_paint(&mut self, state: &ScanState, painted: Painted) -> Result<()> {
        if painted.alpha <= 0.0 {
            return Ok(());
        }
        let Some(bounds) = state
            .graphics
            .clip
            .conservative_bounds(self.page_bounds)
            .and_then(|clip| common(painted.bounds, area_of(clip)))
            .and_then(|bounds| state.clip.cut(bounds))
        else {
            return Ok(());
        };
        if self.paints.len() >= MAX_PAINTS_PER_PAGE {
            return Err(too_complex(
                self.page_index,
                format!("more than {MAX_PAINTS_PER_PAGE} fills, lines and pictures"),
            ));
        }
        let seq = self.next_seq();
        // Letters used as a clip are seen once something is painted through
        // them, and only what is painted after that can hide them.
        self.letter_clip_checks += state.clip.letters_cost();
        for letters in state.clip.letters() {
            self.letter_clip_checks += letters.len();
            if self.letter_clip_checks > MAX_LETTER_CLIP_CHECKS_PER_PAGE {
                return Err(too_complex(
                    self.page_index,
                    "too much is painted through letters",
                ));
            }
            for glyph in self.glyphs.get_mut(letters).unwrap_or_default() {
                if glyph.clip_only && common(area_of(glyph.bounds), bounds).is_some() {
                    glyph.visibility = GlyphVisibility::Visible;
                    glyph.seq = seq;
                }
            }
        }
        let mask = painted.mask.map(|mask| {
            self.masks.push(mask);
            self.masks.len() - 1
        });
        self.paints.push(Paint {
            seq,
            bounds,
            shape: painted.shape,
            clip: state.clip.clone(),
            alpha: painted.alpha,
            blend: state.blend,
            solid: painted.solid && !state.soft_mask,
            unsure: self.unclear_layers > 0,
            colour: painted.colour,
            mask,
            group: state.group,
        });
        Ok(())
    }

    /// Whether the layer of a marked part is on; `None` when that cannot be
    /// told, also when the resources do not have it.
    fn marked_content_visible(&self, resources: &Resources<'a>, property: &Object) -> Option<bool> {
        match property {
            Object::Name(name) => self
                .resource(resources, b"Properties", name)
                .and_then(|layer| self.layer_visible(layer)),
            other => self.layer_visible(other),
        }
    }

    fn text_operation(
        &mut self,
        operation: &Operation,
        text: &mut TextObject,
        state: &mut ScanState,
        fonts: &mut NamedFonts<'a>,
        hidden: bool,
    ) -> Result<()> {
        let page_index = self.page_index;
        let document = self.document;
        match operation.operator.as_str() {
            "Tm" => {
                text.matrix = rp::operation_matrix(document, operation, page_index)?;
                text.line_matrix = text.matrix;
            }
            "Td" | "TD" => {
                let [tx, ty] = rp::two_numbers(document, operation, page_index)?;
                if operation.operator == "TD" {
                    state.graphics.text.leading = -ty;
                }
                text.line_matrix = text.line_matrix.concat(Matrix::translation(tx, ty));
                text.matrix = text.line_matrix;
            }
            "T*" => next_line(text, state),
            "Tj" => {
                rp::require_operands(operation, 1, page_index)?;
                let bytes = operation.operands[0]
                    .as_str()
                    .map_err(|_| rp::unsupported(page_index, "Tj operand is not a string"))?;
                self.show(bytes, text, state, fonts, hidden)?;
            }
            "'" => {
                rp::require_operands(operation, 1, page_index)?;
                next_line(text, state);
                let bytes = operation.operands[0]
                    .as_str()
                    .map_err(|_| rp::unsupported(page_index, "' operand is not a string"))?;
                self.show(bytes, text, state, fonts, hidden)?;
            }
            "\"" => {
                rp::require_operands(operation, 3, page_index)?;
                state.graphics.text.word_spacing = rp::number(
                    document,
                    &operation.operands[0],
                    page_index,
                    "\" word spacing",
                )?;
                state.graphics.text.char_spacing = rp::number(
                    document,
                    &operation.operands[1],
                    page_index,
                    "\" character spacing",
                )?;
                next_line(text, state);
                let bytes = operation.operands[2]
                    .as_str()
                    .map_err(|_| rp::unsupported(page_index, "\" text operand is not a string"))?;
                self.show(bytes, text, state, fonts, hidden)?;
            }
            "TJ" => {
                rp::require_operands(operation, 1, page_index)?;
                let array = operation.operands[0]
                    .as_array()
                    .map_err(|_| rp::unsupported(page_index, "TJ operand is not an array"))?;
                if array.len() > rp::MAX_TJ_ITEMS {
                    return Err(too_complex(page_index, "TJ array has too many items"));
                }
                for item in array {
                    match rp::deref(document, item)? {
                        Object::String(bytes, _) => {
                            self.show(bytes, text, state, fonts, hidden)?;
                        }
                        Object::Integer(_) | Object::Real(_) => {
                            let adjustment =
                                rp::number(document, item, page_index, "TJ adjustment")?;
                            let font = state.graphics.text.font.as_deref().ok_or_else(|| {
                                rp::unsupported(page_index, "TJ adjustment has no selected font")
                            })?;
                            let writing_mode = match self.font(fonts, font) {
                                Ok(font) => font.metrics.writing_mode(),
                                Err(error) if self.skips_font_error(&error) => continue,
                                Err(error) => return Err(error),
                            };
                            text.matrix = text.matrix.concat(rp::tj_translation(
                                &state.graphics.text,
                                writing_mode,
                                adjustment,
                            ));
                        }
                        _ => {
                            return Err(rp::unsupported(
                                page_index,
                                "TJ array contains a non-string, non-number item",
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn show(
        &mut self,
        bytes: &[u8],
        text: &mut TextObject,
        state: &ScanState,
        fonts: &mut NamedFonts<'a>,
        hidden: bool,
    ) -> Result<()> {
        let page_index = self.page_index;
        let style = &state.graphics.text;
        let font_name = style.font.clone().ok_or_else(|| {
            rp::unsupported(page_index, "text-show operation has no selected font")
        })?;
        if !style.size.is_finite() {
            return Err(rp::unsupported(
                page_index,
                "text-show operation has invalid font size",
            ));
        }
        let zero_size = style.size == 0.0;
        let mode = style.rendering_mode;
        let fill_used = matches!(mode, 0 | 2 | 4 | 6);
        let stroke_used = matches!(mode, 1 | 2 | 5 | 6);
        let transparent =
            !((fill_used && state.fill_alpha > 0.0) || (stroke_used && state.stroke_alpha > 0.0));
        let degenerate_style = zero_size || style.horizontal_scale == 0.0;
        let clip_only = mode == 7 && !hidden && !degenerate_style;
        let invisible_style = hidden || mode == 3 || mode == 7 || transparent || degenerate_style;
        // How many more letters the page may show, checked before each one is
        // kept.
        let room = MAX_GLYPHS_PER_PAGE.saturating_sub(self.letters);
        let mut codes: Vec<(CodeKey, rp::GlyphCell)> = Vec::new();
        let font = match self.font(fonts, &font_name) {
            Ok(font) => font,
            Err(error) if self.skips_font_error(&error) => {
                self.comment_letters |= !invisible_style
                    && !state.dingbats
                    && bytes.iter().any(|byte| !matches!(byte, 0 | b' '));
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let type3 = font.metrics.is_type3();
        {
            font.metrics.for_each_code(bytes, page_index, |code| {
                if codes.len() >= room {
                    return Err(too_complex(
                        page_index,
                        format!("more than {MAX_GLYPHS_PER_PAGE} glyphs"),
                    ));
                }
                let key = CodeKey {
                    len: (code.end - code.start) as u8,
                    value: rp::code_value(&bytes[code.start..code.end]),
                };
                let cell = if zero_size {
                    // A zero-size font paints nothing; the pen still moves by
                    // the spacing.
                    let spacing = style.char_spacing
                        + if key.len == 1 && key.value == 0x20 {
                            style.word_spacing
                        } else {
                            0.0
                        };
                    rp::GlyphCell {
                        plain_milli: 0.0,
                        step_x: spacing * style.horizontal_scale,
                        step_y: 0.0,
                        local_box: [0.0, 0.0, 0.0, 0.0],
                        own_outline: false,
                    }
                } else {
                    rp::glyph_cell(&code, style, page_index)?
                };
                codes.push((key, cell));
                Ok(())
            })?;
        }
        if codes.is_empty() {
            return Ok(());
        }
        self.letters += codes.len();
        // A Type 3 font can set its own colours, and a blend mode or transfer
        // function changes them: such a letter counts as standing out.
        let judge_colour = !type3 && state.blend == Blend::Normal;
        let ink = |alpha: f64, brush: Brush| Ink {
            alpha,
            colour: state.colour_of(brush).filter(|_| judge_colour),
        };
        let mut inks = Vec::with_capacity(2);
        if fill_used {
            inks.push(ink(state.fill_alpha, state.fill));
        }
        if stroke_used {
            inks.push(ink(state.stroke_alpha, state.stroke));
        }
        if clip_only {
            inks.push(Ink {
                alpha: 1.0,
                colour: None,
            });
        }
        let look = self.looks.len() as u32;
        if !self.in_comment {
            self.lines.push(TextLine::new(
                state.graphics.ctm.concat(text.matrix),
                style,
                &font.metrics,
            ));
            self.looks.push(LetterLook {
                clip: state.clip.clone(),
                group: state.group,
                inks,
                unclear: state.soft_mask || clip_only || self.unclear_layers > 0,
            });
        }
        let document = self.document;
        let glyph_text = font
            .text
            .get_or_init(|| rp::glyph_text_map(document, font.object, &font.metrics));
        for (key, cell) in codes {
            let transform = state.graphics.ctm.concat(text.matrix);
            let determinant = transform.a * transform.d - transform.b * transform.c;
            let mut bounds = rp::transform_glyph_box(transform, cell.local_box, page_index)?;
            if stroke_used {
                bounds = rp::inflate_stroked_text_bounds(bounds, &state.graphics, page_index)?;
            }
            let origin = transform.point(0.0, 0.0);
            let size = style.size.abs();
            let along = transform.point(size, 0.0);
            let up = transform.point(0.0, size);
            let em = (along.0 - origin.0)
                .hypot(along.1 - origin.1)
                .max((up.0 - origin.0).hypot(up.1 - origin.1));
            let em = if em.is_finite() { em } else { 0.0 };
            // The size of a Type 3 font says nothing without its own matrix,
            // which the box of the letter includes.
            let height = if type3 {
                f64::from((bounds.right - bounds.left).max(bounds.top - bounds.bottom))
            } else {
                em
            };
            let too_small = height < SMALLEST_LETTER - 1e-6 || determinant.abs() < 1e-12;
            let glyph_string = glyph_text.get(&key).map(String::as_str).filter(|text| {
                !text.is_empty() && !text.chars().any(|c| c == '\0' || c == '\u{FFFD}')
            });
            let ink = ink_place(transform, &cell, style, &font.metrics, glyph_string);
            let mut seq = self.next_seq();
            let shown = !invisible_style && !too_small;
            if shown && glyph_string.is_some_and(is_block_letter) {
                // It may cover what is under it, as a rectangle does.
                self.add_paint(
                    state,
                    Painted {
                        shape: Shape::Unknown,
                        bounds: area_of(bounds),
                        alpha: if fill_used {
                            state.fill_alpha
                        } else {
                            state.stroke_alpha
                        },
                        solid: false,
                        colour: None,
                        mask: None,
                    },
                )?;
                // The letter and what it paints are one: it does not cover
                // itself.
                seq = self.seq;
            }
            if (4..=7).contains(&mode) {
                let first = self.glyphs.len();
                text.clip = Some(match text.clip {
                    Some((existing, first)) => (rp::union_box(existing, bounds), first),
                    None => (bounds, first),
                });
            }
            let baseline = transform.point(0.0, style.rise);
            let above = transform.point(0.0, style.rise + style.size);
            let end = transform.point(cell.step_x, cell.step_y);
            text.matrix = text
                .matrix
                .concat(Matrix::translation(cell.step_x, cell.step_y));
            if self.in_comment {
                // The text of a comment is not read, only noticed.
                let blank = match glyph_string {
                    Some(text) => is_blank(text),
                    None => matches!(key.value, 0 | 0x20),
                };
                self.comment_letters |= shown
                    && !blank
                    && !state.dingbats
                    && rp::visible_graphics_bounds(bounds, state.graphics.clip, self.page_bounds)
                        .is_some();
                continue;
            }
            let text_range = match glyph_string {
                Some(value) => {
                    let start = self.glyph_text.len();
                    if start + value.len() > MAX_GLYPH_TEXT_BYTES_PER_PAGE {
                        return Err(too_complex(
                            page_index,
                            "its letters stand for too much text",
                        ));
                    }
                    self.glyph_text.push_str(value);
                    Some((start as u32, value.len() as u32))
                }
                None => None,
            };
            let left = rp::visible_graphics_bounds(bounds, state.graphics.clip, self.page_bounds);
            self.glyphs.push(ScannedGlyph {
                seq,
                look,
                clip_only: clip_only && !too_small,
                bounds,
                ink,
                // What is painted over it, and what is behind it, is judged
                // once the whole page is known.
                visibility: if shown {
                    GlyphVisibility::Visible
                } else {
                    GlyphVisibility::Invisible
                },
                text: text_range,
                origin,
                end,
                em,
                baseline,
                up: (above.0 - baseline.0, above.1 - baseline.1),
                unclipped: left.map_or(0.0, |left| left.area() / bounds.area()),
                in_form: !self.form_stack.is_empty(),
            });
        }
        Ok(())
    }

    /// Judges what a reader sees of every letter, drops the pictures that are
    /// clipped away and, with `pictures`, judges how much of the others shows.
    fn judge(&mut self, pictures: bool) -> Result<()> {
        let mut judge = Judge::new(
            self.document,
            self.page_index,
            self.page_bounds,
            &self.paints,
            &self.groups,
            &self.masks,
        );
        for glyph in &mut self.glyphs {
            if glyph.visibility != GlyphVisibility::Visible {
                continue;
            }
            let Some(look) = self.looks.get(glyph.look as usize) else {
                continue;
            };
            glyph.visibility = judge.letter(&glyph.ink, glyph.seq, look)?;
            if glyph.visibility == GlyphVisibility::Unclear
                && glyph.text.is_some_and(|(start, length)| {
                    let (start, length) = (start as usize, length as usize);
                    self.glyph_text
                        .get(start..start + length)
                        .is_some_and(is_blank)
                })
            {
                // Nothing to see either way.
                glyph.visibility = GlyphVisibility::Visible;
            }
        }
        let images = std::mem::take(&mut self.images);
        for (mut image, place) in images.into_iter().zip(&self.picture_places) {
            let look = PictureLook {
                seq: place.seq,
                matrix: image.matrix,
                clip: &place.clip,
                group: place.group,
                unclear: place.unclear,
            };
            if !judge.picture_is_drawn(&look) {
                self.left_out_images += 1;
                continue;
            }
            if pictures {
                image.visibility = judge.picture(&look);
            }
            self.images.push(image);
        }
        Ok(())
    }

    fn draw_xobject(
        &mut self,
        resources: &Resources<'a>,
        operation: &Operation,
        state: &ScanState,
        hidden: bool,
    ) -> Result<()> {
        let page_index = self.page_index;
        let document = self.document;
        rp::require_operands(operation, 1, page_index)?;
        let name = name_operand(operation, page_index)?;
        // A missing XObject paints nothing.
        let Some(object) = self.resource(resources, b"XObject", name) else {
            return Ok(());
        };
        let Ok((id, resolved)) = document.dereference(object) else {
            return Ok(());
        };
        let Ok(stream) = resolved.as_stream() else {
            return Ok(());
        };
        let subtype = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|object| document.dereference(object).ok())
            .and_then(|(_, object)| object.as_name().ok());
        let shows = self.own_layer_visible(&stream.dict);
        let hidden = hidden || shows == Some(false);
        let unclear_outside = self.unclear_layers;
        self.unclear_layers += usize::from(shows.is_none());
        let result = match subtype {
            Some(b"Image") => {
                let data = match id {
                    Some(id) => ImageData::Indirect(id),
                    None => ImageData::Owned(Box::new(stream.clone())),
                };
                self.draw_image(ImageKind::XObject, data, stream, state, hidden)
            }
            Some(b"Form") => self.draw_form(resources, stream, id, name, state, hidden),
            _ => Ok(()),
        };
        self.unclear_layers = unclear_outside;
        result
    }

    fn draw_image(
        &mut self,
        kind: ImageKind,
        data: ImageData,
        stream: &Stream,
        state: &ScanState,
        hidden: bool,
    ) -> Result<()> {
        let page_index = self.page_index;
        let matrix = state.graphics.ctm;
        let corners = [
            matrix.point(0.0, 0.0),
            matrix.point(1.0, 0.0),
            matrix.point(0.0, 1.0),
            matrix.point(1.0, 1.0),
        ];
        let placed = BoxPts {
            left: corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min) as f32,
            right: corners
                .iter()
                .map(|p| p.0)
                .fold(f64::NEG_INFINITY, f64::max) as f32,
            bottom: corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min) as f32,
            top: corners
                .iter()
                .map(|p| p.1)
                .fold(f64::NEG_INFINITY, f64::max) as f32,
        };
        let determinant = matrix.a * matrix.d - matrix.b * matrix.c;
        let shown = if !hidden
            && state.fill_alpha > 0.0
            && determinant.abs() > 1e-12
            && placed.is_finite_and_nonempty()
        {
            rp::visible_graphics_bounds(placed, state.graphics.clip, self.page_bounds)
        } else {
            None
        };
        let Some(shown) = shown else {
            if !self.in_comment {
                self.left_out_images += 1;
            }
            return Ok(());
        };
        let stencil = is_stencil(self.document, &stream.dict);
        let mask = image_has_transparency(self.document, &stream.dict).then(|| Mask {
            data: data.clone(),
            matrix,
        });
        let (shape, bounds) = match exact_box(matrix, [0.0, 0.0, 1.0, 1.0]) {
            Some(rect) => (Shape::Bounds, area_of(rect)),
            None => {
                let outline = Outline::unit_square(matrix);
                let bounds = outline.bounds();
                (Shape::Fill(Box::new(outline)), bounds)
            }
        };
        self.add_paint(
            state,
            Painted {
                shape,
                bounds,
                alpha: state.fill_alpha,
                solid: !(stencil && state.fill.pattern),
                colour: if stencil {
                    state.colour_of(state.fill)
                } else {
                    None
                },
                mask,
            },
        )?;
        if self.in_comment {
            return Ok(());
        }
        // Too faint to see, like a letter with that opacity. Many such
        // pictures together can still hide what is under them.
        if is_faint(state.fill_alpha * self.group_alpha(state.group)) {
            self.left_out_images += 1;
            return Ok(());
        }
        if has_long_filter_name(self.document, &stream.dict) {
            return Err(too_complex(
                page_index,
                format!("a filter name is over {MAX_NAME_BYTES} bytes"),
            ));
        }
        if self.images.len() >= MAX_IMAGES_PER_PAGE {
            return Err(PdfCoreError::ResourceLimit(format!(
                "page {page_index}: more than {MAX_IMAGES_PER_PAGE} images"
            )));
        }
        self.images.push(ScannedImage {
            kind,
            data,
            matrix,
            placed,
            shown,
            visibility: ImageVisibility::Shown,
        });
        self.picture_places.push(PicturePlace {
            // What it paints itself comes no later than this.
            seq: self.seq,
            clip: state.clip.clone(),
            group: state.group,
            unclear: state.soft_mask || self.unclear_layers > 0,
        });
        Ok(())
    }

    fn draw_form(
        &mut self,
        resources: &Resources<'a>,
        stream: &'a Stream,
        id: Option<ObjectId>,
        name: &[u8],
        state: &ScanState,
        hidden: bool,
    ) -> Result<()> {
        let page_index = self.page_index;
        let document = self.document;
        let label = format!("Form XObject /{}", String::from_utf8_lossy(name));
        let bbox_object = stream
            .dict
            .get(b"BBox")
            .map_err(|_| rp::unsupported(page_index, format!("{label} has no /BBox")))?;
        let bbox_array = rp::deref(document, bbox_object)?
            .as_array()
            .map_err(|_| rp::unsupported(page_index, format!("{label} /BBox is not an array")))?;
        let bbox = rp::number_array::<4>(document, bbox_array, page_index, "Form XObject /BBox")?;
        if bbox[0] == bbox[2] || bbox[1] == bbox[3] {
            // A degenerate /BBox clips everything away.
            return Ok(());
        }
        let matrix = match stream.dict.get(b"Matrix") {
            Ok(object) => {
                let array = rp::deref(document, object)?.as_array().map_err(|_| {
                    rp::unsupported(page_index, format!("{label} /Matrix is not an array"))
                })?;
                let values =
                    rp::number_array::<6>(document, array, page_index, "Form XObject /Matrix")?;
                Matrix {
                    a: values[0],
                    b: values[1],
                    c: values[2],
                    d: values[3],
                    e: values[4],
                    f: values[5],
                }
            }
            Err(_) => Matrix::IDENTITY,
        };
        let form_ctm = state.graphics.ctm.concat(matrix);
        if !form_ctm.is_finite() {
            return Err(rp::unsupported(
                page_index,
                format!("{label} matrix is non-finite"),
            ));
        }
        let form_bounds = rp::transform_box(form_ctm, bbox, page_index)?;
        if let Some(id) = id
            && self.form_stack.contains(&id)
        {
            return Err(rp::unsupported(
                page_index,
                format!("{label} invokes itself"),
            ));
        }
        if self.form_stack.len() >= MAX_FORM_DEPTH {
            return Err(too_complex(
                page_index,
                "Form XObject nesting exceeds 64 levels",
            ));
        }
        let local_resources = stream
            .dict
            .get(b"Resources")
            .ok()
            .map(|object| rp::deref(document, object))
            .transpose()?
            .map(|object| {
                object.as_dict().map_err(|_| {
                    rp::unsupported(
                        page_index,
                        format!("{label} /Resources is not a dictionary"),
                    )
                })
            })
            .transpose()?;
        // It is decoded again each time it is drawn, so its data counts each
        // time, as it is stored and as it is decoded.
        self.take_content(stream.content.len().saturating_add(FORM_DRAW_BYTES))?;
        let room =
            (MAX_CONTENT_BYTES_PER_PAGE - self.content_bytes).min(rp::MAX_DECODED_CONTENT_BYTES);
        let bytes = stream_content(stream, page_index, &label, room)?;
        self.take_content(bytes.len())?;
        let content = content_operations(&bytes, page_index, &format!("{label} content stream"))?;
        drop(bytes);
        let mut form_state = state.clone();
        form_state.graphics.ctm = form_ctm;
        match exact_box(form_ctm, bbox) {
            Some(rect) => form_state.clip_rect(rect),
            None => {
                // A turned or skewed /BBox: its bounds, and its exact corners.
                form_state
                    .graphics
                    .clip
                    .intersect(Some(form_bounds), ClipRule::NonZero);
                let corners = vec![
                    form_ctm.point(bbox[0], bbox[1]),
                    form_ctm.point(bbox[2], bbox[1]),
                    form_ctm.point(bbox[2], bbox[3]),
                    form_ctm.point(bbox[0], bbox[3]),
                ];
                form_state.clip.push(ClipShape::Path(Outline::new(
                    ClipRule::NonZero,
                    vec![corners],
                )));
            }
        }
        if let Some(isolated) = self.transparency_group(stream) {
            // The group is put on the page as one, with the opacity, blend
            // mode and soft mask in force here; its own content starts
            // without them.
            if isolated || state.fill_alpha < 1.0 || state.blend != Blend::Normal || state.soft_mask
            {
                self.groups.push(Group {
                    parent: state.group,
                    alpha: state.fill_alpha,
                    blend: state.blend,
                    masked: state.soft_mask,
                    isolated,
                });
                form_state.group = self.groups.len() - 1;
            }
            form_state.fill_alpha = 1.0;
            form_state.stroke_alpha = 1.0;
            form_state.blend = Blend::Normal;
            form_state.soft_mask = false;
        }
        // The form runs in a fresh text state; the text object, if any, is
        // the invoker's.
        let form_id = id.unwrap_or((0, 0));
        self.form_stack.push(form_id);
        let result = self.walk(
            resources.with(local_resources),
            &content.operations,
            form_state,
            hidden,
        );
        self.form_stack.pop();
        result
    }

    /// Whether a form is a transparency group, and then whether it is an
    /// isolated one.
    fn transparency_group(&self, stream: &Stream) -> Option<bool> {
        let document = self.document;
        let group = entry(document, &stream.dict, b"Group")?.as_dict().ok()?;
        (entry(document, group, b"S")?.as_name().ok()? == b"Transparency")
            .then(|| matches!(entry(document, group, b"I"), Some(Object::Boolean(true))))
    }

    fn apply_ext_gstate(
        &mut self,
        resources: &Resources<'a>,
        operation: &Operation,
        state: &mut ScanState,
    ) -> Result<()> {
        let page_index = self.page_index;
        let document = self.document;
        rp::require_operands(operation, 1, page_index)?;
        let name = name_operand(operation, page_index)?;
        let Some(object) = self.resource(resources, b"ExtGState", name) else {
            return Ok(());
        };
        let Ok(dict) = rp::deref(document, object)?.as_dict() else {
            return Ok(());
        };
        let value = |key: &[u8]| -> Result<Option<f64>> {
            dict.get(key)
                .ok()
                .map(|object| rp::number(document, object, page_index, "ExtGState value"))
                .transpose()
        };
        if let Some(alpha) = value(b"ca")? {
            state.fill_alpha = alpha.clamp(0.0, 1.0);
        }
        if let Some(alpha) = value(b"CA")? {
            state.stroke_alpha = alpha.clamp(0.0, 1.0);
        }
        if let Some(width) = value(b"LW")? {
            state.graphics.line_width = width.max(0.0);
        }
        if let Some(limit) = value(b"ML")? {
            state.graphics.miter_limit = limit.max(1.0);
        }
        if let Ok(mask) = dict.get(b"SMask") {
            state.soft_mask = rp::deref(document, mask)?.as_name().ok() != Some(b"None");
        }
        for key in [b"TR".as_slice(), b"TR2"] {
            if let Ok(function) = dict.get(key) {
                let function = rp::deref(document, function)?;
                state.transfer = !matches!(function.as_name().ok(), Some(b"Identity" | b"Default"));
            }
        }
        if let Ok(mode) = dict.get(b"BM") {
            let mode = rp::deref(document, mode)?;
            let first = match mode {
                Object::Array(items) => items.first().and_then(|item| item.as_name().ok()),
                other => other.as_name().ok(),
            };
            state.blend = blend_mode(first);
        }
        if let Ok(cap) = dict.get(b"LC") {
            state.cap = self.cap(cap);
        }
        if let Ok(join) = dict.get(b"LJ") {
            state.join = self.join(join);
        }
        if let Ok(dash) = dict.get(b"D") {
            // The dash array and where it starts.
            state.dashed = rp::deref(document, dash)?
                .as_array()
                .ok()
                .and_then(|dash| dash.first())
                .is_none_or(|dashes| self.is_dashed(dashes));
        }
        if dict.has(b"Font") {
            return Err(rp::unsupported(
                page_index,
                "ExtGState /Font is not supported for page text",
            ));
        }
        Ok(())
    }

    /// Draws the comments and form fields of the page over its content, and
    /// notices whether any that a reader can see has text of its own.
    fn draw_comments(&mut self, page_id: ObjectId) -> Result<()> {
        let document = self.document;
        let Ok(page) = document.get_dictionary(page_id) else {
            return Ok(());
        };
        let Some(annotations) = entry(document, page, b"Annots").and_then(|o| o.as_array().ok())
        else {
            return Ok(());
        };
        if annotations.len() > MAX_ANNOTATIONS_PER_PAGE {
            return Err(too_complex(
                self.page_index,
                format!("more than {MAX_ANNOTATIONS_PER_PAGE} comments and form fields"),
            ));
        }
        for annotation in annotations {
            self.check_steps()?;
            let Some(dict) = document
                .dereference(annotation)
                .ok()
                .and_then(|(_, object)| object.as_dict().ok())
            else {
                continue;
            };
            let flags = entry(document, dict, b"F")
                .and_then(|object| object.as_i64().ok())
                .unwrap_or(0);
            // Hidden, or not shown in a viewer.
            if flags & (2 | 32) != 0 {
                continue;
            }
            let shows = self.own_layer_visible(dict);
            if shows != Some(false) {
                self.unclear_layers = usize::from(shows.is_none());
                self.draw_comment(dict)?;
                self.unclear_layers = 0;
            }
        }
        Ok(())
    }

    fn draw_comment(&mut self, dict: &'a Dictionary) -> Result<()> {
        let document = self.document;
        let subtype = entry(document, dict, b"Subtype")
            .and_then(|object| object.as_name().ok())
            .unwrap_or_default();
        if subtype == b"Popup" {
            return Ok(());
        }
        let link = subtype == b"Link";
        let appearance = appearance_of(document, dict);
        if !link && !matches!(appearance, Appearance::Missing) {
            self.other_content = true;
        }
        let page = area_of(self.page_bounds);
        let Some(rect) = entry(document, dict, b"Rect")
            .and_then(|object| object.as_array().ok())
            .and_then(|rect| {
                rp::number_array::<4>(document, rect, self.page_index, "annotation /Rect").ok()
            })
            .map(|[x0, y0, x1, y1]| [x0.min(x1), x0.max(x1), y0.min(y1), y0.max(y1)])
            .filter(|rect| common(*rect, page).is_some())
        else {
            // Off the page, or of no size: nobody sees it.
            return Ok(());
        };
        if !link && !self.comment_text {
            self.comment_text = self.has_own_text(dict, subtype);
        }

        let drawn = match appearance {
            Appearance::Nothing => return Ok(()),
            Appearance::Missing => {
                // Marks on text and note icons let the page show; how a
                // viewer draws anything else is up to the viewer.
                if matches!(
                    subtype,
                    b"Highlight" | b"Underline" | b"StrikeOut" | b"Squiggly" | b"Link" | b"Text"
                ) {
                    return Ok(());
                }
                false
            }
            Appearance::Drawing(id, stream) => {
                let paints = self.paints.len();
                let unclear_layers = self.unclear_layers;
                self.in_comment = !self.keeps_comment_letters;
                self.comment_letters = false;
                let result = self.draw_appearance(dict, subtype, rect, id, stream);
                self.in_comment = false;
                self.unclear_layers = unclear_layers;
                self.form_stack.clear();
                if !link {
                    self.comment_text |= self.comment_letters;
                }
                match result {
                    Ok(()) => true,
                    Err(error @ PdfCoreError::ResourceLimit(_)) => return Err(error),
                    Err(_) => {
                        // A drawing that cannot be followed may hide what is
                        // under it.
                        self.paints.truncate(paints);
                        false
                    }
                }
            }
        };
        if !drawn {
            self.add_paint(
                &ScanState::default(),
                Painted {
                    shape: Shape::Unknown,
                    bounds: rect,
                    alpha: 1.0,
                    solid: false,
                    colour: None,
                    mask: None,
                },
            )?;
        }
        Ok(())
    }

    /// Walks the drawing of a comment like a form, placed as PDF says: the
    /// box around its turned `/BBox` is fitted into `rect`.
    fn draw_appearance(
        &mut self,
        dict: &Dictionary,
        subtype: &[u8],
        rect: Area,
        id: ObjectId,
        stream: &'a Stream,
    ) -> Result<()> {
        let page_index = self.page_index;
        let document = self.document;
        let Some(place) = appearance_place(document, stream, rect, page_index)? else {
            return Ok(());
        };
        let mut state = ScanState::default();
        state.graphics.ctm = place;
        if let Some(blend) = entry(document, dict, b"BM") {
            state.blend = match blend_mode(blend.as_name().ok()) {
                Blend::Normal => Blend::Normal,
                // Not all viewers use the blend mode of the comment itself.
                _ => Blend::Other,
            };
        }
        // Form fields may use the fonts of the form.
        let form_resources = if subtype == b"Widget" {
            document
                .catalog()
                .ok()
                .and_then(|catalog| entry(document, catalog, b"AcroForm"))
                .and_then(|form| form.as_dict().ok())
                .and_then(|form| entry(document, form, b"DR"))
                .and_then(|resources| resources.as_dict().ok())
        } else {
            None
        };
        self.draw_form(
            &Resources(form_resources.into_iter().collect()),
            stream,
            Some(id),
            b"annotation appearance",
            &state,
            false,
        )
    }

    /// Whether a comment has a note, or a form field a value.
    fn has_own_text(&self, dict: &Dictionary, subtype: &[u8]) -> bool {
        let document = self.document;
        if entry(document, dict, b"Contents")
            .is_some_and(|text| holds_text(document, text, false, &self.steps))
            || entry(document, dict, b"RC")
                .is_some_and(|text| holds_text(document, text, true, &self.steps))
        {
            return true;
        }
        if subtype != b"Widget" {
            return false;
        }
        // The value and the type can be those of a field above this one.
        let (mut value, mut kind) = (None, None);
        let mut field = Some(dict);
        for _ in 0..MAX_FIELD_DEPTH {
            let Some(current) = field else {
                break;
            };
            value = value.or_else(|| entry(document, current, b"V"));
            kind = kind.or_else(|| {
                entry(document, current, b"FT").and_then(|object| object.as_name().ok())
            });
            field = entry(document, current, b"Parent").and_then(|object| object.as_dict().ok());
        }
        // The value of a button only names its state.
        kind != Some(b"Btn".as_slice())
            && value.is_some_and(|value| holds_text(document, value, false, &self.steps))
    }
}

/// Where the drawing of a comment is put on the page: the box around its turned
/// `/BBox` is fitted into `rect`. `None` when that box has no size.
pub(crate) fn appearance_place(
    document: &Document,
    stream: &Stream,
    rect: Area,
    page_index: u32,
) -> Result<Option<Matrix>> {
    let numbers = |key: &[u8]| entry(document, &stream.dict, key).and_then(|o| o.as_array().ok());
    let bbox = numbers(b"BBox")
        .ok_or_else(|| rp::unsupported(page_index, "annotation appearance has no /BBox"))?;
    let bbox = rp::number_array::<4>(document, bbox, page_index, "appearance /BBox")?;
    let matrix = match numbers(b"Matrix") {
        Some(values) => {
            let [a, b, c, d, e, f] =
                rp::number_array::<6>(document, values, page_index, "appearance /Matrix")?;
            Matrix { a, b, c, d, e, f }
        }
        None => Matrix::IDENTITY,
    };
    let corners = [
        matrix.point(bbox[0], bbox[1]),
        matrix.point(bbox[2], bbox[1]),
        matrix.point(bbox[2], bbox[3]),
        matrix.point(bbox[0], bbox[3]),
    ];
    let least = |values: [f64; 4]| values.into_iter().fold(f64::INFINITY, f64::min);
    let most = |values: [f64; 4]| values.into_iter().fold(f64::NEG_INFINITY, f64::max);
    let (left, right) = (least(corners.map(|p| p.0)), most(corners.map(|p| p.0)));
    let (bottom, top) = (least(corners.map(|p| p.1)), most(corners.map(|p| p.1)));
    if right <= left || top <= bottom {
        return Ok(None);
    }
    let across = (rect[1] - rect[0]) / (right - left);
    let up = (rect[3] - rect[2]) / (top - bottom);
    let place = Matrix {
        a: across,
        b: 0.0,
        c: 0.0,
        d: up,
        e: rect[0] - left * across,
        f: rect[2] - bottom * up,
    };
    if !place.is_finite() {
        return Err(rp::unsupported(
            page_index,
            "annotation appearance cannot be placed",
        ));
    }
    Ok(Some(place))
}

/// The normal appearance of a comment or form field.
pub(crate) enum Appearance<'a> {
    /// It has none: how it looks is up to the viewer.
    Missing,
    /// It draws nothing in its present state.
    Nothing,
    Drawing(ObjectId, &'a Stream),
}

/// The normal appearance (`/AP /N`) of a comment or form field, in the state
/// `/AS` names.
pub(crate) fn appearance_of<'a>(document: &'a Document, dict: &'a Dictionary) -> Appearance<'a> {
    // Drawings are streams, and those always have a number of their own.
    let drawing = |object: &'a Object| match document.dereference(object) {
        Ok((Some(id), Object::Stream(stream))) => Some(Appearance::Drawing(id, stream)),
        _ => None,
    };
    let Some(normal) = entry(document, dict, b"AP")
        .and_then(|object| object.as_dict().ok())
        .and_then(|appearances| appearances.get(b"N").ok())
    else {
        return Appearance::Missing;
    };
    if let Some(found) = drawing(normal) {
        return found;
    }
    let Some(states) = document
        .dereference(normal)
        .ok()
        .and_then(|(_, object)| object.as_dict().ok())
    else {
        return Appearance::Missing;
    };
    // A box that is not ticked often has no drawing for that.
    entry(document, dict, b"AS")
        .and_then(|object| object.as_name().ok())
        .and_then(|state| states.get(state).ok())
        .and_then(drawing)
        .unwrap_or(Appearance::Nothing)
}

/// A dictionary entry, its reference followed. `None` when it is missing.
fn entry<'a>(document: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    dict.get(key)
        .ok()
        .and_then(|object| document.dereference(object).ok())
        .map(|(_, object)| object)
        .filter(|object| !matches!(object, Object::Null))
}

/// Whether a text string, or a list of them, says anything. `markup` leaves
/// out what is between `<` and `>`. Many fields can share one long value, so
/// what is looked through counts in `steps`.
fn holds_text(document: &Document, object: &Object, markup: bool, steps: &Cell<u64>) -> bool {
    let says_something = |bytes: &[u8]| {
        if !take_steps(steps, 1 + bytes.len() / 64) {
            return false;
        }
        let wide = |from: fn([u8; 2]) -> u16| -> String {
            let units = bytes[2..]
                .chunks_exact(2)
                .map(|pair| from([pair[0], pair[1]]));
            char::decode_utf16(units)
                .map(|unit| unit.unwrap_or('\u{FFFD}'))
                .collect()
        };
        let text = if bytes.starts_with(&[0xFE, 0xFF]) {
            wide(u16::from_be_bytes)
        } else if bytes.starts_with(&[0xFF, 0xFE]) {
            wide(u16::from_le_bytes)
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        };
        let mut in_tag = false;
        text.chars().any(|c| {
            if markup && c == '<' {
                in_tag = true;
            } else if markup && c == '>' {
                in_tag = false;
            } else {
                return !in_tag && !is_blank_char(c);
            }
            false
        })
    };
    match object {
        Object::String(bytes, _) => says_something(bytes),
        // Long text can be a stream; it is not decoded here.
        Object::Stream(stream) => !stream.content.is_empty(),
        Object::Array(items) => items.iter().take(1_000).any(|item| {
            document.dereference(item).is_ok_and(
                |(_, item)| matches!(item, Object::String(bytes, _) if says_something(bytes)),
            )
        }),
        _ => false,
    }
}

/// Whether a picture names a filter with more than [`MAX_NAME_BYTES`].
/// A picture with more than 8 filters lists none, so no more are looked at.
fn has_long_filter_name(document: &Document, dict: &Dictionary) -> bool {
    let too_long = |object: &Object| {
        document
            .dereference(object)
            .ok()
            .and_then(|(_, object)| object.as_name().ok())
            .is_some_and(|name| name.len() > MAX_NAME_BYTES)
    };
    let Ok(filter) = dict.get(b"Filter").or_else(|_| dict.get(b"F")) else {
        return false;
    };
    match document.dereference(filter) {
        Ok((_, Object::Array(items))) => items.iter().take(8).any(too_long),
        _ => too_long(filter),
    }
}

/// A character that shows nothing.
fn is_blank_char(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2060}' | '\u{FEFF}')
}

fn is_blank(text: &str) -> bool {
    text.chars().all(is_blank_char)
}

/// The height of the strip above the baseline in which every letter has ink, in
/// font sizes: a little less than a small x.
const INK_HEIGHT: f64 = 0.4;
/// The strip leaves out this share of a letter's width on each side. The ink of
/// wide letters reaches at least that far, also in fonts of one width.
const INK_SIDE: f64 = 0.2;
/// The same for letters whose ink can be thin and in the middle, such as `l` or
/// a full stop.
const THIN_INK_SIDE: f64 = 0.4;
/// A letter whose own outline is known, and one of vertical writing, are judged
/// by their box without this share on each side.
const OUTLINE_INSET: f64 = 0.1;
const VERTICAL_INSET: f64 = 0.2;
/// Letters are judged by an area at least this wide and high, in points.
const LEAST_INK: f64 = 0.02;

/// Where a letter is judged. `transform` takes text space to user space.
fn ink_place(
    transform: Matrix,
    cell: &rp::GlyphCell,
    style: &rp::TextStyle,
    metrics: &rp::FontMetrics,
    text: Option<&str>,
) -> InkPlace {
    let type3 = metrics.is_type3();
    let [left, bottom, right, top] = cell.local_box;
    let inset = |from: f64, to: f64, share: f64| {
        let gap = share * (to - from);
        (from + gap, to - gap)
    };
    // The font size, negative in a font that stands on its head. That of a Type 3
    // font says nothing without its own matrix: take its highest letter instead.
    let height = if type3 {
        metrics.ascent() / 1000.0 * style.size
    } else {
        style.size
    };
    let upright = metrics.writing_mode() == rp::WritingMode::Horizontal;
    let has_line = upright && height * style.size > 0.0;
    let strip = (style.rise, style.rise + INK_HEIGHT * height);
    // A mark without a width of its own still has a place.
    let widened = |(from, to): (f64, f64), scale: f64| {
        let least = LEAST_INK / scale;
        if (to - from).abs() < least {
            let middle = 0.5 * (from + to);
            (middle - 0.5 * least, middle + 0.5 * least)
        } else {
            (from, to)
        }
    };
    let place = |across: (f64, f64), up: (f64, f64)| {
        let across = widened(across, transform.a.hypot(transform.b));
        let up = widened(up, transform.c.hypot(transform.d));
        transform.concat(Matrix {
            a: across.1 - across.0,
            b: 0.0,
            c: 0.0,
            d: up.1 - up.0,
            e: across.0,
            f: up.0,
        })
    };
    if cell.own_outline || !has_line {
        let share = if upright {
            OUTLINE_INSET
        } else {
            VERTICAL_INSET
        };
        let across = inset(left, right, share);
        let own = place(across, inset(bottom, top, share));
        let line = has_line.then(|| place(across, strip));
        return InkPlace::outline(own, line, is_low_script(text));
    }
    // The box of a Type 3 font is as wide as its widest letter: take the way to
    // the next letter instead.
    let step = cell.step_x - style.char_spacing * style.horizontal_scale;
    let (from, to) = if type3 && step != 0.0 {
        (step.min(0.0), step.max(0.0))
    } else {
        (left, right)
    };
    let (first, last) = ink_sides(text);
    let across = (from + first * (to - from), to - last * (to - from));
    InkPlace::strip(
        place(across, strip),
        ink_reaches_higher(text),
        is_low_script(text),
    )
}

/// Whether a letter, or a mark on one, is of a script in which many letters are
/// lower than a small x: Arabic, Syriac, Mandaic, N'Ko or Thaana. Not so for the
/// digits and signs of these scripts.
fn is_low_script(text: Option<&str>) -> bool {
    text.unwrap_or_default().chars().any(|c| {
        matches!(
            c,
            // Arabic, Syriac, Arabic Supplement, Thaana, N'Ko.
            '\u{600}'..='\u{7FF}'
                // Mandaic, Syriac Supplement, Arabic Extended-B and -A.
                | '\u{840}'..='\u{8FF}'
                // The joined forms of Arabic, and Arabic Extended-C.
                | '\u{FB50}'..='\u{FDFF}'
                | '\u{FE70}'..='\u{FEFC}'
                | '\u{10EC0}'..='\u{10EFF}'
        ) && (c.is_alphabetic() || is_combining_mark(c))
    })
}

/// The shares of a letter's width, from the left and from the right, that are
/// left out when its outline is not known.
fn ink_sides(text: Option<&str>) -> (f64, f64) {
    let mut chars = text.unwrap_or_default().chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return (INK_SIDE, INK_SIDE);
    };
    match c {
        // These stand in the lower left part of a square, or in its middle.
        '\u{3001}' | '\u{3002}' | '\u{FF0C}' | '\u{FF0E}' => (0.1, 0.7),
        'I' | 'J' | 'i' | 'j' | 'l' | '1' | '\u{CC}'..='\u{CF}' | '\u{EC}'..='\u{EF}' => {
            (THIN_INK_SIDE, THIN_INK_SIDE)
        }
        c if c.is_alphanumeric() || is_blank_char(c) => (INK_SIDE, INK_SIDE),
        _ => (THIN_INK_SIDE, THIN_INK_SIDE),
    }
}

/// Whether a letter can have ink above the strip that a reader could still
/// tell it by. Not so for small letters without an ascender, low signs and
/// spaces. `true` when the letter is not known.
fn ink_reaches_higher(text: Option<&str>) -> bool {
    let Some(text) = text else {
        return true;
    };
    !text.chars().all(|c| {
        is_blank_char(c)
            || matches!(
                c,
                'a' | 'c' | 'e' | 'g' | 'm'..='s' | 'u'..='z' | 'æ' | 'œ' | 'ı'
                    | '.' | ',' | ':' | ';' | '_' | '-' | '+' | '=' | '<' | '>' | '~'
                    | '\u{AB}' | '\u{AD}' | '\u{B7}' | '\u{BB}' | '\u{D7}'
                    | '\u{2010}'..='\u{2015}' | '\u{2022}' | '\u{2026}' | '\u{2212}'
                    | '\u{3001}' | '\u{3002}' | '\u{FF0C}' | '\u{FF0E}'
                    // Greek and Cyrillic.
                    | 'α' | 'γ' | 'ε' | 'η' | 'ι' | 'κ' | 'μ' | 'ν' | 'ο' | 'π'..='υ' | 'χ' | 'ω'
                    | '\u{430}' | '\u{432}'..='\u{438}' | '\u{43A}'..='\u{443}'
                    | '\u{445}'..='\u{44F}'
            )
    })
}

/// Letters that are blocks, such as U+2588: they can cover like a rectangle.
fn is_block_letter(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '\u{2580}'
                ..='\u{259F}' | '\u{25A0}' | '\u{25AC}' | '\u{25AE}' | '\u{25FC}' | '\u{2B1B}'
        )
    })
}

fn blend_mode(name: Option<&[u8]>) -> Blend {
    match name {
        Some(b"Normal" | b"Compatible") => Blend::Normal,
        Some(b"Multiply" | b"Darken") => Blend::Multiply,
        _ => Blend::Other,
    }
}

fn next_line(text: &mut TextObject, state: &ScanState) {
    text.line_matrix = text
        .line_matrix
        .concat(Matrix::translation(0.0, -state.graphics.text.leading));
    text.matrix = text.line_matrix;
}

/// Applies a pending clip. One axis-aligned rectangle (zero-area subpaths
/// such as a lone line ignored) is kept exactly as a rectangle. Any other
/// path keeps its bounds and also its exact shape, curves flattened. The
/// shape of a path that cannot be kept (more than [`MAX_PATH_POINTS`] points,
/// or past the page's [`MAX_CLIP_POINTS_PER_PAGE`]) is not known: what is
/// under it is unclear inside its bounds.
fn finish_path(
    state: &mut ScanState,
    path: &mut PathGeometry,
    outline: &mut PathOutline,
    clip_points: &mut usize,
) {
    if let Some(rule) = path.pending_clip {
        match outline.rectangle() {
            Some(rect) => state.clip_rect(rect),
            None => {
                state.graphics.clip.intersect(path.bounds, rule);
                if let Some(bounds) = path.bounds {
                    // A failed attempt costs its whole allowance, so the work
                    // of flattening stays within the page's limit.
                    let limit = MAX_CLIP_POINTS_PER_PAGE
                        .saturating_sub(*clip_points)
                        .min(MAX_PATH_POINTS);
                    let filled = outline.filled(rule, limit);
                    let used = filled.as_ref().map_or(limit, Outline::points);
                    *clip_points = clip_points.saturating_add(used);
                    state.clip.push(match filled {
                        Some(filled) => ClipShape::Path(filled),
                        None => ClipShape::Unknown(area_of(bounds)),
                    });
                }
            }
        }
    }
    *path = PathGeometry::default();
    *outline = PathOutline::default();
}

/// Whether an image is a stencil (`/ImageMask`), painted in the fill colour.
fn is_stencil(document: &Document, dict: &Dictionary) -> bool {
    [b"ImageMask".as_slice(), b"IM"]
        .iter()
        .any(|key| matches!(entry(document, dict, key), Some(Object::Boolean(true))))
}

/// Whether an image dictionary can let what is under it show through.
pub(crate) fn image_has_transparency(document: &Document, dict: &Dictionary) -> bool {
    let get = |long: &[u8], short: &[u8]| {
        dict.get(long)
            .or_else(|_| dict.get(short))
            .ok()
            .and_then(|object| document.dereference(object).ok())
            .map(|(_, object)| object)
    };
    let soft_mask =
        get(b"SMask", b"SMask").is_some_and(|object| object.as_name().ok() != Some(b"None"));
    let mask = get(b"Mask", b"Mask").is_some();
    let in_data = get(b"SMaskInData", b"SMaskInData")
        .and_then(|object| object.as_i64().ok())
        .is_some_and(|value| value != 0);
    is_stencil(document, dict) || soft_mask || mask || in_data
}
