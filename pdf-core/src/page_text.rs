//! Zone 1 page text: the visible text of each page, with its page size,
//! rotation and counts of the text that was left out.
//!
//! Pages are read with the same pure-Rust fonts, encodings, ToUnicode maps,
//! glyph geometry and content-stream decoding that redaction uses
//! ([`crate::redact_pure`]), so text is placed exactly where redaction places
//! it. Text that is not visible is left out and counted:
//!
//! - `invisible`: rendering mode 3 (invisible) or 7 (clip only), fully
//!   transparent paint (`/ca` or `/CA` 0 for the modes that use them), a zero
//!   font size, horizontal scale or transform, optional content that is off
//!   in the document's default configuration, and text filled in plain white
//!   with nothing painted behind it (not judged, so returned, under a blend
//!   mode other than Normal, a soft mask or a transfer function, in its own
//!   graphics state or on any Form XObject it is drawn in);
//! - `clipped`: no part of the clipping region, the part inside every
//!   clipping path in force at once, comes within 0.01 pt of the glyph box.
//!   Clipping paths are applied exactly under their nonzero or even-odd rule,
//!   parts with no area (a lone line) adding nothing, and their overlap is
//!   swept exactly; curves are flattened to within 0.01 pt (and the margin
//!   grows by as much). A
//!   clipping shape that cannot be kept exactly (a path of more than 16,384
//!   points after flattening, or the glyph outlines of text clipping modes 4
//!   to 7) hides all text drawn under it, which is counted here;
//! - `covered`: painted over later on the page by an opaque, unmasked
//!   rectangle fill (drawn with `re` or as one closed four-corner path whose
//!   edges are axis-aligned) or image whose exact edges are known, or by
//!   several of them together, the middle of the glyph box (a tenth in from
//!   each side) lying inside the painted part. One that a clipping path
//!   other than a plain rectangle cuts within that middle is not counted;
//! - `outside_page`: outside the page box (CropBox, else MediaBox);
//! - `unmapped`: visible glyphs whose font gives no Unicode text.
//!
//! Annotation and form-field text is not page content and is not read.
//! Constructs the reader cannot prove fail closed: the page reports a failure
//! and no text, while other pages are still read.

use std::collections::BTreeSet;
use std::sync::Arc;

use lopdf::content::Operation;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::error::{PdfCoreError, Result};
use crate::page_find::{self, PhraseQuery, PhraseResult};
use crate::page_reason::PageReadReason;
use crate::redact_pure::{
    self as rp, ClipRule, CodeKey, FontResolver, GraphicsState, Matrix, PathGeometry,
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
/// Most opaque covers one page records.
const MAX_COVERS_PER_PAGE: usize = 20_000;
/// Most glyph-against-cover comparisons one page may make.
const MAX_COVER_CHECKS_PER_PAGE: u64 = 50_000_000;
/// Gaps between opaque covers up to this wide (points) do not show text:
/// rounding leaves such gaps between strips that touch.
const COVER_SLIVER: f64 = 0.01;
/// Most text bytes one page returns.
const MAX_TEXT_BYTES_PER_PAGE: usize = 8 * 1024 * 1024;
/// Most text bytes one call returns.
const MAX_TEXT_BYTES_PER_CALL: usize = 64 * 1024 * 1024;
/// Deepest Form XObject nesting.
const MAX_FORM_DEPTH: usize = 64;
/// Deepest `q` nesting.
const MAX_GRAPHICS_STACK: usize = 10_000;
/// Deepest optional-content visibility expression.
const MAX_VISIBILITY_DEPTH: usize = 16;
/// Most annotations inspected per page.
const MAX_ANNOTATIONS_PER_PAGE: usize = 10_000;
/// Most points one path keeps for exact shape checks, curves flattened. A
/// longer clipping path has no known shape: text drawn under it is counted as
/// clipped.
const MAX_PATH_POINTS: usize = 16_384;
/// Curves are flattened into straight segments that stay within this many
/// points of the curve.
const FLATTEN_TOLERANCE: f64 = 0.01;
/// Most points of exact clipping paths one page keeps; further clipping
/// paths have no known shape, so text drawn under them is counted as clipped.
const MAX_CLIP_POINTS_PER_PAGE: usize = 2_000_000;
/// Deepest halving of one curve while flattening it.
const MAX_FLATTEN_DEPTH: u32 = 16;
/// Narrower parts of a clipping region than this, in points, are ignored.
const CLIP_SLIVER: f64 = 1e-7;
/// A page whose visible images cover at least this share of it needs
/// recognition even with some visible text: a scanned body with a native
/// header or footer.
pub(crate) const RECOGNITION_IMAGE_SHARE: f64 = 0.25;
/// Most glyph-against-clip-edge checks on one page.
const MAX_CLIP_CHECKS_PER_PAGE: u64 = 50_000_000;
/// A glyph this close to a clipping region may show (for a curved clipping
/// path, [`FLATTEN_TOLERANCE`] is added).
const CLIP_EDGE_MARGIN: f64 = 0.01;
/// Painted areas kept per page to judge white text (DK-82 N2). Past this, or
/// past [`MAX_PAINT_CHECKS_PER_PAGE`], white text is returned as visible.
const MAX_PAINTS_PER_PAGE: usize = 20_000;
const MAX_PAINT_CHECKS_PER_PAGE: u64 = 50_000_000;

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
    /// Invisible mode, transparent, zero-size or hidden optional content, or
    /// filled in white on the plain page with nothing painted behind it.
    pub invisible: u64,
    /// Outside the clipping path.
    pub clipped: u64,
    /// Painted over by later opaque content.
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
    /// Set when the page could not be read; the text is then empty.
    pub failure: Option<PageFailure>,
    /// Visible text in content order; lines end with `\n`.
    pub text: String,
    /// At least one visible glyph has non-blank text.
    pub has_visible_text: bool,
    /// The page shows images and no visible text.
    pub image_only: bool,
    /// The page shows something but no readable text (images, drawings,
    /// outlined text or glyphs without Unicode), its images cover at least a
    /// quarter of the page (a scanned body with a native text header), or it
    /// could not be read.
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
    /// Set when the region's page could not be read.
    pub failure: Option<PageFailure>,
    /// Visible text of the glyphs that touch the region.
    pub text: String,
    /// Every glyph touching the region, visible or not, mapped or not.
    pub glyph_count: u64,
    /// Glyphs touching the region that are not visible.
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
        let geometry = loaded.geometry(page_index).ok();
        let page = match loaded.scan_page(page_index) {
            Ok(scan) => {
                for (index, region) in options.regions.iter().enumerate() {
                    if region.page_index == page_index {
                        regions[index] = Some(scan.region_text(index, region));
                    }
                }
                let summary = scan.summary();
                for (index, phrase) in options.phrases.iter().enumerate() {
                    if phrase.page_index == page_index {
                        phrases[index] = Some(PhraseResult {
                            index,
                            page_index,
                            reason: summary.reason,
                            places: page_find::find_phrase(
                                &scan,
                                &phrase.text,
                                &mut phrase_lines_left,
                            )?,
                        });
                    }
                }
                let text = scan.visible_text()?;
                total_text = total_text.saturating_add(text.len());
                if total_text > MAX_TEXT_BYTES_PER_CALL {
                    return Err(PdfCoreError::ResourceLimit(format!(
                        "page text exceeds the {MAX_TEXT_BYTES_PER_CALL} byte limit for one call; read fewer pages"
                    )));
                }
                PageText {
                    page_index,
                    geometry: Some(scan.geometry),
                    failure: None,
                    text,
                    has_visible_text: summary.has_visible_text,
                    image_only: !summary.has_visible_text && summary.visible_images > 0,
                    needs_recognition: summary.needs_recognition,
                    reason: summary.reason,
                    has_comment_text: summary.has_comment_text,
                    empty: summary.empty,
                    visible_images: summary.visible_images,
                    left_out: summary.left_out,
                }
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
                    geometry,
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
        let document = crate::meta::load_for_read(pdf)?;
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

    /// Walks one page's content, Form XObjects included.
    pub(crate) fn scan_page(&self, page_index: u32) -> Result<PageScan> {
        let page_id = self.page_id(page_index)?;
        let geometry = self.geometry(page_index)?;
        let document = &self.document;
        let bytes = rp::strict_page_content(document, page_id, page_index)?;
        let content = rp::decode_content_strict(&bytes, page_index, "page content stream")?;
        let resources = rp::find_inherited(document, page_id, b"Resources")?
            .map(|object| rp::deref(document, object))
            .transpose()?
            .map(|object| {
                object
                    .as_dict()
                    .map_err(|_| rp::unsupported(page_index, "page /Resources is not a dictionary"))
            })
            .transpose()?;
        let mut scanner = Scanner {
            document,
            page_index,
            page_bounds: geometry.bounds(),
            optional_content: &self.optional_content,
            seq: 0,
            operations: 0,
            content_bytes: bytes.len(),
            glyphs: Vec::new(),
            glyph_text: String::new(),
            images: Vec::new(),
            left_out_images: 0,
            covers: Vec::new(),
            clip_checks: 0,
            clip_points: 0,
            paints: Vec::new(),
            paint_checks: 0,
            paints_unknown: false,
            other_content: false,
            form_stack: Vec::new(),
        };
        drop(bytes);
        scanner.walk(resources, &content.operations, ScanState::default(), false)?;
        scanner.inspect_annotations(page_id)?;
        scanner.mark_covered()?;
        Ok(PageScan {
            geometry,
            glyphs: scanner.glyphs,
            glyph_text: scanner.glyph_text,
            images: scanner.images,
            left_out_images: scanner.left_out_images,
            other_content: scanner.other_content,
        })
    }
}

// ---------------------------------------------------------------------------
// Optional content
// ---------------------------------------------------------------------------

/// The default optional-content configuration (`/OCProperties /D`).
struct OptionalContent {
    on: BTreeSet<ObjectId>,
    off: BTreeSet<ObjectId>,
    base_off: bool,
}

impl OptionalContent {
    fn read(document: &Document) -> Self {
        let mut config = Self {
            on: BTreeSet::new(),
            off: BTreeSet::new(),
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
                    if let Object::Reference(id) = item {
                        set.insert(*id);
                    }
                }
            }
        }
        config
    }

    fn group_visible(&self, id: ObjectId) -> bool {
        if self.off.contains(&id) {
            return false;
        }
        if self.on.contains(&id) {
            return true;
        }
        !self.base_off
    }

    /// Whether an optional-content group or membership dictionary is visible.
    /// Anything that cannot be resolved counts as hidden, so its content is
    /// never returned as visible.
    fn visible(&self, document: &Document, object: &Object, depth: usize) -> bool {
        if depth > MAX_VISIBILITY_DEPTH {
            return false;
        }
        let Ok((id, resolved)) = document.dereference(object) else {
            return false;
        };
        let Ok(dict) = resolved.as_dict() else {
            return false;
        };
        let kind = dict
            .get(b"Type")
            .ok()
            .and_then(|object| document.dereference(object).ok())
            .and_then(|(_, object)| object.as_name().ok());
        match kind {
            Some(b"OCG") => id.is_none_or(|id| self.group_visible(id)),
            Some(b"OCMD") => {
                if let Ok(expression) = dict.get(b"VE") {
                    return self.expression_visible(document, expression, depth + 1);
                }
                let groups: Vec<&Object> = match dict
                    .get(b"OCGs")
                    .ok()
                    .and_then(|object| document.dereference(object).ok())
                {
                    None | Some((_, Object::Null)) => return true,
                    Some((_, Object::Array(items))) => items.iter().collect(),
                    Some(_) => match dict.get(b"OCGs") {
                        Ok(object) => vec![object],
                        Err(_) => return true,
                    },
                };
                if groups.is_empty() {
                    return true;
                }
                let states: Vec<bool> = groups
                    .iter()
                    .map(|group| match group {
                        Object::Reference(id) => self.group_visible(*id),
                        Object::Null => true,
                        _ => false,
                    })
                    .collect();
                let policy = dict
                    .get(b"P")
                    .ok()
                    .and_then(|object| document.dereference(object).ok())
                    .and_then(|(_, object)| object.as_name().ok());
                match policy {
                    Some(b"AllOn") => states.iter().all(|state| *state),
                    Some(b"AnyOff") => states.iter().any(|state| !*state),
                    Some(b"AllOff") => states.iter().all(|state| !*state),
                    _ => states.iter().any(|state| *state),
                }
            }
            _ => false,
        }
    }

    fn expression_visible(&self, document: &Document, object: &Object, depth: usize) -> bool {
        if depth > MAX_VISIBILITY_DEPTH {
            return false;
        }
        if let Object::Reference(id) = object {
            return self.group_visible(*id);
        }
        let Ok((_, resolved)) = document.dereference(object) else {
            return false;
        };
        let Ok(items) = resolved.as_array() else {
            return false;
        };
        let Some(operator) = items.first().and_then(|item| item.as_name().ok()) else {
            return false;
        };
        let operands = &items[1..];
        let mut values = operands
            .iter()
            .map(|item| self.expression_visible(document, item, depth + 1));
        match operator {
            b"And" => !operands.is_empty() && values.all(|value| value),
            b"Or" => values.any(|value| value),
            b"Not" => operands.len() == 1 && values.next().is_some_and(|value| !value),
            _ => false,
        }
    }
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
    seq: u64,
    pub(crate) bounds: BoxPts,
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
}

impl ScannedGlyph {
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
    /// Draws something and has no visible text, or its images cover at least
    /// [`RECOGNITION_IMAGE_SHARE`] of the page (a scan with a native header).
    pub(crate) needs_recognition: bool,
    pub(crate) reason: Option<PageReadReason>,
    /// Set when the page was walked but cannot be read: a letter on it is
    /// unclear. The pictures of such a page are still listed.
    pub(crate) failure: Option<PageFailure>,
    pub(crate) has_comment_text: bool,
    pub(crate) empty: bool,
    pub(crate) visible_images: u64,
    pub(crate) left_out: LeftOutText,
}

/// Everything one page draws that the page APIs need.
pub(crate) struct PageScan {
    pub(crate) geometry: PageGeometry,
    pub(crate) glyphs: Vec<ScannedGlyph>,
    glyph_text: String,
    pub(crate) images: Vec<ScannedImage>,
    pub(crate) left_out_images: u64,
    other_content: bool,
}

impl PageScan {
    fn text_of(&self, glyph: &ScannedGlyph) -> Option<&str> {
        let (start, len) = glyph.text?;
        self.glyph_text
            .get(start as usize..start as usize + len as usize)
    }

    pub(crate) fn summary(&self) -> PageSummary {
        let mut left_out = LeftOutText::default();
        let mut has_visible_text = false;
        let mut visible_glyphs = false;
        for glyph in &self.glyphs {
            match glyph.visibility {
                GlyphVisibility::Visible => {
                    visible_glyphs = true;
                    match self.text_of(glyph) {
                        Some(text) => {
                            if !text.trim().is_empty() {
                                has_visible_text = true;
                            }
                        }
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
        let visible_images = self.images.len() as u64;
        let empty = !visible_glyphs && visible_images == 0 && !self.other_content;
        PageSummary {
            has_visible_text,
            needs_recognition: !empty
                && (!has_visible_text || self.image_share() >= RECOGNITION_IMAGE_SHARE),
            reason: None,
            failure: None,
            has_comment_text: false,
            empty,
            visible_images,
            left_out,
        }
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

    /// The visible text in content order.
    pub(crate) fn visible_text(&self) -> Result<String> {
        let mut builder = TextBuilder::default();
        self.build_text(&mut builder)?;
        Ok(builder.finish())
    }

    fn build_text(&self, builder: &mut TextBuilder) -> Result<()> {
        for (index, glyph) in self.glyphs.iter().enumerate() {
            if glyph.visibility == GlyphVisibility::Visible {
                builder.push(index, glyph, self.text_of(glyph));
                if builder.text.len() > MAX_TEXT_BYTES_PER_PAGE {
                    return Err(PdfCoreError::ResourceLimit(format!(
                        "page text exceeds the {MAX_TEXT_BYTES_PER_PAGE} byte page limit"
                    )));
                }
            }
        }
        Ok(())
    }

    fn region_text(&self, index: usize, area: &RedactArea) -> RegionText {
        let mut result = RegionText {
            index,
            page_index: area.page_index,
            failure: None,
            text: String::new(),
            glyph_count: 0,
            hidden_glyph_count: 0,
        };
        let Some(region) = self.geometry.region_box(area) else {
            return result;
        };
        let mut builder = TextBuilder::default();
        for (index, glyph) in self.glyphs.iter().enumerate() {
            let bounds = glyph.bounds;
            if !region.intersects(bounds.left, bounds.right, bounds.bottom, bounds.top) {
                continue;
            }
            result.glyph_count += 1;
            if glyph.visibility == GlyphVisibility::Visible {
                if builder.text.len() <= MAX_TEXT_BYTES_PER_PAGE {
                    builder.push(index, glyph, self.text_of(glyph));
                }
            } else {
                result.hidden_glyph_count += 1;
            }
        }
        result.text = builder.finish();
        result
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
/// back) adds a space.
#[derive(Default)]
struct TextBuilder {
    text: String,
    keep_letters: bool,
    letters: Vec<(std::ops::Range<usize>, usize)>,
    last: Option<(f64, f64, f64, (f64, f64))>,
}

impl TextBuilder {
    fn push(&mut self, index: usize, glyph: &ScannedGlyph, text: Option<&str>) {
        if let Some((end_x, end_y, em, direction)) = self.last {
            let dx = glyph.origin.0 - end_x;
            let dy = glyph.origin.1 - end_y;
            let along = dx * direction.0 + dy * direction.1;
            let across = (dx * direction.1 - dy * direction.0).abs();
            let em = em.max(glyph.em).max(f64::EPSILON);
            let starts_blank = text.is_some_and(|text| text.starts_with(char::is_whitespace));
            if across > 0.5 * em {
                while self.text.ends_with([' ', '\t']) {
                    self.text.pop();
                }
                if !self.text.is_empty() && !self.text.ends_with('\n') {
                    self.text.push('\n');
                }
            } else if (along > 0.15 * em || along < -0.5 * em)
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

/// The intersection of the axis-aligned rectangles among the clipping paths in
/// force. Every other clipping shape is in [`ScanState::clip_chain`].
#[derive(Debug, Clone, Copy)]
enum ExactClip {
    Unbounded,
    Rect(BoxPts),
    /// The rectangles do not overlap: nothing paints.
    Empty,
}

impl ExactClip {
    fn intersect(&mut self, rect: BoxPts) {
        *self = match *self {
            Self::Empty => Self::Empty,
            Self::Unbounded => Self::Rect(rect),
            Self::Rect(active) => match rp::intersect_box(active, rect) {
                Some(bounds) => Self::Rect(bounds),
                None => Self::Empty,
            },
        };
    }

    /// The part of an opaque rectangle inside the clipping rectangles.
    fn cover(self, rect: BoxPts) -> Option<BoxPts> {
        match self {
            Self::Unbounded => Some(rect),
            Self::Rect(clip) => rp::intersect_box(rect, clip),
            Self::Empty => None,
        }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorFamily {
    Gray,
    Rgb,
    Cmyk,
    Other,
}

#[derive(Debug, Clone)]
struct ScanState {
    graphics: GraphicsState,
    fill_alpha: f64,
    stroke_alpha: f64,
    soft_mask: bool,
    blend_normal: bool,
    fill_family: ColorFamily,
    fill_pattern: bool,
    fill_white: bool,
    /// A transfer function (`/TR`, `/TR2`) other than the identity is set.
    transfer: bool,
    /// Drawn inside a Form XObject invoked with a blend mode other than
    /// Normal, a soft mask or a transfer function: how white paint inside
    /// it looks on the page is not judged (DK-82 N2).
    effects_inherited: bool,
    exact_clip: ExactClip,
    /// The clipping shapes in force that are not one axis-aligned rectangle,
    /// newest first. A glyph that no part of their overlap (with
    /// [`Self::exact_clip`]) reaches is clipped.
    clip_chain: Option<Arc<ClipNode>>,
    /// Drawn inside a transparency group whose own paint is not opaque.
    group_not_opaque: bool,
}

impl Default for ScanState {
    fn default() -> Self {
        Self {
            graphics: GraphicsState::default(),
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            soft_mask: false,
            blend_normal: true,
            fill_family: ColorFamily::Gray,
            fill_pattern: false,
            fill_white: false,
            transfer: false,
            effects_inherited: false,
            exact_clip: ExactClip::Unbounded,
            clip_chain: None,
            group_not_opaque: false,
        }
    }
}

impl ScanState {
    fn paints_opaque(&self) -> bool {
        self.fill_alpha >= 1.0 && !self.soft_mask && self.blend_normal && !self.group_not_opaque
    }

    /// Paint here may look different from its own colour on the page: a
    /// blend mode other than Normal, a soft mask or a transfer function, in
    /// this state or in a Form XObject it is drawn in.
    fn effects_unmodelled(&self) -> bool {
        !self.blend_normal || self.soft_mask || self.transfer || self.effects_inherited
    }

    /// Clips to an axis-aligned rectangle known exactly.
    fn clip_rect(&mut self, rect: BoxPts) {
        self.graphics
            .clip
            .intersect(Some(inflate(rect, CLIP_EDGE_MARGIN)), ClipRule::NonZero);
        self.exact_clip.intersect(rect);
    }

    /// Adds a clipping shape that is not one axis-aligned rectangle.
    fn push_clip(&mut self, shape: ClipShape) {
        let parent = self.clip_chain.take();
        self.clip_chain = Some(Arc::new(ClipNode { shape, parent }));
    }
}

struct TextObject {
    matrix: Matrix,
    line_matrix: Matrix,
    clip_bounds: Option<BoxPts>,
    clip_mode_used: bool,
}

/// One step of a path outline, in user space.
#[derive(Debug, Clone, Copy)]
enum Vertex {
    Point((f64, f64)),
    /// A cubic Bézier curve from the previous vertex: two control points and
    /// the end point.
    Curve((f64, f64), (f64, f64), (f64, f64)),
}

impl Vertex {
    fn end(self) -> (f64, f64) {
        match self {
            Self::Point(point) | Self::Curve(_, _, point) => point,
        }
    }
}

/// The outline of the path being built, in user space. Curves are kept as
/// their control points and flattened only when the path clips.
#[derive(Debug, Default)]
struct PathOutline {
    subpaths: Vec<Vec<Vertex>>,
    /// The last subpath was closed (`h`, or an `re`).
    closed: bool,
    points: usize,
    /// The path has curves.
    curved: bool,
    /// The path has too many points or a non-finite one: only its bounds are
    /// known.
    inexact: bool,
}

/// Distance from `p` to the segment from `a` to `b`.
fn distance_to_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared > 0.0 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length_squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p.0 - (a.0 + t * dx)).hypot(p.1 - (a.1 + t * dy))
}

fn midpoint(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    (0.5 * (a.0 + b.0), 0.5 * (a.1 + b.1))
}

/// Appends a cubic Bézier curve from `p0`, flattened, to `out`, without its
/// start point. Each piece is halved until both control points lie within
/// [`FLATTEN_TOLERANCE`] of its chord; a curve stays inside the hull of its
/// control points, so every segment is that close to the curve. `false` when
/// `out` would pass `limit` points or a piece will not flatten.
fn flatten_curve(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    out: &mut Vec<(f64, f64)>,
    limit: usize,
) -> bool {
    let mut pieces = vec![(p0, p1, p2, p3, 0u32)];
    while let Some((p0, p1, p2, p3, depth)) = pieces.pop() {
        let flatness = distance_to_segment(p1, p0, p3).max(distance_to_segment(p2, p0, p3));
        if flatness <= FLATTEN_TOLERANCE {
            if out.len() >= limit {
                return false;
            }
            out.push(p3);
            continue;
        }
        if depth >= MAX_FLATTEN_DEPTH {
            return false;
        }
        let p01 = midpoint(p0, p1);
        let p12 = midpoint(p1, p2);
        let p23 = midpoint(p2, p3);
        let p012 = midpoint(p01, p12);
        let p123 = midpoint(p12, p23);
        let middle = midpoint(p012, p123);
        // Last in, first out: the first half is flattened first.
        pieces.push((middle, p123, p23, p3, depth + 1));
        pieces.push((p0, p01, p012, middle, depth + 1));
    }
    true
}

/// Two user-space coordinates that are equal up to floating-point error.
fn same_coordinate(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * (1.0 + a.abs().max(b.abs()))
}

fn same_point(a: (f64, f64), b: (f64, f64)) -> bool {
    same_coordinate(a.0, b.0) && same_coordinate(a.1, b.1)
}

impl PathOutline {
    fn push(&mut self, vertex: Vertex, new_subpath: bool) {
        if self.inexact {
            return;
        }
        self.points += 1;
        let finite = match vertex {
            Vertex::Point(p) => p.0.is_finite() && p.1.is_finite(),
            Vertex::Curve(a, b, c) => [a.0, a.1, b.0, b.1, c.0, c.1]
                .iter()
                .all(|value| value.is_finite()),
        };
        if self.points > MAX_PATH_POINTS || !finite {
            self.make_inexact();
            return;
        }
        match self.subpaths.last_mut() {
            Some(subpath) if !new_subpath => subpath.push(vertex),
            _ => self.subpaths.push(vec![vertex]),
        }
    }

    fn make_inexact(&mut self) {
        self.inexact = true;
        self.subpaths = Vec::new();
    }

    fn move_to(&mut self, point: (f64, f64)) {
        self.push(Vertex::Point(point), true);
        self.closed = false;
    }

    /// After a close the next segment starts a new subpath at the closed
    /// subpath's first point.
    fn reopen(&mut self) {
        if self.closed {
            self.closed = false;
            if let Some(start) = self.subpaths.last().and_then(|subpath| subpath.first()) {
                let start = start.end();
                self.push(Vertex::Point(start), true);
            }
        }
    }

    /// The current point: the end of the last segment.
    fn current_point(&self) -> Option<(f64, f64)> {
        let subpath = self.subpaths.last()?;
        if self.closed {
            subpath.first().map(|vertex| vertex.end())
        } else {
            subpath.last().map(|vertex| vertex.end())
        }
    }

    fn line_to(&mut self, point: (f64, f64)) {
        self.reopen();
        self.push(Vertex::Point(point), false);
    }

    /// A cubic Bézier curve from the current point, in user space (an affine
    /// map keeps a Bézier curve's shape, so the transformed control points
    /// describe it). `None` for the first control point means the current
    /// point (`v`).
    fn curve_to(&mut self, first: Option<(f64, f64)>, second: (f64, f64), end: (f64, f64)) {
        self.reopen();
        if self.inexact {
            return;
        }
        let Some(start) = self.current_point() else {
            self.make_inexact();
            return;
        };
        self.curved = true;
        self.push(Vertex::Curve(first.unwrap_or(start), second, end), false);
    }

    fn rect(&mut self, corners: [(f64, f64); 4]) {
        self.push(Vertex::Point(corners[0]), true);
        for corner in &corners[1..] {
            self.push(Vertex::Point(*corner), false);
        }
        self.closed = true;
    }

    /// The outline as straight-line subpaths, curves flattened, or `None`
    /// when it would pass `limit` points or a curve will not flatten.
    fn flattened(&self, limit: usize) -> Option<Vec<Vec<(f64, f64)>>> {
        if self.inexact {
            return None;
        }
        let mut total = 0usize;
        let mut subpaths = Vec::with_capacity(self.subpaths.len());
        for subpath in &self.subpaths {
            let mut points: Vec<(f64, f64)> = Vec::with_capacity(subpath.len());
            for vertex in subpath {
                let limit = limit.saturating_sub(total);
                match *vertex {
                    Vertex::Point(point) => {
                        if points.len() >= limit {
                            return None;
                        }
                        points.push(point);
                    }
                    Vertex::Curve(first, second, end) => {
                        let start = *points.last()?;
                        if !flatten_curve(start, first, second, end, &mut points, limit) {
                            return None;
                        }
                    }
                }
            }
            total += points.len();
            subpaths.push(points);
        }
        Some(subpaths)
    }

    /// The exact box of a path that is one closed, axis-aligned rectangle in
    /// user space, whether drawn with `re` or as four lines. Subpaths with
    /// fewer than three distinct points enclose nothing and are ignored; any
    /// other second subpath, a curve or a non-rectangular corner gives `None`.
    fn rectangle(&self) -> Option<BoxPts> {
        if self.inexact || self.curved {
            return None;
        }
        let mut found = None;
        for subpath in &self.subpaths {
            let mut corners: Vec<(f64, f64)> = Vec::with_capacity(subpath.len());
            for vertex in subpath {
                let point = vertex.end();
                if corners.last().is_none_or(|last| !same_point(*last, point)) {
                    corners.push(point);
                }
            }
            if corners.len() > 1 && same_point(corners[0], corners[corners.len() - 1]) {
                corners.pop();
            }
            if corners.len() < 3 {
                continue;
            }
            if found.is_some() || corners.len() != 4 {
                return None;
            }
            let [p0, p1, p2, p3] = [corners[0], corners[1], corners[2], corners[3]];
            let horizontal_first = same_coordinate(p0.1, p1.1)
                && same_coordinate(p1.0, p2.0)
                && same_coordinate(p2.1, p3.1)
                && same_coordinate(p3.0, p0.0);
            let vertical_first = same_coordinate(p0.0, p1.0)
                && same_coordinate(p1.1, p2.1)
                && same_coordinate(p2.0, p3.0)
                && same_coordinate(p3.1, p0.1);
            if !horizontal_first && !vertical_first {
                return None;
            }
            let bounds = BoxPts {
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
            found = Some(bounds.is_finite_and_nonempty().then_some(bounds)?);
        }
        found
    }
}

/// A clipping path kept exactly in user space: straight lines, and curves
/// flattened to within [`FLATTEN_TOLERANCE`].
#[derive(Debug)]
struct ClipPath {
    rule: ClipRule,
    /// Each subpath is implicitly closed.
    subpaths: Vec<Vec<(f64, f64)>>,
    edges: u64,
    /// `[left, right, bottom, top]` of every point.
    bounds: [f64; 4],
    /// How close the region must come to a glyph for the glyph to show.
    margin: f64,
}

/// A clipping shape other than one axis-aligned rectangle.
#[derive(Debug)]
enum ClipShape {
    Path(ClipPath),
    /// A clipping shape that is not known: a path with more than
    /// [`MAX_PATH_POINTS`] points (curves flattened) or past the page's
    /// [`MAX_CLIP_POINTS_PER_PAGE`], or the glyph outlines of text drawn in a
    /// clipping render mode (4 to 7). Text drawn under it is counted as
    /// clipped, and opaque paint under it as painting all of its bounds.
    Unknown,
}

/// One link of the clipping shapes in force, newest first. Linked so that
/// `q` copies the state without copying the shapes.
#[derive(Debug)]
struct ClipNode {
    shape: ClipShape,
    parent: Option<Arc<ClipNode>>,
}

impl Drop for ClipNode {
    // Unlinks a long chain without recursing once per link.
    fn drop(&mut self) {
        let mut next = self.parent.take();
        while let Some(node) = next {
            match Arc::try_unwrap(node) {
                Ok(mut node) => next = node.parent.take(),
                Err(_) => break,
            }
        }
    }
}

fn clip_shapes(chain: &Option<Arc<ClipNode>>) -> impl Iterator<Item = &ClipShape> {
    std::iter::successors(chain.as_deref(), |node| node.parent.as_deref()).map(|node| &node.shape)
}

/// Adds `amount` to a page's clip-check count, failing the page past the
/// limit.
fn charge_clip_checks(checks: &mut u64, amount: u64, page_index: u32) -> Result<()> {
    *checks = checks.saturating_add(amount);
    if *checks > MAX_CLIP_CHECKS_PER_PAGE {
        return Err(PdfCoreError::ResourceLimit(format!(
            "page {page_index}: too many glyphs inside clipping paths to check"
        )));
    }
    Ok(())
}

/// The part of the segment from `a` to `b` inside the closed box, as the
/// segment's parameters `(start, end)`, or `None` when it misses the box.
fn clip_segment(a: (f64, f64), b: (f64, f64), area: [f64; 4]) -> Option<(f64, f64)> {
    let [left, right, bottom, top] = area;
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut start, mut end) = (0.0f64, 1.0f64);
    for (p, q) in [
        (-dx, a.0 - left),
        (dx, right - a.0),
        (-dy, a.1 - bottom),
        (dy, top - a.1),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let ratio = q / p;
            if p < 0.0 {
                if ratio > end {
                    return None;
                }
                start = start.max(ratio);
            } else {
                if ratio < start {
                    return None;
                }
                end = end.min(ratio);
            }
        }
    }
    Some((start, end))
}

type Segment = ((f64, f64), (f64, f64));

/// The height at which two segments cross, if they do.
fn crossing_height(first: Segment, second: Segment) -> Option<f64> {
    let (p, r) = (first.0, (first.1.0 - first.0.0, first.1.1 - first.0.1));
    let (q, s) = (second.0, (second.1.0 - second.0.0, second.1.1 - second.0.1));
    let denominator = r.0 * s.1 - r.1 * s.0;
    if denominator == 0.0 || !denominator.is_finite() {
        return None;
    }
    let t = ((q.0 - p.0) * s.1 - (q.1 - p.1) * s.0) / denominator;
    let u = ((q.0 - p.0) * r.1 - (q.1 - p.1) * r.0) / denominator;
    let on_segment = -1e-9..=1.0 + 1e-9;
    (on_segment.contains(&t) && on_segment.contains(&u)).then_some(p.1 + t * r.1)
}

/// Which parts of a box a clipping region reaches.
#[derive(Debug, Clone, Copy, Default)]
struct BoxCoverage {
    /// Some part of the box is inside the region.
    inside: bool,
    /// Some part of the box is outside the region.
    outside: bool,
}

impl ClipPath {
    fn new(rule: ClipRule, subpaths: Vec<Vec<(f64, f64)>>, margin: f64) -> Self {
        let mut bounds = [
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        for point in subpaths.iter().flatten() {
            bounds[0] = bounds[0].min(point.0);
            bounds[1] = bounds[1].max(point.0);
            bounds[2] = bounds[2].min(point.1);
            bounds[3] = bounds[3].max(point.1);
        }
        let edges = subpaths
            .iter()
            .filter(|subpath| subpath.len() > 1)
            .map(|subpath| subpath.len() as u64)
            .sum();
        Self {
            rule,
            subpaths,
            edges,
            bounds,
            margin,
        }
    }

    fn edges(&self) -> impl Iterator<Item = Segment> + '_ {
        self.subpaths
            .iter()
            .filter(|subpath| subpath.len() > 1)
            .flat_map(|subpath| {
                (0..subpath.len()).map(move |i| (subpath[i], subpath[(i + 1) % subpath.len()]))
            })
    }

    fn inside(&self, winding: i64, crossings: u64) -> bool {
        match self.rule {
            ClipRule::NonZero => winding != 0,
            ClipRule::EvenOdd => crossings % 2 == 1,
        }
    }

    /// Which parts of the box `[left, right, bottom, top]` lie inside the
    /// region under its fill rule, exactly: zero-area parts of the path (a
    /// line, a subpath doubled back on itself) add nothing. The box is cut
    /// into horizontal bands at every height where an edge inside it starts,
    /// ends, leaves the box or crosses another edge, so within a band the
    /// edges keep their order; each band's middle line then gives the
    /// winding of every piece of the band. Parts narrower than
    /// [`CLIP_SLIVER`] are ignored.
    fn coverage(&self, area: [f64; 4], checks: &mut u64, page_index: u32) -> Result<BoxCoverage> {
        let [left, right, bottom, top] = area;
        let [min_x, max_x, min_y, max_y] = self.bounds;
        if !(max_x > left && min_x < right && max_y > bottom && min_y < top) {
            return Ok(BoxCoverage {
                inside: false,
                outside: true,
            });
        }
        charge_clip_checks(checks, self.edges.max(1), page_index)?;
        let mut heights = vec![bottom, top];
        let mut meeting: Vec<Segment> = Vec::new();
        for (a, b) in self.edges() {
            if let Some((start, end)) = clip_segment(a, b, area) {
                heights.push(a.1 + start * (b.1 - a.1));
                heights.push(a.1 + end * (b.1 - a.1));
                meeting.push((a, b));
            }
        }
        let pairs = (meeting.len() as u64).saturating_mul(meeting.len() as u64) / 2;
        charge_clip_checks(checks, pairs, page_index)?;
        for (index, first) in meeting.iter().enumerate() {
            for second in &meeting[index + 1..] {
                if let Some(height) = crossing_height(*first, *second) {
                    heights.push(height);
                }
            }
        }
        heights.retain(|height| height.is_finite() && *height >= bottom && *height <= top);
        heights.sort_by(f64::total_cmp);
        heights.dedup();
        let bands = heights.len().saturating_sub(1) as u64;
        charge_clip_checks(checks, bands.saturating_mul(self.edges), page_index)?;
        let mut coverage = BoxCoverage::default();
        let mut crossings_inside: Vec<(f64, i64)> = Vec::new();
        for band in heights.windows(2) {
            if band[1] - band[0] <= CLIP_SLIVER {
                continue;
            }
            let y = 0.5 * (band[0] + band[1]);
            let mut winding = 0i64;
            let mut crossings = 0u64;
            crossings_inside.clear();
            for (a, b) in self.edges() {
                let direction = if a.1 <= y && b.1 > y {
                    1
                } else if b.1 <= y && a.1 > y {
                    -1
                } else {
                    continue;
                };
                let x = a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1);
                if x <= left {
                    winding += direction;
                    crossings += 1;
                } else if x < right {
                    crossings_inside.push((x, direction));
                }
            }
            crossings_inside.sort_by(|first, second| first.0.total_cmp(&second.0));
            let mut start = left;
            for &(x, direction) in &crossings_inside {
                if x - start > CLIP_SLIVER {
                    if self.inside(winding, crossings) {
                        coverage.inside = true;
                    } else {
                        coverage.outside = true;
                    }
                }
                winding += direction;
                crossings += 1;
                start = x;
            }
            if right - start > CLIP_SLIVER {
                if self.inside(winding, crossings) {
                    coverage.inside = true;
                } else {
                    coverage.outside = true;
                }
            }
            if coverage.inside && coverage.outside {
                break;
            }
        }
        Ok(coverage)
    }

    /// Whether the region holds the whole box.
    fn holds(&self, bounds: BoxPts, checks: &mut u64, page_index: u32) -> Result<bool> {
        let area = [
            f64::from(bounds.left),
            f64::from(bounds.right),
            f64::from(bounds.bottom),
            f64::from(bounds.top),
        ];
        Ok(!self.coverage(area, checks, page_index)?.outside)
    }
}

/// Whether opaque paint drawn under `chain` paints all of `inner`: every
/// exact shape holds it. A shape that is not known counts as holding it, so
/// text under paint it may let through is left out.
fn chain_holds(
    chain: &Option<Arc<ClipNode>>,
    inner: BoxPts,
    checks: &mut u64,
    page_index: u32,
) -> Result<bool> {
    for shape in clip_shapes(chain) {
        charge_clip_checks(checks, 1, page_index)?;
        if let ClipShape::Path(path) = shape
            && !path.holds(inner, checks, page_index)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The box `shown` grown by `margin` on every side and cut to the clipping
/// rectangle `rect`, as `[left, right, bottom, top]`, or `None` when nothing
/// of it is left.
fn clip_area(shown: BoxPts, margin: f64, rect: Option<BoxPts>) -> Option<[f64; 4]> {
    let mut area = [
        f64::from(shown.left) - margin,
        f64::from(shown.right) + margin,
        f64::from(shown.bottom) - margin,
        f64::from(shown.top) + margin,
    ];
    if let Some(rect) = rect {
        area[0] = area[0].max(f64::from(rect.left));
        area[1] = area[1].min(f64::from(rect.right));
        area[2] = area[2].max(f64::from(rect.bottom));
        area[3] = area[3].min(f64::from(rect.top));
    }
    (area[0] < area[1] && area[2] < area[3]).then_some(area)
}

/// Whether some part of the box `[left, right, bottom, top]` lies inside
/// every one of `paths` at once, each under its own fill rule, exactly
/// (DK-82 F9). The same sweep as [`ClipPath::coverage`], over the edges of
/// all the paths together: the box is cut into horizontal bands at every
/// height where an edge of any path inside it starts, ends, leaves the box or
/// crosses an edge of any path, so within a band no two edges change order;
/// on each band's middle line every piece between two crossings is inside or
/// outside each path as a whole. Parts narrower than [`CLIP_SLIVER`] are
/// ignored, so regions that only touch along an edge do not overlap.
fn intersection_reaches(
    paths: &[&ClipPath],
    area: [f64; 4],
    checks: &mut u64,
    page_index: u32,
) -> Result<bool> {
    let [left, right, bottom, top] = area;
    let edges: u64 = paths.iter().map(|path| path.edges).sum::<u64>().max(1);
    charge_clip_checks(checks, edges, page_index)?;
    let mut heights = vec![bottom, top];
    let mut meeting: Vec<Segment> = Vec::new();
    for path in paths {
        for (a, b) in path.edges() {
            if let Some((start, end)) = clip_segment(a, b, area) {
                heights.push(a.1 + start * (b.1 - a.1));
                heights.push(a.1 + end * (b.1 - a.1));
                meeting.push((a, b));
            }
        }
    }
    let pairs = (meeting.len() as u64).saturating_mul(meeting.len() as u64) / 2;
    charge_clip_checks(checks, pairs, page_index)?;
    for (index, first) in meeting.iter().enumerate() {
        for second in &meeting[index + 1..] {
            if let Some(height) = crossing_height(*first, *second) {
                heights.push(height);
            }
        }
    }
    heights.retain(|height| height.is_finite() && *height >= bottom && *height <= top);
    heights.sort_by(f64::total_cmp);
    heights.dedup();
    let bands = heights.len().saturating_sub(1) as u64;
    charge_clip_checks(checks, bands.saturating_mul(edges), page_index)?;
    let mut winding = vec![0i64; paths.len()];
    let mut crossings = vec![0u64; paths.len()];
    let mut crossings_inside: Vec<(f64, usize, i64)> = Vec::new();
    for band in heights.windows(2) {
        if band[1] - band[0] <= CLIP_SLIVER {
            continue;
        }
        let y = 0.5 * (band[0] + band[1]);
        winding.fill(0);
        crossings.fill(0);
        crossings_inside.clear();
        for (index, path) in paths.iter().enumerate() {
            for (a, b) in path.edges() {
                let direction = if a.1 <= y && b.1 > y {
                    1
                } else if b.1 <= y && a.1 > y {
                    -1
                } else {
                    continue;
                };
                let x = a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1);
                if x <= left {
                    winding[index] += direction;
                    crossings[index] += 1;
                } else if x < right {
                    crossings_inside.push((x, index, direction));
                }
            }
        }
        crossings_inside.sort_by(|first, second| first.0.total_cmp(&second.0));
        // How many paths the current piece of the band is outside of.
        let mut outside = paths
            .iter()
            .enumerate()
            .filter(|(index, path)| !path.inside(winding[*index], crossings[*index]))
            .count();
        let mut start = left;
        for &(x, index, direction) in &crossings_inside {
            if outside == 0 && x - start > CLIP_SLIVER {
                return Ok(true);
            }
            let path = paths[index];
            let was_inside = path.inside(winding[index], crossings[index]);
            winding[index] += direction;
            crossings[index] += 1;
            match (was_inside, path.inside(winding[index], crossings[index])) {
                (true, false) => outside += 1,
                (false, true) => outside -= 1,
                _ => {}
            }
            start = x;
        }
        if outside == 0 && right - start > CLIP_SLIVER {
            return Ok(true);
        }
    }
    Ok(false)
}

/// One opaque area painted over earlier text.
struct Cover {
    seq: u64,
    /// The painted rectangle, cut to the clipping rectangles and the bounds
    /// of the clipping in force.
    rect: BoxPts,
    /// The other clipping shapes it was painted under.
    clip: Option<Arc<ClipNode>>,
}

/// Counts glyph-against-cover comparisons, failing the page past the limit.
fn charge_cover_checks(checks: &mut u64, amount: u64, page_index: u32) -> Result<()> {
    *checks = checks.saturating_add(amount);
    if *checks > MAX_COVER_CHECKS_PER_PAGE {
        return Err(PdfCoreError::ResourceLimit(format!(
            "page {page_index}: too many glyphs under opaque areas to check"
        )));
    }
    Ok(())
}

/// Whether `covers` together paint all of `inner`. Each cover's part of the
/// box is cut away and what is left must be empty, gaps of up to
/// [`COVER_SLIVER`] aside. A cover whose own clipping shapes do not hold all
/// of its part paints an unknown share of it and is not counted.
fn covered_together(
    covers: &[(BoxPts, &Cover)],
    inner: BoxPts,
    checks: &mut u64,
    clip_checks: &mut u64,
    page_index: u32,
) -> Result<bool> {
    let area = |part: &BoxPts| {
        (f64::from(part.right) - f64::from(part.left))
            * (f64::from(part.top) - f64::from(part.bottom))
    };
    // Parts too small to fill the box, even without any overlap, leave some
    // of it showing.
    if covers.iter().map(|(part, _)| area(part)).sum::<f64>() < 0.98 * area(&inner) {
        return Ok(false);
    }
    let sliver_x = COVER_SLIVER.min(0.01 * (f64::from(inner.right) - f64::from(inner.left)));
    let sliver_y = COVER_SLIVER.min(0.01 * (f64::from(inner.top) - f64::from(inner.bottom)));
    let mut showing = vec![inner];
    for (part, cover) in covers {
        charge_cover_checks(checks, showing.len() as u64, page_index)?;
        if !showing
            .iter()
            .any(|piece| rp::intersect_box(*piece, *part).is_some())
            || !chain_holds(&cover.clip, *part, clip_checks, page_index)?
        {
            continue;
        }
        let mut left = Vec::with_capacity(showing.len() + 3);
        for piece in showing {
            let Some(cut) = rp::intersect_box(piece, *part) else {
                left.push(piece);
                continue;
            };
            // Below, above, left and right of the cut.
            let around = [
                BoxPts {
                    top: cut.bottom,
                    ..piece
                },
                BoxPts {
                    bottom: cut.top,
                    ..piece
                },
                BoxPts {
                    right: cut.left,
                    bottom: cut.bottom,
                    top: cut.top,
                    ..piece
                },
                BoxPts {
                    left: cut.right,
                    bottom: cut.bottom,
                    top: cut.top,
                    ..piece
                },
            ];
            left.extend(around.into_iter().filter(|rest| {
                f64::from(rest.right) - f64::from(rest.left) > sliver_x
                    && f64::from(rest.top) - f64::from(rest.bottom) > sliver_y
            }));
        }
        if left.is_empty() {
            return Ok(true);
        }
        showing = left;
    }
    Ok(false)
}

struct Scanner<'a> {
    document: &'a Document,
    page_index: u32,
    page_bounds: BoxPts,
    optional_content: &'a OptionalContent,
    seq: u64,
    operations: usize,
    content_bytes: usize,
    glyphs: Vec<ScannedGlyph>,
    glyph_text: String,
    images: Vec<ScannedImage>,
    left_out_images: u64,
    covers: Vec<Cover>,
    clip_checks: u64,
    /// Points of exact clipping paths kept on the page.
    clip_points: usize,
    /// Bounds of everything drawn so far that is not white: paths, images,
    /// shadings and glyphs. White text over none of them is on the plain page.
    paints: Vec<BoxPts>,
    paint_checks: u64,
    /// Too much was drawn to judge white text: it stays visible.
    paints_unknown: bool,
    other_content: bool,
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

impl Scanner<'_> {
    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn walk(
        &mut self,
        resources: Option<&Dictionary>,
        operations: &[Operation],
        initial: ScanState,
        hidden: bool,
    ) -> Result<()> {
        let page_index = self.page_index;
        let document = self.document;
        let mut fonts = FontResolver::new(document, resources, page_index);
        let mut state = initial;
        let mut stack: Vec<ScanState> = Vec::new();
        let mut marked: Vec<bool> = Vec::new();
        let mut hidden_depth = 0usize;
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
            let hidden_now = hidden || hidden_depth > 0;
            match operation.operator.as_str() {
                "BT" => {
                    if text.is_some() {
                        return Err(rp::unsupported(page_index, "nested BT text object"));
                    }
                    text = Some(TextObject {
                        matrix: Matrix::IDENTITY,
                        line_matrix: Matrix::IDENTITY,
                        clip_bounds: None,
                        clip_mode_used: false,
                    });
                }
                "ET" => {
                    let completed = text
                        .take()
                        .ok_or_else(|| rp::unsupported(page_index, "ET without matching BT"))?;
                    if completed.clip_mode_used
                        && let Some(bounds) = completed.clip_bounds
                    {
                        // The glyph outlines are not read: their shape is
                        // not known.
                        state
                            .graphics
                            .clip
                            .intersect(Some(bounds), ClipRule::NonZero);
                        state.push_clip(ClipShape::Unknown);
                    }
                }
                "q" => {
                    if stack.len() >= MAX_GRAPHICS_STACK {
                        return Err(rp::unsupported(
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
                    fonts.get(name)?;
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
                    self.draw_xobject(resources, operation, &state, hidden_now)?;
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
                        "h" => outline.closed = true,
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
                    if visible {
                        let fill_shows = fills && !state.fill_white && state.fill_alpha > 0.0;
                        let stroke_shows = strokes && state.stroke_alpha > 0.0;
                        if fill_shows || stroke_shows {
                            self.other_content = true;
                        }
                        // Paint behind later white text: anything but a plain
                        // white fill (a pattern, a blend mode, a soft mask or
                        // a transfer function, here or on an enclosing Form
                        // XObject, can show).
                        let fill_paints = fills
                            && state.fill_alpha > 0.0
                            && (!state.fill_white
                                || state.fill_pattern
                                || state.effects_unmodelled());
                        if (fill_paints || stroke_shows)
                            && let Some(painted) = bounds.and_then(|bounds| {
                                rp::visible_graphics_bounds(
                                    bounds,
                                    state.graphics.clip,
                                    self.page_bounds,
                                )
                            })
                        {
                            self.add_paint(painted);
                        }
                        if fills
                            && state.paints_opaque()
                            && !state.fill_pattern
                            && let Some(rect) = outline.rectangle()
                        {
                            self.add_cover(rect, &state)?;
                        }
                    }
                    finish_path(&mut state, &mut path, &mut outline, &mut self.clip_points);
                }
                "n" => finish_path(&mut state, &mut path, &mut outline, &mut self.clip_points),
                "sh" => {
                    if !hidden_now
                        && let Some(painted) =
                            state.graphics.clip.conservative_bounds(self.page_bounds)
                    {
                        self.other_content = true;
                        self.add_paint(painted);
                    }
                }
                "gs" => self.apply_ext_gstate(resources, operation, &mut state)?,
                "g" | "rg" | "k" => {
                    let values = operation
                        .operands
                        .iter()
                        .map(|operand| rp::number(document, operand, page_index, "fill color"))
                        .collect::<Result<Vec<_>>>()?;
                    state.fill_pattern = false;
                    let (family, white) = match operation.operator.as_str() {
                        "g" => (ColorFamily::Gray, values.iter().all(|value| *value >= 1.0)),
                        "rg" => (ColorFamily::Rgb, values.iter().all(|value| *value >= 1.0)),
                        _ => (ColorFamily::Cmyk, values.iter().all(|value| *value <= 0.0)),
                    };
                    state.fill_family = family;
                    state.fill_white = white && !values.is_empty();
                }
                "cs" => {
                    let name = name_operand(operation, page_index)?;
                    state.fill_white = false;
                    state.fill_pattern = false;
                    state.fill_family = match name {
                        b"DeviceGray" | b"G" => ColorFamily::Gray,
                        b"DeviceRGB" | b"RGB" => ColorFamily::Rgb,
                        b"DeviceCMYK" | b"CMYK" => ColorFamily::Cmyk,
                        b"Pattern" => {
                            state.fill_pattern = true;
                            ColorFamily::Other
                        }
                        other => {
                            let pattern = rp::resource_entry(
                                document,
                                resources,
                                b"ColorSpace",
                                other,
                                page_index,
                            )
                            .ok()
                            .and_then(|object| rp::deref(document, object).ok())
                            .is_some_and(|object| match object {
                                Object::Name(name) => name == b"Pattern",
                                Object::Array(items) => {
                                    items.first().and_then(|item| item.as_name().ok())
                                        == Some(b"Pattern".as_slice())
                                }
                                _ => false,
                            });
                            state.fill_pattern = pattern;
                            ColorFamily::Other
                        }
                    };
                }
                "sc" | "scn" => {
                    if operation
                        .operands
                        .last()
                        .is_some_and(|operand| operand.as_name().is_ok())
                    {
                        state.fill_pattern = true;
                        state.fill_white = false;
                    } else {
                        let values = operation
                            .operands
                            .iter()
                            .map(|operand| rp::number(document, operand, page_index, "fill color"))
                            .collect::<Result<Vec<_>>>()?;
                        state.fill_white = !values.is_empty()
                            && match state.fill_family {
                                ColorFamily::Gray | ColorFamily::Rgb => {
                                    values.iter().all(|value| *value >= 1.0)
                                }
                                ColorFamily::Cmyk => values.iter().all(|value| *value <= 0.0),
                                ColorFamily::Other => false,
                            };
                    }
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
                    marked.push(false);
                }
                "BDC" => {
                    rp::require_operands(operation, 2, page_index)?;
                    let tag = rp::deref(document, &operation.operands[0])?
                        .as_name()
                        .map_err(|_| {
                            rp::unsupported(page_index, "marked-content tag is not a name")
                        })?;
                    let hides = tag == b"OC"
                        && !self.marked_content_visible(resources, &operation.operands[1]);
                    if hides {
                        hidden_depth += 1;
                    }
                    marked.push(hides);
                }
                "EMC" => {
                    if marked.pop() == Some(true) {
                        hidden_depth -= 1;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn marked_content_visible(&self, resources: Option<&Dictionary>, property: &Object) -> bool {
        let document = self.document;
        match property {
            Object::Name(name) => {
                match rp::resource_entry(document, resources, b"Properties", name, self.page_index)
                {
                    Ok(object) => self.optional_content.visible(document, object, 0),
                    Err(_) => false,
                }
            }
            other => self.optional_content.visible(document, other, 0),
        }
    }

    fn text_operation(
        &mut self,
        operation: &Operation,
        text: &mut TextObject,
        state: &mut ScanState,
        fonts: &mut FontResolver<'_>,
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
                    return Err(rp::unsupported(
                        page_index,
                        "TJ array exceeds safe analysis complexity limits",
                    ));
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
                            let writing_mode = fonts.get(font)?.writing_mode();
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
        fonts: &mut FontResolver<'_>,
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
        let mut codes: Vec<(CodeKey, rp::GlyphCell)> = Vec::new();
        let type3;
        {
            let metrics = fonts.get(&font_name)?;
            type3 = metrics.is_type3();
            metrics.for_each_code(bytes, page_index, |code| {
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
                        step_milli: 0.0,
                        step_x: spacing * style.horizontal_scale,
                        step_y: 0.0,
                        local_box: [0.0, 0.0, 0.0, 0.0],
                    }
                } else {
                    rp::glyph_cell(&code, style, page_index)?
                };
                codes.push((key, cell));
                Ok(())
            })?;
        }
        if self.glyphs.len() + codes.len() > MAX_GLYPHS_PER_PAGE {
            return Err(PdfCoreError::ResourceLimit(format!(
                "page {page_index}: more than {MAX_GLYPHS_PER_PAGE} glyphs"
            )));
        }
        let mode = style.rendering_mode;
        let fill_used = matches!(mode, 0 | 2 | 4 | 6);
        let stroke_used = matches!(mode, 1 | 2 | 5 | 6);
        let transparent =
            !((fill_used && state.fill_alpha > 0.0) || (stroke_used && state.stroke_alpha > 0.0));
        let degenerate_style = zero_size || style.horizontal_scale == 0.0;
        let invisible_style = hidden || mode == 3 || mode == 7 || transparent || degenerate_style;
        // Filled (not stroked) in plain white: hidden when nothing is painted
        // behind it, as the page itself is white (DK-82 N2). Any other colour
        // space, a pattern, or a blend mode, soft mask or transfer function
        // here or on any Form XObject it is drawn in, is not judged.
        let white_text = fill_used
            && !stroke_used
            && !type3
            && state.fill_white
            && !state.fill_pattern
            && !state.effects_unmodelled()
            && state.fill_family != ColorFamily::Other;
        let glyph_text = fonts.glyph_text(&font_name);
        for (key, cell) in codes {
            let transform = state.graphics.ctm.concat(text.matrix);
            let determinant = transform.a * transform.d - transform.b * transform.c;
            let mut bounds = rp::transform_glyph_box(transform, cell.local_box, page_index)?;
            if stroke_used {
                bounds = rp::inflate_stroked_text_bounds(bounds, &state.graphics, page_index)?;
            }
            let visibility = if invisible_style || determinant.abs() < 1e-12 {
                GlyphVisibility::Invisible
            } else if rp::intersect_box(bounds, self.page_bounds).is_none() {
                GlyphVisibility::OutsidePage
            } else if rp::visible_graphics_bounds(bounds, state.graphics.clip, self.page_bounds)
                .is_none()
                || self.clipped_by_chain(bounds, &state)?
            {
                GlyphVisibility::Clipped
            } else if white_text && !self.painted_behind(bounds) {
                GlyphVisibility::Invisible
            } else {
                GlyphVisibility::Visible
            };
            if visibility == GlyphVisibility::Visible
                && !white_text
                && let Some(painted) =
                    rp::visible_graphics_bounds(bounds, state.graphics.clip, self.page_bounds)
            {
                self.add_paint(painted);
            }
            let glyph_string = glyph_text.get(&key).map(String::as_str).filter(|text| {
                !text.is_empty() && !text.chars().any(|c| c == '\0' || c == '\u{FFFD}')
            });
            let text_range = match glyph_string {
                Some(value) => {
                    let start = self.glyph_text.len();
                    if start + value.len() > u32::MAX as usize || value.len() > u32::MAX as usize {
                        return Err(PdfCoreError::ResourceLimit(format!(
                            "page {page_index}: glyph text exceeds supported limits"
                        )));
                    }
                    self.glyph_text.push_str(value);
                    Some((start as u32, value.len() as u32))
                }
                None => None,
            };
            let origin = transform.point(0.0, 0.0);
            let size = style.size.abs();
            let baseline = transform.point(0.0, style.rise);
            let above = transform.point(0.0, style.rise + style.size);
            let along = transform.point(size, 0.0);
            let up = transform.point(0.0, size);
            let em = (along.0 - origin.0)
                .hypot(along.1 - origin.1)
                .max((up.0 - origin.0).hypot(up.1 - origin.1));
            let end = transform.point(cell.step_x, cell.step_y);
            let seq = self.next_seq();
            self.glyphs.push(ScannedGlyph {
                seq,
                bounds,
                visibility,
                text: text_range,
                origin,
                end,
                em: if em.is_finite() { em } else { 0.0 },
                baseline,
                up: (above.0 - baseline.0, above.1 - baseline.1),
            });
            if (4..=7).contains(&mode) {
                text.clip_mode_used = true;
                text.clip_bounds = Some(match text.clip_bounds {
                    Some(existing) => rp::union_box(existing, bounds),
                    None => bounds,
                });
            }
            text.matrix = text
                .matrix
                .concat(Matrix::translation(cell.step_x, cell.step_y));
        }
        Ok(())
    }

    /// Whether a glyph cannot show through the clipping in force: a shape in
    /// the chain is not known, or no part of the region where the clipping
    /// rectangle and every exact clipping shape overlap comes within their
    /// margin of the glyph's box on the page (DK-82 F9).
    fn clipped_by_chain(&mut self, bounds: BoxPts, state: &ScanState) -> Result<bool> {
        let Some(visible) = rp::intersect_box(bounds, self.page_bounds) else {
            return Ok(false);
        };
        Ok(!self.clip_reaches(visible, state.exact_clip, &state.clip_chain, true)?)
    }

    /// Whether a placed image box is wholly outside the region where the
    /// clipping rectangle and every exact clipping shape in force overlap. A
    /// shape that is not known is not judged: the image stays visible and
    /// counts toward recognition.
    fn image_clipped_away(&mut self, shown: BoxPts, state: &ScanState) -> Result<bool> {
        Ok(!self.clip_reaches(shown, state.exact_clip, &state.clip_chain, false)?)
    }

    /// Whether some part of the region inside the clipping rectangle `exact`
    /// and inside every exact clipping shape of `chain` at once comes within
    /// the shapes' margin of `shown`. A shape that is not known makes the
    /// answer `false` when `unknown_hides`, and is passed over otherwise.
    ///
    /// Each shape is first judged alone on the box: one that reaches no part
    /// of it ends the check, and one that holds all of it cannot narrow the
    /// overlap, so it is passed over. Only when two or more shapes each hold
    /// a part of the box is their overlap swept exactly
    /// ([`intersection_reaches`]).
    fn clip_reaches(
        &mut self,
        shown: BoxPts,
        exact: ExactClip,
        chain: &Option<Arc<ClipNode>>,
        unknown_hides: bool,
    ) -> Result<bool> {
        let mut paths: Vec<&ClipPath> = Vec::new();
        for shape in clip_shapes(chain) {
            charge_clip_checks(&mut self.clip_checks, 1, self.page_index)?;
            match shape {
                ClipShape::Unknown if unknown_hides => return Ok(false),
                ClipShape::Unknown => {}
                ClipShape::Path(path) => paths.push(path),
            }
        }
        if paths.is_empty() {
            // The clipping rectangle alone is judged through the graphics
            // state's clip, which holds it exactly.
            return Ok(true);
        }
        let rect = match exact {
            ExactClip::Empty => return Ok(false),
            ExactClip::Unbounded => None,
            ExactClip::Rect(rect) => Some(rect),
        };
        let margin = paths.iter().map(|path| path.margin).fold(0.0, f64::max);
        let Some(area) = clip_area(shown, margin, rect) else {
            return Ok(false);
        };
        let mut partial: Vec<&ClipPath> = Vec::new();
        for path in paths {
            if path.margin < margin {
                // A straight path keeps its own, smaller margin when judged
                // alone.
                let Some(own) = clip_area(shown, path.margin, rect) else {
                    return Ok(false);
                };
                if !path
                    .coverage(own, &mut self.clip_checks, self.page_index)?
                    .inside
                {
                    return Ok(false);
                }
            }
            let coverage = path.coverage(area, &mut self.clip_checks, self.page_index)?;
            if !coverage.inside {
                return Ok(false);
            }
            if coverage.outside {
                partial.push(path);
            }
        }
        if partial.len() < 2 {
            return Ok(true);
        }
        intersection_reaches(&partial, area, &mut self.clip_checks, self.page_index)
    }

    /// Records an area drawn in something other than plain white.
    fn add_paint(&mut self, painted: BoxPts) {
        if self.paints_unknown {
            return;
        }
        if self.paints.len() >= MAX_PAINTS_PER_PAGE {
            self.paints_unknown = true;
            self.paints = Vec::new();
            return;
        }
        self.paints.push(painted);
    }

    /// Whether anything not white was drawn under the middle of a glyph box
    /// (the box shrunk by a tenth on each side, as for covers). True when
    /// that cannot be told, so the glyph stays visible.
    fn painted_behind(&mut self, bounds: BoxPts) -> bool {
        if self.paints_unknown {
            return true;
        }
        let Some(visible) = rp::intersect_box(bounds, self.page_bounds) else {
            return true;
        };
        let dx = 0.1 * (visible.right - visible.left);
        let dy = 0.1 * (visible.top - visible.bottom);
        let inner = BoxPts {
            left: visible.left + dx,
            right: visible.right - dx,
            bottom: visible.bottom + dy,
            top: visible.top - dy,
        };
        self.paint_checks = self.paint_checks.saturating_add(self.paints.len() as u64);
        if self.paint_checks > MAX_PAINT_CHECKS_PER_PAGE {
            self.paints_unknown = true;
            self.paints = Vec::new();
            return true;
        }
        self.paints
            .iter()
            .any(|paint| paint.intersects(inner.left, inner.right, inner.bottom, inner.top))
    }

    /// Records an opaque rectangle painted under `state`'s clipping: cut to
    /// the clipping rectangles and to the bounds of all clipping, and kept
    /// with the other clipping shapes for [`Self::mark_covered`].
    fn add_cover(&mut self, rect: BoxPts, state: &ScanState) -> Result<()> {
        let Some(rect) = state.exact_clip.cover(rect).and_then(|rect| {
            rp::visible_graphics_bounds(rect, state.graphics.clip, self.page_bounds)
        }) else {
            return Ok(());
        };
        if self.covers.len() >= MAX_COVERS_PER_PAGE {
            return Err(PdfCoreError::ResourceLimit(format!(
                "page {}: more than {MAX_COVERS_PER_PAGE} opaque areas",
                self.page_index
            )));
        }
        let seq = self.next_seq();
        self.covers.push(Cover {
            seq,
            rect,
            clip: state.clip_chain.clone(),
        });
        Ok(())
    }

    fn draw_xobject(
        &mut self,
        resources: Option<&Dictionary>,
        operation: &Operation,
        state: &ScanState,
        hidden: bool,
    ) -> Result<()> {
        let page_index = self.page_index;
        let document = self.document;
        rp::require_operands(operation, 1, page_index)?;
        let name = name_operand(operation, page_index)?;
        // A missing XObject paints nothing.
        let Ok(object) = rp::resource_entry(document, resources, b"XObject", name, page_index)
        else {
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
        let hidden = hidden
            || stream
                .dict
                .get(b"OC")
                .is_ok_and(|oc| !self.optional_content.visible(document, oc, 0));
        match subtype {
            Some(b"Image") => {
                let data = match id {
                    Some(id) => ImageData::Indirect(id),
                    None => ImageData::Owned(Box::new(stream.clone())),
                };
                self.draw_image(ImageKind::XObject, data, stream, state, hidden)
            }
            Some(b"Form") => self.draw_form(resources, stream, id, name, state, hidden),
            _ => Ok(()),
        }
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
        let shown = match shown {
            Some(shown) if !self.image_clipped_away(shown, &state)? => shown,
            _ => {
                self.left_out_images += 1;
                return Ok(());
            }
        };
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
        self.add_paint(shown);
        if state.paints_opaque()
            && !image_has_transparency(self.document, &stream.dict)
            && let Some(rect) = exact_box(matrix, [0.0, 0.0, 1.0, 1.0])
        {
            self.add_cover(rect, state)?;
        }
        Ok(())
    }

    fn draw_form(
        &mut self,
        resources: Option<&Dictionary>,
        stream: &Stream,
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
            return Err(rp::unsupported(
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
        let merged = rp::merge_resources(document, resources, local_resources, page_index)?;
        let bytes =
            rp::strict_stream_content(stream, page_index, &label, rp::MAX_DECODED_CONTENT_BYTES)?;
        self.content_bytes = self.content_bytes.saturating_add(bytes.len());
        if self.content_bytes > MAX_CONTENT_BYTES_PER_PAGE {
            return Err(PdfCoreError::ResourceLimit(format!(
                "page {page_index}: decoded content exceeds {MAX_CONTENT_BYTES_PER_PAGE} bytes"
            )));
        }
        let content =
            rp::decode_content_strict(&bytes, page_index, &format!("{label} content stream"))?;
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
                form_state.push_clip(ClipShape::Path(ClipPath::new(
                    ClipRule::NonZero,
                    vec![corners],
                    CLIP_EDGE_MARGIN,
                )));
            }
        }
        if stream.dict.has(b"Group") && !state.paints_opaque() {
            form_state.group_not_opaque = true;
        }
        // The form's content is composited with the blend mode, soft mask
        // and transfer function in force here, whatever it sets inside.
        if state.effects_unmodelled() {
            form_state.effects_inherited = true;
        }
        // The form runs in a fresh text state; the text object, if any, is
        // the invoker's.
        let form_id = id.unwrap_or((0, 0));
        self.form_stack.push(form_id);
        let result = self.walk(Some(&merged), &content.operations, form_state, hidden);
        self.form_stack.pop();
        result
    }

    fn apply_ext_gstate(
        &mut self,
        resources: Option<&Dictionary>,
        operation: &Operation,
        state: &mut ScanState,
    ) -> Result<()> {
        let page_index = self.page_index;
        let document = self.document;
        rp::require_operands(operation, 1, page_index)?;
        let name = name_operand(operation, page_index)?;
        let Ok(object) = rp::resource_entry(document, resources, b"ExtGState", name, page_index)
        else {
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
            state.blend_normal = matches!(first, Some(b"Normal" | b"Compatible"));
        }
        if dict.has(b"Font") {
            return Err(rp::unsupported(
                page_index,
                "ExtGState /Font is not supported for page text",
            ));
        }
        Ok(())
    }

    /// Annotations with an appearance are visible page content.
    fn inspect_annotations(&mut self, page_id: ObjectId) -> Result<()> {
        if self.other_content {
            return Ok(());
        }
        let document = self.document;
        let Ok(page) = document.get_dictionary(page_id) else {
            return Ok(());
        };
        let Some(annotations) = page
            .get(b"Annots")
            .ok()
            .and_then(|object| document.dereference(object).ok())
            .and_then(|(_, object)| object.as_array().ok())
        else {
            return Ok(());
        };
        for annotation in annotations.iter().take(MAX_ANNOTATIONS_PER_PAGE) {
            let Some(dict) = document
                .dereference(annotation)
                .ok()
                .and_then(|(_, object)| object.as_dict().ok())
            else {
                continue;
            };
            let subtype = dict
                .get(b"Subtype")
                .ok()
                .and_then(|object| document.dereference(object).ok())
                .and_then(|(_, object)| object.as_name().ok());
            if matches!(subtype, Some(b"Link" | b"Popup")) {
                continue;
            }
            let flags = dict
                .get(b"F")
                .ok()
                .and_then(|object| document.dereference(object).ok())
                .and_then(|(_, object)| object.as_i64().ok())
                .unwrap_or(0);
            if flags & (2 | 32) != 0 {
                continue;
            }
            if dict
                .get(b"OC")
                .is_ok_and(|oc| !self.optional_content.visible(document, oc, 0))
            {
                continue;
            }
            let has_appearance = dict
                .get(b"AP")
                .ok()
                .and_then(|object| document.dereference(object).ok())
                .and_then(|(_, object)| object.as_dict().ok())
                .is_some_and(|appearance| appearance.has(b"N"));
            if has_appearance {
                self.other_content = true;
                return Ok(());
            }
        }
        Ok(())
    }

    /// Marks visible glyphs that later opaque content paints over. The glyph
    /// box (font ascent to descent) is shrunk by a tenth of its size on each
    /// side, since ink rarely reaches the box edges; that inner box must lie
    /// inside one painted rectangle and every exact clipping shape it was
    /// painted under, or inside several of them together
    /// ([`covered_together`], DK-82 L1).
    fn mark_covered(&mut self) -> Result<()> {
        if self.covers.is_empty() {
            return Ok(());
        }
        let page_index = self.page_index;
        let mut checks = 0u64;
        for glyph in &mut self.glyphs {
            if glyph.visibility != GlyphVisibility::Visible {
                continue;
            }
            let Some(visible) = rp::intersect_box(glyph.bounds, self.page_bounds) else {
                continue;
            };
            let dx = 0.1 * (visible.right - visible.left);
            let dy = 0.1 * (visible.top - visible.bottom);
            let inner = BoxPts {
                left: visible.left + dx,
                right: visible.right - dx,
                bottom: visible.bottom + dy,
                top: visible.top - dy,
            };
            let mut partly: Vec<(BoxPts, &Cover)> = Vec::new();
            for cover in self.covers.iter().rev() {
                if cover.seq < glyph.seq {
                    break;
                }
                let rect = cover.rect;
                charge_cover_checks(&mut checks, 1, page_index)?;
                if rect.left <= inner.left
                    && rect.right >= inner.right
                    && rect.bottom <= inner.bottom
                    && rect.top >= inner.top
                    && chain_holds(&cover.clip, inner, &mut self.clip_checks, page_index)?
                {
                    glyph.visibility = GlyphVisibility::Covered;
                    break;
                }
                if let Some(part) = rp::intersect_box(rect, inner) {
                    partly.push((part, cover));
                }
            }
            if glyph.visibility == GlyphVisibility::Visible
                && partly.len() > 1
                && covered_together(
                    &partly,
                    inner,
                    &mut checks,
                    &mut self.clip_checks,
                    page_index,
                )?
            {
                glyph.visibility = GlyphVisibility::Covered;
            }
        }
        Ok(())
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
/// path keeps its bounds and also its exact shape, curves flattened. A path
/// whose shape cannot be kept (more than [`MAX_PATH_POINTS`] points, or past
/// the page's [`MAX_CLIP_POINTS_PER_PAGE`]) is a shape that is not known,
/// under which text is counted as clipped. No clip ever widens to bounds
/// alone.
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
                if path.bounds.is_some() {
                    // A failed attempt costs its whole allowance, so the work
                    // of flattening stays within the page's limit.
                    let limit = MAX_CLIP_POINTS_PER_PAGE
                        .saturating_sub(*clip_points)
                        .min(MAX_PATH_POINTS);
                    let flattened = outline.flattened(limit);
                    let used = flattened.as_ref().map_or(limit, |subpaths| {
                        subpaths.iter().map(Vec::len).sum::<usize>()
                    });
                    *clip_points = clip_points.saturating_add(used);
                    let shape = match flattened {
                        Some(subpaths) => {
                            let margin = if outline.curved {
                                CLIP_EDGE_MARGIN + FLATTEN_TOLERANCE
                            } else {
                                CLIP_EDGE_MARGIN
                            };
                            ClipShape::Path(ClipPath::new(rule, subpaths, margin))
                        }
                        None => ClipShape::Unknown,
                    };
                    state.push_clip(shape);
                }
            }
        }
    }
    *path = PathGeometry::default();
    *outline = PathOutline::default();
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
    let image_mask = matches!(get(b"ImageMask", b"IM"), Some(Object::Boolean(true)));
    let soft_mask =
        get(b"SMask", b"SMask").is_some_and(|object| object.as_name().ok() != Some(b"None"));
    let mask = get(b"Mask", b"Mask").is_some();
    let in_data = get(b"SMaskInData", b"SMaskInData")
        .and_then(|object| object.as_i64().ok())
        .is_some_and(|value| value != 0);
    image_mask || soft_mask || mask || in_data
}
