//! Zone 1 PDF redaction over decoded lopdf content streams.
//!
//! The analyzer deliberately supports a bounded PDF text/font envelope. Any
//! construct whose geometry cannot be proved returns [`PdfCoreError::Unsupported`].

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::error::{PdfCoreError, Result};
use crate::fonts::StandardFont;
use crate::inline_image::PictureEnds;
use crate::page_text::{Appearance, LoadedPdf, appearance_of, appearance_place};
use crate::pdf_load::load_document;
use crate::prune::{Leftovers, ascii_hex, ascii85};
use crate::redact_bars::{Shape, black_shapes, hides_any};
use crate::redact_cff::CffFont;
use crate::redact_copies::{self, Matcher, RemovedText};
use crate::redact_document::{self, DocumentData};
use crate::redact_fonts::{self, Extent};
use crate::redact_glyph_names::{encoding_glyph_name, listed_character};
use crate::redact_outline::Work;
use crate::redact_places::{self, PageChange, WrittenLetters};
use crate::redact_select::{self, Areas, Drawing, RemovedObject, RemovedPicture};
use crate::redact_shapes::{area_of, around, box_of};
use crate::redact_types::{
    BoxPts, MAX_REDACTION_WARNINGS, PageRotation, RedactArea, RedactOutput, RedactionObjectKind,
    RedactionWarning, RedactionWarningCode, derotate_box, exceeds_requested, resolve_rect,
};
use crate::{redact_audit, redact_ir, redact_rebuild, redact_write};

const BBOX_MARGIN_PT: f64 = 1.0;
pub(crate) const MAX_DECODED_CONTENT_BYTES: usize = 128 * 1024 * 1024;
const MAX_CONTENT_OPERATIONS: usize = 250_000;
const MAX_CONTENT_TOKENS: usize = 1_000_000;
pub(crate) const MAX_TEXT_BYTES_PER_OBJECT: usize = 32 * 1024 * 1024;
pub(crate) const MAX_TEXT_SHOWS_PER_OBJECT: usize = 250_000;
pub(crate) const MAX_TJ_ITEMS: usize = 500_000;
const MAX_REDACTION_AREAS: usize = 10_000;
const MAX_REMOVED_OBJECTS_PER_PAGE: usize = 10_000;
const MAX_REMOVED_OBJECTS_TOTAL: usize = 20_000;
const MAX_DEFLATE_BLOCKS: usize = 100_000;
/// Most code-to-text entries read from one font for the hidden-copy re-check.
pub(crate) const MAX_GLYPH_TEXT_ENTRIES: usize = 70_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Matrix {
    pub(crate) a: f64,
    pub(crate) b: f64,
    pub(crate) c: f64,
    pub(crate) d: f64,
    pub(crate) e: f64,
    pub(crate) f: f64,
}

impl Matrix {
    pub(crate) const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub(crate) const fn translation(x: f64, y: f64) -> Self {
        Self {
            e: x,
            f: y,
            ..Self::IDENTITY
        }
    }

    pub(crate) fn concat(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    pub(crate) fn point(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    pub(crate) fn is_finite(self) -> bool {
        [self.a, self.b, self.c, self.d, self.e, self.f]
            .iter()
            .all(|value| value.is_finite())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct TextStyle {
    pub(crate) font: Option<Vec<u8>>,
    pub(crate) size: f64,
    pub(crate) char_spacing: f64,
    pub(crate) word_spacing: f64,
    pub(crate) horizontal_scale: f64,
    pub(crate) leading: f64,
    pub(crate) rendering_mode: i64,
    pub(crate) rise: f64,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font: None,
            size: 0.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            horizontal_scale: 1.0,
            leading: 0.0,
            rendering_mode: 0,
            rise: 0.0,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct GraphicsState {
    pub(crate) ctm: Matrix,
    pub(crate) text: TextStyle,
    pub(crate) line_width: f64,
    pub(crate) miter_limit: f64,
    pub(crate) clip: ActiveClip,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            ctm: Matrix::IDENTITY,
            text: TextStyle::default(),
            line_width: 1.0,
            miter_limit: 10.0,
            clip: ActiveClip::Unbounded,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipRule {
    NonZero,
    EvenOdd,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ActiveClip {
    Unbounded,
    Empty { last_rule: ClipRule },
    ConservativeBounds { bounds: BoxPts, last_rule: ClipRule },
}

impl ActiveClip {
    pub(crate) fn intersect(&mut self, path_bounds: Option<BoxPts>, rule: ClipRule) {
        *self = match (*self, path_bounds) {
            (_, None) => Self::Empty { last_rule: rule },
            (Self::Unbounded, Some(bounds)) => Self::ConservativeBounds {
                bounds,
                last_rule: rule,
            },
            (Self::Empty { last_rule }, Some(_)) => {
                let _winding_history = (last_rule, rule);
                Self::Empty { last_rule: rule }
            }
            (
                Self::ConservativeBounds {
                    bounds: active,
                    last_rule,
                },
                Some(path),
            ) => {
                let _winding_history = (last_rule, rule);
                let bounds = BoxPts {
                    left: active.left.max(path.left),
                    right: active.right.min(path.right),
                    bottom: active.bottom.max(path.bottom),
                    top: active.top.min(path.top),
                };
                if bounds.is_finite_and_nonempty() {
                    Self::ConservativeBounds {
                        bounds,
                        last_rule: rule,
                    }
                } else {
                    Self::Empty { last_rule: rule }
                }
            }
        };
    }

    pub(crate) fn conservative_bounds(self, page_bounds: BoxPts) -> Option<BoxPts> {
        match self {
            Self::Unbounded => Some(page_bounds),
            Self::Empty { .. } => None,
            Self::ConservativeBounds { bounds, .. } => intersect_box(bounds, page_bounds),
        }
    }
}

#[derive(Debug)]
struct AnnotationRemoval {
    removed: Vec<(BoxPts, RedactionObjectKind)>,
    object_ids: BTreeSet<ObjectId>,
    /// `/Contents` of removed annotations and values of removed fields.
    text: RemovedText,
    /// How they were drawn over the page.
    drawings: Vec<Drawing>,
}

#[derive(Debug, Clone)]
pub(crate) enum FontWidths {
    Simple {
        widths: Box<[Option<f64>; 256]>,
        missing: Option<f64>,
        standard: Option<(StandardFont, StandardCodeEncoding)>,
        valid_codes: Option<Box<[bool; 256]>>,
    },
    Cid {
        widths: BTreeMap<u16, f64>,
        default_width: f64,
        vertical_widths: BTreeMap<u16, VerticalMetric>,
        default_vertical: VerticalMetric,
        encoding: CidCodeMap,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WritingMode {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct VerticalMetric {
    /// `w1y`: the vertical advance, negative because vertical text runs downward.
    displacement_y: f64,
    /// `v_x`: the horizontal component of the position vector. Defaults to half the
    /// glyph's width, which centres the glyph on the vertical baseline.
    position_x: Option<f64>,
    // `v_y` is parsed but not carried: for the standard vertical origin it places the
    // em box exactly where the advance already puts it, so the displacement-derived
    // cell below is equivalent. Deriving the cell from `v_y` and the font's ascent
    // instead would inflate it past the advance and start swallowing the neighbouring
    // glyph in a vertical run.
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DecodedCode {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) width: f64,
    pub(crate) is_space: bool,
    vertical: Option<VerticalMetric>,
    glyph_box: [f64; 4],
    /// `glyph_box` is the box of this letter's own outline, not one that all
    /// letters of the font share.
    own_outline: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CodeKey {
    pub(crate) len: u8,
    pub(crate) value: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CodeSpace {
    pub(crate) len: u8,
    pub(crate) start: u32,
    pub(crate) end: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct EmbeddedCMap {
    pub(crate) codespaces: Vec<CodeSpace>,
    pub(crate) cid_map: BTreeMap<CodeKey, u16>,
    pub(crate) unicode_map: BTreeMap<CodeKey, Vec<u16>>,
    writing_mode: WritingMode,
}

#[derive(Debug, Clone)]
pub(crate) enum CidCodeMap {
    IdentityH,
    IdentityV,
    Embedded(EmbeddedCMap),
}

/// No ASCII character of Helvetica, Times or Courier, in any style, reaches
/// higher, in thousandths of the text size. Viewers have these fonts or ones made
/// like them.
const STANDARD_ASCII_TOP: f64 = 800.0;
/// Where a blank counts as being: as high as the part of a line in which every
/// letter has ink.
const BLANK_TOP: f64 = 450.0;

#[derive(Debug, Clone, Copy)]
pub(crate) enum StandardCodeEncoding {
    Builtin,
    WinAnsi,
}

#[derive(Debug, Clone)]
pub(crate) struct FontMetrics {
    pub(crate) widths: FontWidths,
    ascent: f64,
    descent: f64,
    glyph_boxes: Option<Box<[Option<[f64; 4]>; 256]>>,
    /// How high each letter of a simple font reaches, where that is known.
    letter_tops: redact_fonts::LetterTops,
    cid_glyph_boxes: BTreeMap<u16, [f64; 4]>,
    /// It is a standard font for Latin text, and the file says no more about it.
    is_standard: bool,
}

impl FontMetrics {
    /// A Type 3 font: its glyph procedures may set their own colours, so the
    /// fill colour does not say how a glyph looks. Only Type 3 fonts list
    /// their valid codes.
    pub(crate) fn is_type3(&self) -> bool {
        matches!(
            self.widths,
            FontWidths::Simple {
                valid_codes: Some(_),
                ..
            }
        )
    }

    /// The height of its letters above the baseline, in thousandths of the text
    /// size: that of the highest letter in a Type 3 font.
    pub(crate) fn ascent(&self) -> f64 {
        self.ascent
    }

    pub(crate) fn writing_mode(&self) -> WritingMode {
        match &self.widths {
            FontWidths::Simple { .. } => WritingMode::Horizontal,
            FontWidths::Cid { encoding, .. } => match encoding {
                CidCodeMap::IdentityH => WritingMode::Horizontal,
                CidCodeMap::IdentityV => WritingMode::Vertical,
                CidCodeMap::Embedded(cmap) => cmap.writing_mode,
            },
        }
    }

    pub(crate) fn for_each_code(
        &self,
        bytes: &[u8],
        page_index: u32,
        mut visit: impl FnMut(DecodedCode) -> Result<()>,
    ) -> Result<()> {
        match &self.widths {
            FontWidths::Simple {
                widths,
                missing,
                standard,
                valid_codes,
            } => {
                for (start, code) in bytes.iter().enumerate() {
                    if valid_codes
                        .as_ref()
                        .is_some_and(|valid| !valid[usize::from(*code)])
                    {
                        return Err(unsupported(
                            page_index,
                            format!(
                                "Type3 character code {code} has no validated Encoding/CharProc"
                            ),
                        ));
                    }
                    let width = widths[usize::from(*code)]
                        .or(*missing)
                        .or_else(|| {
                            standard.map(|(font, encoding)| {
                                f64::from(match encoding {
                                    StandardCodeEncoding::Builtin => {
                                        font.width_for_builtin_code_milli(*code)
                                    }
                                    StandardCodeEncoding::WinAnsi => {
                                        font.width_for_code_milli(*code)
                                    }
                                })
                            })
                        })
                        .ok_or_else(|| {
                            unsupported(
                                page_index,
                                format!("font has no width for character code {code}"),
                            )
                        })?;
                    if width < 0.0 {
                        return Err(unsupported(
                            page_index,
                            format!("font has a negative width for character code {code}"),
                        ));
                    }
                    let known_box = self
                        .glyph_boxes
                        .as_ref()
                        .and_then(|boxes| boxes[usize::from(*code)]);
                    let top = match self.letter_tops.get(code) {
                        Some(top) => top.unwrap_or(BLANK_TOP),
                        None if self.is_standard && code.is_ascii_graphic() => STANDARD_ASCII_TOP,
                        None if self.is_standard && *code == b' ' => BLANK_TOP,
                        None => self.ascent,
                    };
                    let glyph_box = known_box.unwrap_or([
                        0.0,
                        self.descent,
                        width,
                        top.max(self.descent + 1.0),
                    ]);
                    visit(DecodedCode {
                        start,
                        end: start + 1,
                        width,
                        is_space: *code == b' ',
                        vertical: None,
                        glyph_box,
                        // A Type 3 letter without a box of its own has that of
                        // the whole font.
                        own_outline: known_box
                            .is_some_and(|own| own[1] > self.descent || own[3] < self.ascent),
                    })?;
                }
                Ok(())
            }
            FontWidths::Cid {
                widths,
                default_width,
                vertical_widths,
                default_vertical,
                encoding,
            } => {
                let mut offset = 0usize;
                while offset < bytes.len() {
                    let (consumed, cid, is_space) = match encoding {
                        CidCodeMap::IdentityH | CidCodeMap::IdentityV => {
                            let pair = bytes.get(offset..offset + 2).ok_or_else(|| {
                                unsupported(
                                    page_index,
                                    "Identity-H text string contains an incomplete two-byte CID",
                                )
                            })?;
                            (2, u16::from_be_bytes([pair[0], pair[1]]), false)
                        }
                        CidCodeMap::Embedded(cmap) => {
                            let (consumed, key) = cmap.decode_next(bytes, offset, page_index)?;
                            let cid = cmap.cid_map.get(&key).copied().ok_or_else(|| {
                                unsupported(
                                    page_index,
                                    format!(
                                        "embedded CMap has no CID mapping for {}-byte code {:X}",
                                        key.len, key.value
                                    ),
                                )
                            })?;
                            cmap.unicode_map.get(&key).ok_or_else(|| {
                                unsupported(
                                    page_index,
                                    format!(
                                        "ToUnicode has no mapping for {}-byte code {:X}",
                                        key.len, key.value
                                    ),
                                )
                            })?;
                            // PDF word spacing is keyed to a one-byte source
                            // character code 0x20. ToUnicode affects extraction,
                            // not text positioning.
                            (consumed, cid, key.len == 1 && key.value == 0x20)
                        }
                    };
                    let width = widths.get(&cid).copied().unwrap_or(*default_width);
                    if width < 0.0 {
                        return Err(unsupported(
                            page_index,
                            format!("font has a negative width for CID {cid}"),
                        ));
                    }
                    let vertical = (self.writing_mode() == WritingMode::Vertical).then(|| {
                        let mut metric = vertical_widths
                            .get(&cid)
                            .copied()
                            .unwrap_or(*default_vertical);
                        if metric.position_x.is_none() {
                            metric.position_x = Some(width / 2.0);
                        }
                        metric
                    });
                    let known_box = self.cid_glyph_boxes.get(&cid).copied();
                    visit(DecodedCode {
                        start: offset,
                        end: offset + consumed,
                        width,
                        is_space,
                        vertical,
                        glyph_box: known_box.unwrap_or([0.0, self.descent, width, self.ascent]),
                        own_outline: known_box.is_some(),
                    })?;
                    offset += consumed;
                }
                Ok(())
            }
        }
    }
}

impl EmbeddedCMap {
    fn decode_next(
        &self,
        bytes: &[u8],
        offset: usize,
        page_index: u32,
    ) -> Result<(usize, CodeKey)> {
        let mut matches = Vec::new();
        for length in 1..=4usize {
            let Some(code_bytes) = bytes.get(offset..offset + length) else {
                continue;
            };
            let value = code_value(code_bytes);
            if self.codespaces.iter().any(|space| {
                usize::from(space.len) == length && value >= space.start && value <= space.end
            }) {
                matches.push(CodeKey {
                    len: length as u8,
                    value,
                });
            }
        }
        if matches.len() != 1 {
            return Err(unsupported(
                page_index,
                if matches.is_empty() {
                    "text bytes do not match any embedded CMap codespace"
                } else {
                    "text bytes ambiguously match multiple embedded CMap codespaces"
                },
            ));
        }
        let key = matches[0];
        Ok((usize::from(key.len), key))
    }
}

pub(crate) fn code_value(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0u32, |value, byte| (value << 8) | u32::from(*byte))
}

#[derive(Debug, Clone)]
struct PagePlan {
    page_id: ObjectId,
    page_index: u32,
    width: f32,
    height: f32,
    boxes: Vec<BoxPts>,
}

#[derive(Debug, Default)]
pub(crate) struct PathGeometry {
    pub(crate) bounds: Option<BoxPts>,
    pub(crate) pending_clip: Option<ClipRule>,
    has_current_point: bool,
    has_subpath_start: bool,
    pub(crate) stroke_scale_x: f64,
    pub(crate) stroke_scale_y: f64,
}

/// Applies fail-closed Zone-1 redaction to service-compatible areas.
///
/// Text in the areas is removed letter by letter, and pictures, paths, shadings
/// and annotations that meet them in full. Backgrounds and borders around an
/// area stay, and so do plain black boxes and boxes with text on them. The page
/// is then written again from what is left, so nothing in it stands for what is
/// gone. Black covers the requested boxes; removed text gets one bar for each
/// run on a line, which also stands for a box drawn closely around it. A removed
/// picture leaves its place free, or grey where text stays on it. Text on such
/// a page that no reader can see is removed too, also when something opaque that
/// meets an area hid it.
///
/// Hidden document data that can carry a copy of the redacted text is removed
/// from the whole file: the Info dictionary, XMP metadata, embedded and
/// associated files, file-attachment annotations, bookmarks, named
/// destinations, page labels, page thumbnails, `/PieceInfo`, the structure tree
/// (accessibility tags), scripts, XFA form data, page templates and pages
/// outside the page tree; each kind present adds one `document` warning on page
/// 0. Portfolios are refused.
///
/// The file is then built anew from its pages: resources and objects that no
/// page uses, catalog and page entries that are not known, and the file
/// identifier are left out, and objects are numbered in page order. Links, form
/// fields and notes that stay and resemble the removed text add a warning, and
/// layers that do get another name.
///
/// Saved bytes are reloaded and read again before this function returns: none
/// of the removed data may remain, and no redacted text of four or more
/// characters may appear in any string or stream outside the page content. A
/// second reader also compares them with the source, knowing the areas only
/// (`redact_audit`): it refuses letters that should be gone, letters that are
/// missing, content and black shapes that stand for nothing, and fonts that
/// list letters which nothing draws.
pub fn redact_pure(pdf: &[u8], areas: &[RedactArea]) -> Result<RedactOutput> {
    redact_pure_inner(pdf, areas, &TestHooks::default())
}

/// Mistakes that tests make on purpose. The checks of the output come after
/// them and must refuse it.
#[derive(Default)]
pub(crate) struct TestHooks<'a> {
    /// One kind of document data that is not removed.
    pub(crate) skip: Option<DocumentData>,
    /// A change of the output.
    pub(crate) change: Option<&'a dyn Fn(Vec<u8>) -> Vec<u8>>,
}

/// [`redact_pure`] with the mistakes of `hooks`.
pub(crate) fn redact_pure_inner(
    pdf: &[u8],
    areas: &[RedactArea],
    hooks: &TestHooks<'_>,
) -> Result<RedactOutput> {
    if areas.is_empty() {
        return Err(PdfCoreError::InvalidInput(
            "redaction request contains no areas".to_string(),
        ));
    }

    let mut document = load_document(pdf)?;
    crate::meta::guard_object_count(&document)?;
    crate::meta::ensure_not_encrypted(pdf, &document, true)?;

    let page_count = u32::try_from(document.get_pages().len()).map_err(|_| {
        PdfCoreError::Unsupported(
            "PDF has more pages than the redaction API can address".to_string(),
        )
    })?;
    if page_count == 0 {
        return Err(PdfCoreError::InvalidInput("PDF has zero pages".to_string()));
    }
    redact_document::refuse_portfolio(&document)?;

    let plans = build_page_plans(&document, areas)?;
    // The letters of each font are counted before anything is removed.
    redact_fonts::name_fonts(&mut document)?;
    let drawn_before = redact_fonts::census(&document, Extent::WholeFile)?;
    let removed_document_data = redact_document::remove_document_data(&mut document, hooks.skip)?;
    redact_document::verify_document_data_removed(&document)?;

    let mut warnings = Vec::new();
    let mut removed_text = RemovedText::default();
    let mut removed_total = 0usize;
    let mut removed_ids = BTreeSet::new();
    let mut pictures = Vec::new();
    let mut removed_annotation_ids = BTreeSet::new();
    let mut written = Vec::new();
    let mut letters = WrittenLetters::default();
    let mut masks = redact_write::Masks::default();
    for plan in &plans {
        let annotation_removal = remove_annotations(&mut document, plan)?;
        removed_annotation_ids.extend(&annotation_removal.object_ids);
        removed_text.add(annotation_removal.text)?;
        let mut content = redact_ir::read_page(&document, plan.page_id, plan.page_index)?;
        let result = redact_select::remove_areas(
            &document,
            plan.page_index,
            &mut content,
            &annotation_removal.drawings,
            &Areas::new(&plan.boxes, redact_select::PLACE_TOLERANCE),
        )?;
        redact_write::order_leftward_pieces(&document, &mut content);
        removed_text.add(result.text)?;
        removed_ids.extend(result.ids);
        pictures.extend(result.pictures);

        let mut removed: Vec<RemovedObject> = annotation_removal
            .removed
            .into_iter()
            .map(|(bounds, kind)| RemovedObject {
                bounds,
                kind,
                hidden_part: false,
            })
            .collect();
        removed.extend(result.objects);
        if removed.len() > MAX_REMOVED_OBJECTS_PER_PAGE {
            return Err(unsupported(
                plan.page_index,
                "redaction intersects too many objects for safe rewriting",
            ));
        }
        removed_total = removed_total.checked_add(removed.len()).ok_or_else(|| {
            PdfCoreError::Unsupported("redaction removal count overflowed".to_string())
        })?;
        if removed_total > MAX_REMOVED_OBJECTS_TOTAL {
            return Err(PdfCoreError::Unsupported(
                "redaction intersects too many objects for safe rewriting".to_string(),
            ));
        }
        warnings.extend(
            result
                .letters
                .iter()
                .filter(|bounds| exceeds_requested(bounds, &plan.boxes, plan.width, plan.height))
                .take(MAX_REDACTION_WARNINGS)
                .map(|_| RedactionWarning {
                    code: RedactionWarningCode::OverRedaction,
                    page: plan.page_index,
                    kind: RedactionObjectKind::Text,
                    message: format!(
                        "page {}: redaction removed text beyond the requested area",
                        plan.page_index
                    ),
                }),
        );
        for object in &removed {
            let (bounds, kind) = (&object.bounds, &object.kind);
            if object.hidden_part || exceeds_requested(bounds, &plan.boxes, plan.width, plan.height)
            {
                warnings.push(RedactionWarning {
                    code: RedactionWarningCode::OverRedaction,
                    page: plan.page_index,
                    kind: *kind,
                    message: format!(
                        "page {}: redaction removed a whole {} spanning ({:.1}, {:.1})-({:.1}, {:.1}) pt, beyond the requested area",
                        plan.page_index,
                        kind.message_label(),
                        bounds.left,
                        bounds.bottom,
                        bounds.right,
                        bounds.top,
                    ),
                });
            }
        }

        let black = black_shapes(
            &plan.boxes,
            &result.needed,
            removed.len(),
            &result.bars,
            plan.page_index,
        )?;
        if result.marks {
            warnings.push(RedactionWarning {
                code: RedactionWarningCode::OverRedaction,
                page: plan.page_index,
                kind: RedactionObjectKind::Text,
                message: format!(
                    "page {}: redaction removed the marks for emphasis beside the text",
                    plan.page_index
                ),
            });
        }
        if result.hidden_text {
            warnings.push(RedactionWarning {
                code: RedactionWarningCode::HiddenTextRemoved,
                page: plan.page_index,
                kind: RedactionObjectKind::Text,
                message: format!(
                    "page {}: text that cannot be seen on the page was removed",
                    plan.page_index
                ),
            });
        }
        if hides_any(&black, result.kept.into_iter()) {
            warnings.push(RedactionWarning {
                code: RedactionWarningCode::CoveredTextKept,
                page: plan.page_index,
                kind: RedactionObjectKind::Text,
                message: format!(
                    "page {}: a black area covers text that was not removed",
                    plan.page_index
                ),
            });
        }
        redact_write::write_page(
            &mut document,
            plan.page_id,
            plan.page_index,
            &content,
            &black,
            &mut masks,
        )?;
        written.push(black);
        letters.add(&document, &content)?;
    }

    // Fonts keep only the letters that are left. What no page draws is still
    // there but has no letters now; the copy leaves it out.
    let fonts = redact_fonts::rebuild_fonts(&drawn_before, &mut document)?;
    drop(drawn_before);
    let redacted: BTreeSet<ObjectId> = plans.iter().map(|plan| plan.page_id).collect();
    let changed = redact_places::changed_pages(&document, &fonts, &redacted)?;
    let mut rebuilt = redact_rebuild::rebuild(&mut document)?;
    drop(document);
    for picture in pictures_shown_elsewhere(&rebuilt, &pictures) {
        removed_ids.retain(|id| !picture.objects.contains(id));
        warnings.push(RedactionWarning {
            code: RedactionWarningCode::PossibleCopyKept,
            page: picture.page,
            kind: RedactionObjectKind::ImageXObject,
            message: format!(
                "page {}: a removed picture can still be seen in another place",
                picture.page
            ),
        });
    }
    ensure_removed_objects_are_unreachable(&rebuilt, &removed_ids, "page content")?;
    ensure_removed_objects_are_unreachable(
        &rebuilt,
        &removed_annotation_ids,
        "annotation or form field",
    )?;
    redact_copies::rename_layers(&mut rebuilt, &removed_text)?;
    redact_rebuild::renumber(&mut rebuilt)?;
    warnings.extend(redact_copies::near_copy_warnings(&rebuilt, &removed_text)?);
    let mut output = Vec::new();
    rebuilt.save_to(&mut output).map_err(|error| {
        PdfCoreError::Unsupported(format!("redaction output could not be serialized: {error}"))
    })?;
    drop(rebuilt);
    if let Some(change) = hooks.change {
        output = change(output);
    }

    redact_audit::audit(pdf, &output, areas, &warnings)?;
    let checked = verify_output(
        &output,
        areas,
        page_count,
        &written,
        (&letters, &changed),
        &removed_text,
    )?;
    drop(letters);
    redact_places::compare_other_pages(pdf, &checked, &changed)?;
    drop(checked);
    if output == pdf {
        return Err(PdfCoreError::Unsupported(
            "redaction produced unchanged output".to_string(),
        ));
    }
    warnings.extend(redact_document::document_data_warnings(
        &removed_document_data,
    ));
    warnings.sort_by(|left, right| {
        (left.page, left.code, left.kind, left.message.as_str()).cmp(&(
            right.page,
            right.code,
            right.kind,
            right.message.as_str(),
        ))
    });
    cap_warnings(&mut warnings);
    Ok(RedactOutput {
        pdf: output,
        page_count,
        warnings,
    })
}

/// Keeps at most [`MAX_REDACTION_WARNINGS`] sorted warnings: those about the
/// document first, then all others but `over_redaction`, then as many of these
/// as still fit.
fn cap_warnings(warnings: &mut Vec<RedactionWarning>) {
    let rank = |warning: &RedactionWarning| match (warning.kind, warning.code) {
        (RedactionObjectKind::Document, _) => 0,
        (_, RedactionWarningCode::OverRedaction) => 2,
        _ => 1,
    };
    let mut room = MAX_REDACTION_WARNINGS;
    let rooms = [0, 1, 2].map(|kind| {
        let count = warnings.iter().filter(|warning| rank(warning) == kind);
        let fits = count.count().min(room);
        room -= fits;
        fits
    });
    let mut left = rooms;
    warnings.retain(|warning| {
        let left = &mut left[rank(warning)];
        let fits = *left > 0;
        *left -= usize::from(fits);
        fits
    });
}

fn verify_output(
    pdf: &[u8],
    areas: &[RedactArea],
    expected_pages: u32,
    written: &[Vec<Shape>],
    (letters, changed): (&WrittenLetters, &BTreeMap<u32, PageChange>),
    removed_text: &RemovedText,
) -> Result<LoadedPdf> {
    let document = load_document(pdf).map_err(|error| {
        PdfCoreError::Unsupported(format!("redaction output could not be reloaded: {error}"))
    })?;
    crate::meta::guard_object_count(&document)?;
    crate::meta::ensure_not_encrypted(pdf, &document, true)?;
    let actual_pages = u32::try_from(document.get_pages().len()).map_err(|_| {
        PdfCoreError::Unsupported("redaction output page count overflowed u32".to_string())
    })?;
    if actual_pages != expected_pages {
        return Err(PdfCoreError::Unsupported(format!(
            "redaction round-trip changed page count from {expected_pages} to {actual_pages}"
        )));
    }
    let plans = build_page_plans(&document, areas)?;
    if plans.len() != written.len() {
        return Err(PdfCoreError::Unsupported(
            "redaction output has other pages to check than were written".to_string(),
        ));
    }
    let matcher = Matcher::exact(&removed_text.shown)?;
    for (index, (plan, black)) in plans.iter().zip(written).enumerate() {
        verify_annotations(&document, plan)?;
        verify_acroform_fields(&document, plan)?;
        let mut content = redact_ir::read_page(&document, plan.page_id, plan.page_index)?;
        if !redact_write::take_black(&mut content, black) {
            return Err(unsupported(
                plan.page_index,
                "output does not end with the black shapes of the redaction",
            ));
        }
        let change = changed.get(&plan.page_index);
        if !letters.are_in(index, &document, &content, change) {
            return Err(unsupported(
                plan.page_index,
                "output verification found text that is not as it was",
            ));
        }
        // Letters of joined lines may have moved a little into an area.
        let moved = change.map_or(0.0, PageChange::tolerance);
        let areas = Areas::new(&plan.boxes, -(moved as f32)).with_new_fonts(change.is_some());
        if !redact_select::is_clear(&document, plan.page_index, &content, &areas)? {
            return Err(unsupported(
                plan.page_index,
                "output verification found content still intersecting a redaction area",
            ));
        }
        if let Some(matcher) = &matcher
            && redact_select::has_copies(&document, plan.page_index, &content, matcher)?
        {
            return Err(unsupported(
                plan.page_index,
                "something on the page that cannot be seen repeats the redacted text",
            ));
        }
    }
    if let Some(matcher) = &matcher {
        redact_document::verify_no_hidden_copies(&document, matcher)?;
    }
    LoadedPdf::of(document)
}

fn build_page_plans(document: &Document, areas: &[RedactArea]) -> Result<Vec<PagePlan>> {
    if areas.len() > MAX_REDACTION_AREAS {
        return Err(PdfCoreError::Unsupported(format!(
            "redaction request exceeds the safe limit of {MAX_REDACTION_AREAS} areas"
        )));
    }
    let pages = document.get_pages();
    let page_by_index: BTreeMap<u32, ObjectId> = pages
        .values()
        .copied()
        .enumerate()
        .filter_map(|(index, id)| u32::try_from(index).ok().map(|index| (index, id)))
        .collect();
    let mut grouped: BTreeMap<u32, Vec<_>> = BTreeMap::new();
    for area in areas {
        grouped
            .entry(area.page_index)
            .or_default()
            .push(area.rect());
    }
    if let Some(page_index) = grouped
        .keys()
        .find(|page_index| !page_by_index.contains_key(page_index))
    {
        return Err(out_of_range_page_error(*page_index, pages.len()));
    }

    let mut plans = Vec::new();
    for (page_index, rects) in grouped {
        let &page_id = page_by_index
            .get(&page_index)
            .ok_or_else(|| out_of_range_page_error(page_index, pages.len()))?;
        let (origin_x, origin_y, width, height) = page_box(document, page_id, page_index)?;
        let rotation = page_rotation(document, page_id, page_index)?;
        let (displayed_width, displayed_height) = match rotation {
            PageRotation::Degrees90 | PageRotation::Degrees270 => (height, width),
            _ => (width, height),
        };
        let page_width = width as f32;
        let page_height = height as f32;
        if !page_width.is_finite()
            || !page_height.is_finite()
            || page_width <= 0.0
            || page_height <= 0.0
        {
            return Err(unsupported(
                page_index,
                "page dimensions exceed supported coordinate precision",
            ));
        }
        let boxes: Vec<_> = rects
            .iter()
            .map(|rect| {
                let bounds = resolve_rect(rect, displayed_width, displayed_height).ok_or_else(|| {
                    unsupported(
                        page_index,
                        "redaction rectangle is non-finite or degenerate after coordinate conversion",
                    )
                })?;
                let mut bounds = derotate_box(
                    bounds,
                    rotation,
                    displayed_width as f32,
                    displayed_height as f32,
                );
                bounds.left += origin_x as f32;
                bounds.right += origin_x as f32;
                bounds.bottom += origin_y as f32;
                bounds.top += origin_y as f32;
                if !bounds.is_finite_and_nonempty() {
                    return Err(unsupported(
                        page_index,
                        "redaction rectangle exceeds supported coordinate precision",
                    ));
                }
                Ok(bounds)
            })
            .collect::<Result<Vec<_>>>()?;
        if !boxes.is_empty() {
            plans.push(PagePlan {
                page_id,
                page_index,
                width: page_width,
                height: page_height,
                boxes,
            });
        }
    }
    Ok(plans)
}

fn out_of_range_page_error(page_index: u32, page_count: usize) -> PdfCoreError {
    let page_label = if page_count == 1 { "page" } else { "pages" };
    PdfCoreError::InvalidInput(format!(
        "redaction page index {page_index} is out of range (document has {page_count} {page_label})"
    ))
}

pub(crate) fn page_box(
    document: &Document,
    page_id: ObjectId,
    page_index: u32,
) -> Result<(f64, f64, f64, f64)> {
    let object = find_inherited(document, page_id, b"CropBox")?
        .or(find_inherited(document, page_id, b"MediaBox")?)
        .ok_or_else(|| unsupported(page_index, "page has no CropBox or MediaBox"))?;
    let array = deref(document, object)?
        .as_array()
        .map_err(|_| unsupported(page_index, "page CropBox/MediaBox is not an array"))?;
    let values = number_array::<4>(document, array, page_index, "page box")?;
    let left = values[0].min(values[2]);
    let right = values[0].max(values[2]);
    let bottom = values[1].min(values[3]);
    let top = values[1].max(values[3]);
    if right <= left || top <= bottom {
        return Err(unsupported(page_index, "page box is degenerate"));
    }
    Ok((left, bottom, right - left, top - bottom))
}

pub(crate) fn page_rotation(
    document: &Document,
    page_id: ObjectId,
    page_index: u32,
) -> Result<PageRotation> {
    let Some(object) = find_inherited(document, page_id, b"Rotate")? else {
        return Ok(PageRotation::None);
    };
    let degrees = deref(document, object)?
        .as_i64()
        .map_err(|_| unsupported(page_index, "page /Rotate is not an integer"))?;
    PageRotation::from_degrees(degrees).ok_or_else(|| {
        unsupported(
            page_index,
            format!("page /Rotate {degrees} is not a multiple of 90"),
        )
    })
}

pub(crate) fn strict_page_content(
    document: &Document,
    page_id: ObjectId,
    page_index: u32,
) -> Result<Vec<u8>> {
    let page = document.get_dictionary(page_id).map_err(|error| {
        unsupported(
            page_index,
            format!("page dictionary cannot be read for /Contents: {error}"),
        )
    })?;
    let Ok(contents) = page.get(b"Contents") else {
        return Ok(Vec::new());
    };
    let mut bytes = Vec::new();
    let mut seen_streams = BTreeSet::new();
    append_content_object(
        document,
        contents,
        page_index,
        0,
        &mut seen_streams,
        &mut bytes,
    )?;
    Ok(bytes)
}

fn append_content_object(
    document: &Document,
    object: &Object,
    page_index: u32,
    depth: usize,
    seen_streams: &mut BTreeSet<ObjectId>,
    output: &mut Vec<u8>,
) -> Result<()> {
    if depth > 64 {
        return Err(unsupported(
            page_index,
            "page /Contents nesting exceeds 64 levels",
        ));
    }
    let (object_id, resolved) = document.dereference(object).map_err(|error| {
        unsupported(
            page_index,
            format!("page /Contents reference cannot be resolved: {error}"),
        )
    })?;
    match resolved {
        Object::Stream(stream) => {
            if object_id.is_some_and(|id| !seen_streams.insert(id)) {
                return Err(unsupported(
                    page_index,
                    "page /Contents repeats the same stream reference",
                ));
            }
            let remaining = MAX_DECODED_CONTENT_BYTES
                .checked_sub(output.len())
                .ok_or_else(|| unsupported(page_index, "page content exceeds safe limits"))?;
            let data = strict_stream_content(
                stream,
                page_index,
                "page content stream",
                remaining.saturating_sub(1),
            )?;
            output
                .try_reserve(data.len() + 1)
                .map_err(|_| unsupported(page_index, "page content cannot be allocated safely"))?;
            output.extend_from_slice(&data);
            output.push(b'\n');
            Ok(())
        }
        Object::Array(streams) => {
            for stream in streams {
                append_content_object(
                    document,
                    stream,
                    page_index,
                    depth + 1,
                    seen_streams,
                    output,
                )?;
            }
            Ok(())
        }
        _ => Err(unsupported(
            page_index,
            "page /Contents contains an object that is neither a stream nor an array of streams",
        )),
    }
}

pub(crate) fn strict_stream_content(
    stream: &Stream,
    page_index: u32,
    label: &str,
    max_output: usize,
) -> Result<Vec<u8>> {
    if stream.dict.has(b"Filter") {
        let filters = stream.filters().map_err(|error| {
            unsupported(
                page_index,
                format!("{label} has an invalid /Filter: {error}"),
            )
        })?;
        // The data can be written as text, packed or not.
        let mut content = Cow::Borrowed(stream.content.as_slice());
        let mut filters = filters.as_slice();
        while let [filter, rest @ ..] = filters {
            let decoded = match *filter {
                b"ASCII85Decode" => ascii85(&content, Leftovers::Refuse),
                b"ASCIIHexDecode" => ascii_hex(&content, Leftovers::Refuse),
                _ => break,
            };
            let decoded = decoded
                .map_err(|_| unsupported(page_index, format!("{label} cannot be decoded")))?;
            content = Cow::Owned(decoded);
            filters = rest;
        }
        if !matches!(filters, [] | [b"FlateDecode"]) {
            return Err(unsupported(
                page_index,
                format!("{label} uses a filter chain outside the safe redaction envelope"),
            ));
        }
        if stream.dict.has(b"DecodeParms") {
            return Err(unsupported(
                page_index,
                format!("{label} uses unsupported /DecodeParms"),
            ));
        }
        if filters.is_empty() {
            if content.len() > max_output {
                return Err(unsupported(
                    page_index,
                    format!("{label} exceeds the safe decoded-content limit"),
                ));
            }
            return Ok(content.into_owned());
        }
        validate_zlib_header(&content, page_index, label)?;
        let expected_len = validate_deflate_stream(
            &content[2..content.len() - 4],
            max_output,
            page_index,
            label,
        )?;
        if expected_len > max_output {
            return Err(unsupported(
                page_index,
                format!("{label} exceeds the safe decoded-content limit"),
            ));
        }
        let mut dict = Dictionary::new();
        dict.set("Filter", "FlateDecode");
        let packed = Stream::new(dict, content.into_owned());
        let data = packed.decompressed_content().map_err(|error| {
            unsupported(
                page_index,
                format!("{label} cannot be decompressed: {error}"),
            )
        })?;
        if data.len() > max_output {
            return Err(unsupported(
                page_index,
                format!("{label} exceeds the safe decoded-content limit"),
            ));
        }
        if data.len() != expected_len {
            return Err(unsupported(
                page_index,
                format!("{label} decompressor did not consume a complete DEFLATE stream"),
            ));
        }
        validate_zlib_checksum(&packed.content, &data, page_index, label)?;
        Ok(data)
    } else {
        if stream.content.len() > max_output {
            return Err(unsupported(
                page_index,
                format!("{label} exceeds the safe decoded-content limit"),
            ));
        }
        Ok(stream.content.clone())
    }
}

fn validate_zlib_header(input: &[u8], page_index: u32, label: &str) -> Result<()> {
    if input.len() < 6 {
        return Err(unsupported(
            page_index,
            format!("{label} has a truncated zlib wrapper"),
        ));
    }
    let cmf = input[0];
    let flg = input[1];
    if cmf & 0x0f != 8
        || cmf >> 4 > 7
        || (u16::from(cmf) * 256 + u16::from(flg)) % 31 != 0
        || flg & 0x20 != 0
    {
        return Err(unsupported(
            page_index,
            format!("{label} has an invalid zlib header"),
        ));
    }
    Ok(())
}

fn validate_zlib_checksum(input: &[u8], output: &[u8], page_index: u32, label: &str) -> Result<()> {
    let expected = u32::from_be_bytes(
        input[input.len() - 4..]
            .try_into()
            .map_err(|_| unsupported(page_index, format!("{label} has no zlib checksum")))?,
    );
    let mut a = 1u32;
    let mut b = 0u32;
    for chunk in output.chunks(5_552) {
        for byte in chunk {
            a += u32::from(*byte);
            b += a;
        }
        a %= 65_521;
        b %= 65_521;
    }
    let actual = (b << 16) | a;
    if actual != expected {
        return Err(unsupported(
            page_index,
            format!("{label} failed strict zlib checksum verification"),
        ));
    }
    Ok(())
}

struct DeflateBits<'a> {
    bytes: &'a [u8],
    bit_offset: usize,
}

impl<'a> DeflateBits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            bit_offset: 0,
        }
    }

    fn remaining(&self) -> usize {
        self.bytes
            .len()
            .saturating_mul(8)
            .saturating_sub(self.bit_offset)
    }

    fn read(&mut self, bits: usize) -> Option<u32> {
        if bits > 24 || self.remaining() < bits {
            return None;
        }
        let mut value = 0u32;
        for shift in 0..bits {
            let offset = self.bit_offset + shift;
            let bit = (self.bytes[offset / 8] >> (offset % 8)) & 1;
            value |= u32::from(bit) << shift;
        }
        self.bit_offset += bits;
        Some(value)
    }

    fn peek(&self, bits: usize) -> u32 {
        let available = bits.min(self.remaining());
        let mut value = 0u32;
        for shift in 0..available {
            let offset = self.bit_offset + shift;
            let bit = (self.bytes[offset / 8] >> (offset % 8)) & 1;
            value |= u32::from(bit) << shift;
        }
        value
    }

    fn align_byte(&mut self) -> Option<()> {
        self.bit_offset = self.bit_offset.checked_add(7)? & !7;
        (self.bit_offset <= self.bytes.len().saturating_mul(8)).then_some(())
    }
}

struct DeflateHuffman {
    table: Vec<(u16, u8)>,
    max_bits: usize,
}

impl DeflateHuffman {
    fn new(lengths: &[u8], page_index: u32, label: &str) -> Result<Self> {
        let max_bits = usize::from(lengths.iter().copied().max().unwrap_or(0));
        if max_bits == 0 || max_bits > 15 {
            return Err(unsupported(
                page_index,
                format!("{label} contains an invalid DEFLATE Huffman tree"),
            ));
        }
        let mut counts = [0u16; 16];
        for length in lengths.iter().copied().filter(|length| *length != 0) {
            if length > 15 {
                return Err(unsupported(
                    page_index,
                    format!("{label} contains an overlong DEFLATE Huffman code"),
                ));
            }
            counts[usize::from(length)] += 1;
        }
        let mut remaining = 1i32;
        for count in counts.iter().skip(1).take(max_bits) {
            remaining = (remaining << 1) - i32::from(*count);
            if remaining < 0 {
                return Err(unsupported(
                    page_index,
                    format!("{label} contains an oversubscribed DEFLATE Huffman tree"),
                ));
            }
        }

        let mut next_code = [0u16; 16];
        let mut code = 0u16;
        for bits in 1..=15 {
            code = (code + counts[bits - 1]) << 1;
            next_code[bits] = code;
        }
        let size = 1usize << max_bits;
        let mut table = vec![(0u16, 0u8); size];
        for (symbol, length) in lengths.iter().copied().enumerate() {
            if length == 0 {
                continue;
            }
            let length_usize = usize::from(length);
            let canonical = next_code[length_usize];
            next_code[length_usize] += 1;
            let reversed = reverse_low_bits(canonical, length_usize);
            let step = 1usize << length_usize;
            for index in (usize::from(reversed)..size).step_by(step) {
                if table[index].1 != 0 {
                    return Err(unsupported(
                        page_index,
                        format!("{label} contains duplicate DEFLATE Huffman codes"),
                    ));
                }
                table[index] = (symbol as u16, length);
            }
        }
        Ok(Self { table, max_bits })
    }

    fn decode(&self, bits: &mut DeflateBits<'_>, page_index: u32, label: &str) -> Result<u16> {
        let index = bits.peek(self.max_bits) as usize;
        let (symbol, length) = self.table[index];
        if length == 0 || usize::from(length) > bits.remaining() {
            return Err(unsupported(
                page_index,
                format!("{label} contains a truncated DEFLATE Huffman code"),
            ));
        }
        bits.bit_offset += usize::from(length);
        Ok(symbol)
    }
}

fn reverse_low_bits(mut value: u16, bits: usize) -> u16 {
    let mut reversed = 0u16;
    for _ in 0..bits {
        reversed = (reversed << 1) | (value & 1);
        value >>= 1;
    }
    reversed
}

fn validate_deflate_stream(
    input: &[u8],
    max_output: usize,
    page_index: u32,
    label: &str,
) -> Result<usize> {
    const LENGTH_BASE: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LENGTH_EXTRA: [usize; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DISTANCE_BASE: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DISTANCE_EXTRA: [usize; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    let mut bits = DeflateBits::new(input);
    let mut produced = 0usize;
    let mut block_count = 0usize;
    loop {
        block_count += 1;
        if block_count > MAX_DEFLATE_BLOCKS {
            return Err(unsupported(
                page_index,
                format!("{label} exceeds safe DEFLATE block complexity limits"),
            ));
        }
        let final_block = read_deflate_bits(&mut bits, 1, page_index, label)? != 0;
        let block_type = read_deflate_bits(&mut bits, 2, page_index, label)?;
        match block_type {
            0 => {
                bits.align_byte().ok_or_else(|| {
                    unsupported(page_index, format!("{label} has a truncated stored block"))
                })?;
                let length = read_deflate_bits(&mut bits, 16, page_index, label)? as u16;
                let complement = read_deflate_bits(&mut bits, 16, page_index, label)? as u16;
                if length != !complement {
                    return Err(unsupported(
                        page_index,
                        format!("{label} has an invalid stored DEFLATE block length"),
                    ));
                }
                let byte_count = usize::from(length);
                if bits.remaining() < byte_count.saturating_mul(8) {
                    return Err(unsupported(
                        page_index,
                        format!("{label} has a truncated stored DEFLATE block"),
                    ));
                }
                bits.bit_offset += byte_count * 8;
                produced =
                    checked_deflate_output(produced, byte_count, max_output, page_index, label)?;
            }
            1 | 2 => {
                let (literal_tree, distance_tree) = if block_type == 1 {
                    fixed_deflate_trees(page_index, label)?
                } else {
                    dynamic_deflate_trees(&mut bits, page_index, label)?
                };
                loop {
                    let symbol = literal_tree.decode(&mut bits, page_index, label)?;
                    match symbol {
                        0..=255 => {
                            produced =
                                checked_deflate_output(produced, 1, max_output, page_index, label)?;
                        }
                        256 => break,
                        257..=285 => {
                            let index = usize::from(symbol - 257);
                            let extra = read_deflate_bits(
                                &mut bits,
                                LENGTH_EXTRA[index],
                                page_index,
                                label,
                            )? as usize;
                            let length = LENGTH_BASE[index] + extra;
                            let distance_symbol =
                                distance_tree.decode(&mut bits, page_index, label)?;
                            if distance_symbol > 29 {
                                return Err(unsupported(
                                    page_index,
                                    format!("{label} uses a reserved DEFLATE distance code"),
                                ));
                            }
                            let distance_index = usize::from(distance_symbol);
                            let distance_extra = read_deflate_bits(
                                &mut bits,
                                DISTANCE_EXTRA[distance_index],
                                page_index,
                                label,
                            )? as usize;
                            let distance = DISTANCE_BASE[distance_index] + distance_extra;
                            if distance == 0 || distance > produced {
                                return Err(unsupported(
                                    page_index,
                                    format!("{label} has an invalid DEFLATE back-reference"),
                                ));
                            }
                            produced = checked_deflate_output(
                                produced, length, max_output, page_index, label,
                            )?;
                        }
                        _ => {
                            return Err(unsupported(
                                page_index,
                                format!("{label} uses a reserved DEFLATE length code"),
                            ));
                        }
                    }
                }
            }
            _ => {
                return Err(unsupported(
                    page_index,
                    format!("{label} uses a reserved DEFLATE block type"),
                ));
            }
        }
        if final_block {
            break;
        }
    }
    bits.align_byte()
        .ok_or_else(|| unsupported(page_index, format!("{label} has invalid DEFLATE padding")))?;
    if bits.remaining() != 0 {
        return Err(unsupported(
            page_index,
            format!("{label} has bytes after the final DEFLATE block"),
        ));
    }
    Ok(produced)
}

fn read_deflate_bits(
    bits: &mut DeflateBits<'_>,
    count: usize,
    page_index: u32,
    label: &str,
) -> Result<u32> {
    bits.read(count).ok_or_else(|| {
        unsupported(
            page_index,
            format!("{label} contains a truncated DEFLATE stream"),
        )
    })
}

fn checked_deflate_output(
    current: usize,
    additional: usize,
    max_output: usize,
    page_index: u32,
    label: &str,
) -> Result<usize> {
    let output = current
        .checked_add(additional)
        .ok_or_else(|| unsupported(page_index, format!("{label} output size overflows")))?;
    if output > max_output {
        return Err(unsupported(
            page_index,
            format!("{label} exceeds the safe decoded-content limit"),
        ));
    }
    Ok(output)
}

fn fixed_deflate_trees(page_index: u32, label: &str) -> Result<(DeflateHuffman, DeflateHuffman)> {
    let mut literal_lengths = vec![0u8; 288];
    literal_lengths[..144].fill(8);
    literal_lengths[144..256].fill(9);
    literal_lengths[256..280].fill(7);
    literal_lengths[280..].fill(8);
    let distance_lengths = vec![5u8; 32];
    Ok((
        DeflateHuffman::new(&literal_lengths, page_index, label)?,
        DeflateHuffman::new(&distance_lengths, page_index, label)?,
    ))
}

fn dynamic_deflate_trees(
    bits: &mut DeflateBits<'_>,
    page_index: u32,
    label: &str,
) -> Result<(DeflateHuffman, DeflateHuffman)> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let literal_count = read_deflate_bits(bits, 5, page_index, label)? as usize + 257;
    let distance_count = read_deflate_bits(bits, 5, page_index, label)? as usize + 1;
    let code_count = read_deflate_bits(bits, 4, page_index, label)? as usize + 4;
    if literal_count > 286 || distance_count > 32 {
        return Err(unsupported(
            page_index,
            format!("{label} has invalid dynamic DEFLATE tree sizes"),
        ));
    }
    let mut code_lengths = [0u8; 19];
    for index in 0..code_count {
        code_lengths[ORDER[index]] = read_deflate_bits(bits, 3, page_index, label)? as u8;
    }
    let code_tree = DeflateHuffman::new(&code_lengths, page_index, label)?;
    let total = literal_count + distance_count;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        match code_tree.decode(bits, page_index, label)? {
            value @ 0..=15 => lengths.push(value as u8),
            16 => {
                let previous = lengths.last().copied().ok_or_else(|| {
                    unsupported(
                        page_index,
                        format!("{label} repeats a missing DEFLATE code length"),
                    )
                })?;
                let repeat = read_deflate_bits(bits, 2, page_index, label)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err(unsupported(
                        page_index,
                        format!("{label} overflows its dynamic DEFLATE code lengths"),
                    ));
                }
                lengths.resize(lengths.len() + repeat, previous);
            }
            17 => {
                let repeat = read_deflate_bits(bits, 3, page_index, label)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err(unsupported(
                        page_index,
                        format!("{label} overflows its dynamic DEFLATE code lengths"),
                    ));
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = read_deflate_bits(bits, 7, page_index, label)? as usize + 11;
                if lengths.len() + repeat > total {
                    return Err(unsupported(
                        page_index,
                        format!("{label} overflows its dynamic DEFLATE code lengths"),
                    ));
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            _ => {
                return Err(unsupported(
                    page_index,
                    format!("{label} uses an invalid DEFLATE code-length symbol"),
                ));
            }
        }
    }
    if lengths.get(256).copied().unwrap_or(0) == 0 {
        return Err(unsupported(
            page_index,
            format!("{label} dynamic DEFLATE tree has no end-of-block code"),
        ));
    }
    let distance_lengths = &lengths[literal_count..];
    if distance_lengths.iter().all(|length| *length == 0) {
        return Err(unsupported(
            page_index,
            format!("{label} dynamic DEFLATE tree has no distance code"),
        ));
    }
    Ok((
        DeflateHuffman::new(&lengths[..literal_count], page_index, label)?,
        DeflateHuffman::new(distance_lengths, page_index, label)?,
    ))
}

pub(crate) fn decode_content_strict(bytes: &[u8], page_index: u32, label: &str) -> Result<Content> {
    if bytes.len() > MAX_DECODED_CONTENT_BYTES {
        return Err(unsupported(
            page_index,
            format!("{label} exceeds the safe decoded-content limit"),
        ));
    }
    let pictures = preflight_inline_images(bytes, page_index)?;
    let malformed =
        |error: String| unsupported(page_index, format!("{label} is malformed: {error}"));
    let content = if pictures.is_empty() {
        Content::decode_strict(bytes).map_err(|error| malformed(error.to_string()))?
    } else {
        let short = without_pictures(bytes, &pictures)
            .ok_or_else(|| malformed("an operator is not known".to_string()))?;
        let mut content =
            Content::decode_strict(&short).map_err(|error| malformed(error.to_string()))?;
        let mut pictures = pictures.into_iter();
        for operation in &mut content.operations {
            if operation.operator.as_bytes() != PICTURE_MARK {
                continue;
            }
            let picture = pictures.next().filter(|_| operation.operands.is_empty());
            let picture = picture.ok_or_else(|| malformed("a picture has operands".to_string()))?;
            *operation = Operation::new("BI", vec![Object::Stream(picture.stream)]);
        }
        content
    };
    if content.operations.len() > MAX_CONTENT_OPERATIONS {
        return Err(unsupported(
            page_index,
            format!("{label} exceeds safe operator complexity limits"),
        ));
    }
    Ok(content)
}

/// Why [`decode_content_strict`] refuses some content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContentRefusal {
    /// It is past a limit on size or number of operations.
    Limit,
    /// It is broken or cut off.
    Damaged,
    /// It uses something that is not known.
    Unsupported,
}

/// Finds out why [`decode_content_strict`] refused `bytes`, for callers that
/// only read a page. Redaction does not need it: it refuses them all alike.
pub(crate) fn content_refusal(bytes: &[u8]) -> ContentRefusal {
    if bytes.len() > MAX_DECODED_CONTENT_BYTES {
        return ContentRefusal::Limit;
    }
    // The same tokens as in `preflight_inline_images`.
    let mut ends = PictureEnds::new(bytes.len());
    let mut offset = 0;
    let mut token_count = 0usize;
    loop {
        offset = skip_content_space_and_comments(bytes, offset);
        let Some(byte) = bytes.get(offset).copied() else {
            break;
        };
        token_count += 1;
        if token_count > MAX_CONTENT_TOKENS {
            return ContentRefusal::Limit;
        }
        let next = match byte {
            b'(' => skip_literal_string(bytes, offset, 0),
            b'<' if bytes.get(offset + 1) != Some(&b'<') => skip_hex_string(bytes, offset, 0),
            b'/' => Ok(skip_name(bytes, offset)),
            byte if is_pdf_regular(byte) => {
                let end = skip_regular(bytes, offset);
                if &bytes[offset..end] == b"BI" {
                    match preflight_inline_image(bytes, end, &mut ends, 0) {
                        Ok((next, _)) => Ok(next),
                        // An inline image without an end was cut off.
                        Err(_) if !bytes[end..].windows(2).any(|pair| pair == b"EI") => {
                            return ContentRefusal::Damaged;
                        }
                        Err(_) => return ContentRefusal::Unsupported,
                    }
                } else {
                    Ok(end)
                }
            }
            _ => Ok(offset + 1),
        };
        match next {
            Ok(next) => offset = next,
            Err(_) => return ContentRefusal::Damaged,
        }
    }
    match Content::decode_strict(bytes) {
        Err(_) => ContentRefusal::Damaged,
        Ok(content) if content.operations.len() > MAX_CONTENT_OPERATIONS => ContentRefusal::Limit,
        Ok(_) => ContentRefusal::Unsupported,
    }
}

#[derive(Debug, Clone, Copy)]
enum InlineHeaderValue<'a> {
    Integer(i64),
    Name(&'a [u8]),
    Boolean(bool),
    Other,
}

/// An inline picture that the content parser cannot read.
struct InlinePicture {
    /// From its `BI` to its `EI`.
    place: Range<usize>,
    stream: Stream,
}

/// Stands for an inline picture while the content around it is parsed.
const PICTURE_MARK: &[u8] = b"InlinePicture";

fn without_pictures(bytes: &[u8], pictures: &[InlinePicture]) -> Option<Vec<u8>> {
    let mut short = Vec::with_capacity(bytes.len());
    let mut start = 0;
    for picture in pictures {
        short.extend_from_slice(&bytes[start..picture.place.start]);
        short.extend_from_slice(PICTURE_MARK);
        start = picture.place.end;
    }
    short.extend_from_slice(&bytes[start..]);
    let marks = short.windows(PICTURE_MARK.len());
    let count = marks.filter(|word| *word == PICTURE_MARK).count();
    (count == pictures.len()).then_some(short)
}

/// Looks at all inline pictures, and reads those that the content parser cannot.
fn preflight_inline_images(bytes: &[u8], page_index: u32) -> Result<Vec<InlinePicture>> {
    let mut pictures = Vec::new();
    let mut ends = PictureEnds::new(bytes.len());
    let mut offset = 0;
    let mut token_count = 0usize;
    while offset < bytes.len() {
        offset = skip_content_space_and_comments(bytes, offset);
        if offset >= bytes.len() {
            break;
        }
        token_count += 1;
        if token_count > MAX_CONTENT_TOKENS {
            return Err(unsupported(
                page_index,
                "page content exceeds safe token complexity limits",
            ));
        }
        match bytes[offset] {
            b'(' => offset = skip_literal_string(bytes, offset, page_index)?,
            b'<' if bytes.get(offset + 1) != Some(&b'<') => {
                offset = skip_hex_string(bytes, offset, page_index)?;
            }
            b'/' => offset = skip_name(bytes, offset),
            byte if is_pdf_regular(byte) => {
                let start = offset;
                offset = skip_regular(bytes, offset);
                if &bytes[start..offset] == b"BI" {
                    let (end, stream) =
                        preflight_inline_image(bytes, offset, &mut ends, page_index)?;
                    offset = end;
                    let place = start..end;
                    pictures.extend(stream.map(|stream| InlinePicture { place, stream }));
                }
            }
            _ => offset += 1,
        }
    }
    Ok(pictures)
}

/// Where the inline picture ends whose entries start at `offset`, and the picture
/// if the content parser cannot read it: one with a filter, with an array or
/// dictionary among its entries, or with a colour space of the page.
fn preflight_inline_image(
    bytes: &[u8],
    mut offset: usize,
    ends: &mut PictureEnds,
    page_index: u32,
) -> Result<(usize, Option<Stream>)> {
    let start = offset;
    let mut is_compound = false;
    let mut width = None;
    let mut height = None;
    let mut bits_per_component = None;
    let mut color_space = None;
    let mut image_mask = false;
    let mut has_filter = false;
    let mut entry_count = 0usize;

    loop {
        offset = skip_content_space_and_comments(bytes, offset);
        if regular_token(bytes, offset) == Some(b"ID".as_slice()) {
            // The parser does not know the short name of gray.
            let is_known = color_space.is_none_or(|name| is_device_space(name) && name != b"G");
            if has_filter || is_compound || !is_known && !image_mask {
                let size = [(width, "/Width"), (height, "/Height")];
                for (value, label) in size {
                    positive_inline_usize(value, page_index, label)?;
                }
                let (end, stream) = read_inline_picture(bytes, start, offset, ends)
                    .ok_or_else(|| unsupported(page_index, "inline image cannot be read safely"))?;
                return Ok((end, Some(stream)));
            }
            offset += 2;
            while bytes
                .get(offset)
                .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
            {
                offset += 1;
            }
            break;
        }
        if bytes.get(offset) != Some(&b'/') {
            return Err(unsupported(
                page_index,
                "inline image header cannot be parsed safely",
            ));
        }
        entry_count += 1;
        if entry_count > 1_024 {
            return Err(unsupported(
                page_index,
                "inline image header exceeds safe complexity limits",
            ));
        }
        let key_start = offset + 1;
        offset = skip_name(bytes, offset);
        let key = &bytes[key_start..offset];
        offset = skip_content_space_and_comments(bytes, offset);
        is_compound |= matches!(bytes.get(offset), Some(b'['))
            || bytes.get(offset..offset + 2) == Some(b"<<".as_slice());
        let (next, value) = inline_header_value(bytes, offset, page_index)?;
        offset = next;
        match key {
            b"W" | b"Width" => width = inline_integer(value),
            b"H" | b"Height" => height = inline_integer(value),
            b"BPC" | b"BitsPerComponent" => bits_per_component = inline_integer(value),
            b"CS" | b"ColorSpace" => color_space = inline_name(value),
            b"IM" | b"ImageMask" => {
                image_mask = match value {
                    InlineHeaderValue::Boolean(value) => value,
                    _ => {
                        return Err(unsupported(
                            page_index,
                            "inline image /ImageMask is not boolean",
                        ));
                    }
                };
            }
            b"F" | b"Filter" => has_filter = true,
            _ => {}
        }
    }

    let width = positive_inline_usize(width, page_index, "/Width")?;
    let height = positive_inline_usize(height, page_index, "/Height")?;
    let bits = positive_inline_usize(bits_per_component, page_index, "/BitsPerComponent")?;
    let colors = if image_mask {
        1usize
    } else {
        match color_space {
            Some(b"DeviceGray" | b"Gray") => 1,
            Some(b"DeviceRGB" | b"RGB") => 3,
            Some(b"DeviceRGBA" | b"RGBA" | b"DeviceCMYK" | b"CMYK") => 4,
            _ => {
                return Err(unsupported(
                    page_index,
                    "inline image has an unsupported or missing /ColorSpace",
                ));
            }
        }
    };
    let row_bits = width
        .checked_mul(colors)
        .and_then(|value| value.checked_mul(bits))
        .ok_or_else(|| unsupported(page_index, "inline image dimensions overflow"))?;
    let stride = row_bits
        .checked_add(7)
        .ok_or_else(|| unsupported(page_index, "inline image row size overflows"))?
        / 8;
    let length = height
        .checked_mul(stride)
        .ok_or_else(|| unsupported(page_index, "inline image sample size overflows"))?;
    offset = offset
        .checked_add(length)
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| unsupported(page_index, "inline image samples are truncated"))?;
    while bytes
        .get(offset)
        .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
    {
        offset += 1;
    }
    if bytes.get(offset..offset + 2) != Some(b"EI".as_slice()) {
        return Err(unsupported(
            page_index,
            "inline image has no operator-safe EI terminator",
        ));
    }
    Ok((offset + 2, None))
}

/// The colour spaces that an inline picture can name without the page.
pub(crate) fn is_device_space(name: &[u8]) -> bool {
    matches!(
        name,
        b"DeviceGray"
            | b"G"
            | b"Gray"
            | b"DeviceRGB"
            | b"RGB"
            | b"DeviceCMYK"
            | b"CMYK"
            | b"DeviceRGBA"
            | b"RGBA"
    )
}

/// The inline picture with entries from `start` to the `ID` at `data`, and where
/// it ends.
fn read_inline_picture(
    bytes: &[u8],
    start: usize,
    data: usize,
    ends: &mut PictureEnds,
) -> Option<(usize, Stream)> {
    let entries = &bytes[start..data];
    let data = &bytes[data + 2..];
    let (own, marker) = ends.find_data(entries, data)?;
    let dictionary = [b"<<".as_slice(), entries, b">> Do"].concat();
    let mut operations = Content::decode_strict(&dictionary).ok()?.operations;
    let operation = operations.pop().filter(|_| operations.is_empty())?;
    let [Object::Dictionary(dict)] = operation.operands.as_slice() else {
        return None;
    };
    let mut dict = dict.clone();
    dict.remove(b"Length");
    let stream = Stream::new(dict, data[own].to_vec());
    Some((start + entries.len() + 2 + marker + 2, stream))
}

/// Where the array or dictionary at `offset` ends.
fn skip_compound(bytes: &[u8], mut offset: usize, page_index: u32) -> Result<usize> {
    const MAX_DEPTH: usize = 16;
    let mut open: Vec<u8> = Vec::new();
    loop {
        offset = skip_content_space_and_comments(bytes, offset);
        let is_double = bytes.get(offset) == bytes.get(offset + 1);
        offset = match bytes.get(offset).copied() {
            Some(b'[') => {
                open.push(b']');
                offset + 1
            }
            Some(b'<') if is_double => {
                open.push(b'>');
                offset + 2
            }
            Some(end @ (b']' | b'>'))
                if open.last() == Some(&end) && (end == b']' || is_double) =>
            {
                open.pop();
                offset + if end == b']' { 1 } else { 2 }
            }
            Some(b'(') => skip_literal_string(bytes, offset, page_index)?,
            Some(b'<') => skip_hex_string(bytes, offset, page_index)?,
            Some(b'/') => skip_name(bytes, offset),
            Some(byte) if is_pdf_regular(byte) => skip_regular(bytes, offset),
            _ => {
                return Err(unsupported(
                    page_index,
                    "inline image dictionary value cannot be parsed safely",
                ));
            }
        };
        if open.is_empty() {
            return Ok(offset);
        }
        if open.len() > MAX_DEPTH {
            return Err(unsupported(
                page_index,
                "inline image header is nested too deeply",
            ));
        }
    }
}

fn inline_header_value<'a>(
    bytes: &'a [u8],
    offset: usize,
    page_index: u32,
) -> Result<(usize, InlineHeaderValue<'a>)> {
    match bytes.get(offset).copied() {
        Some(b'/') => {
            let end = skip_name(bytes, offset);
            Ok((end, InlineHeaderValue::Name(&bytes[offset + 1..end])))
        }
        Some(b'(') => Ok((
            skip_literal_string(bytes, offset, page_index)?,
            InlineHeaderValue::Other,
        )),
        Some(b'<') if bytes.get(offset + 1) != Some(&b'<') => Ok((
            skip_hex_string(bytes, offset, page_index)?,
            InlineHeaderValue::Other,
        )),
        Some(b'[' | b'<') => Ok((
            skip_compound(bytes, offset, page_index)?,
            InlineHeaderValue::Other,
        )),
        Some(byte) if is_pdf_regular(byte) => {
            let end = skip_regular(bytes, offset);
            let token = &bytes[offset..end];
            let value = match token {
                b"true" => InlineHeaderValue::Boolean(true),
                b"false" => InlineHeaderValue::Boolean(false),
                _ => std::str::from_utf8(token)
                    .ok()
                    .and_then(|token| token.parse::<i64>().ok())
                    .map_or(InlineHeaderValue::Other, InlineHeaderValue::Integer),
            };
            Ok((end, value))
        }
        _ => Err(unsupported(
            page_index,
            "inline image dictionary value cannot be parsed safely",
        )),
    }
}

fn inline_integer(value: InlineHeaderValue<'_>) -> Option<i64> {
    match value {
        InlineHeaderValue::Integer(value) => Some(value),
        _ => None,
    }
}

fn inline_name(value: InlineHeaderValue<'_>) -> Option<&[u8]> {
    match value {
        InlineHeaderValue::Name(value) => Some(value),
        _ => None,
    }
}

fn positive_inline_usize(value: Option<i64>, page_index: u32, label: &str) -> Result<usize> {
    let value =
        value.ok_or_else(|| unsupported(page_index, format!("inline image has no {label}")))?;
    if value <= 0 {
        return Err(unsupported(
            page_index,
            format!("inline image {label} is not positive"),
        ));
    }
    usize::try_from(value)
        .map_err(|_| unsupported(page_index, format!("inline image {label} is too large")))
}

pub(crate) fn skip_literal_string(
    bytes: &[u8],
    mut offset: usize,
    page_index: u32,
) -> Result<usize> {
    offset += 1;
    let mut depth = 1usize;
    while offset < bytes.len() {
        match bytes[offset] {
            b'\\' => offset = (offset + 2).min(bytes.len()),
            b'(' => {
                depth += 1;
                offset += 1;
            }
            b')' => {
                depth -= 1;
                offset += 1;
                if depth == 0 {
                    return Ok(offset);
                }
            }
            _ => offset += 1,
        }
    }
    Err(unsupported(page_index, "literal string is unterminated"))
}

pub(crate) fn skip_hex_string(bytes: &[u8], mut offset: usize, page_index: u32) -> Result<usize> {
    offset += 1;
    while offset < bytes.len() {
        if bytes[offset] == b'>' {
            return Ok(offset + 1);
        }
        offset += 1;
    }
    Err(unsupported(
        page_index,
        "hexadecimal string is unterminated",
    ))
}

fn skip_content_space_and_comments(bytes: &[u8], mut offset: usize) -> usize {
    loop {
        while bytes
            .get(offset)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            offset += 1;
        }
        if bytes.get(offset) != Some(&b'%') {
            return offset;
        }
        while bytes
            .get(offset)
            .is_some_and(|byte| !matches!(byte, b'\r' | b'\n'))
        {
            offset += 1;
        }
    }
}

fn skip_name(bytes: &[u8], offset: usize) -> usize {
    skip_regular(bytes, offset + 1)
}

fn skip_regular(bytes: &[u8], mut offset: usize) -> usize {
    while bytes.get(offset).is_some_and(|byte| is_pdf_regular(*byte)) {
        offset += 1;
    }
    offset
}

fn regular_token(bytes: &[u8], offset: usize) -> Option<&[u8]> {
    bytes
        .get(offset)
        .copied()
        .filter(|byte| is_pdf_regular(*byte))
        .map(|_| &bytes[offset..skip_regular(bytes, offset)])
}

fn is_pdf_regular(byte: u8) -> bool {
    !byte.is_ascii_whitespace()
        && !matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

/// Where one decoded glyph paints and how far it moves the pen, in text space
/// (before the text matrix and CTM). Shared by redaction and page text so both
/// place glyphs identically.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GlyphCell {
    /// The pen advance without character and word spacing, in thousandths of
    /// text space.
    pub(crate) plain_milli: f64,
    pub(crate) step_x: f64,
    pub(crate) step_y: f64,
    /// `[left, bottom, right, top]` of the glyph box.
    pub(crate) local_box: [f64; 4],
    /// That box is the one of the letter's own outline.
    pub(crate) own_outline: bool,
}

pub(crate) fn glyph_cell(
    code: &DecodedCode,
    style: &TextStyle,
    page_index: u32,
) -> Result<GlyphCell> {
    let word_spacing = if code.is_space {
        style.word_spacing
    } else {
        0.0
    };
    let spacing = style.char_spacing + word_spacing;
    let (step_x, step_y, glyph_left, glyph_right, lower, upper) =
        if let Some(vertical) = code.vertical {
            let position_x = vertical.position_x.ok_or_else(|| {
                unsupported(
                    page_index,
                    "vertical glyph has no horizontal origin displacement",
                )
            })?;
            let step_milli = vertical.displacement_y + 1000.0 * spacing / style.size;
            let origin_x = -position_x / 1000.0 * style.size * style.horizontal_scale;
            let glyph_left =
                origin_x + code.glyph_box[0] / 1000.0 * style.size * style.horizontal_scale;
            let glyph_right =
                origin_x + code.glyph_box[2] / 1000.0 * style.size * style.horizontal_scale;
            let cell_end = vertical.displacement_y / 1000.0 * style.size;
            (
                0.0,
                step_milli / 1000.0 * style.size,
                glyph_left,
                glyph_right,
                cell_end.min(0.0) + style.rise,
                cell_end.max(0.0) + style.rise,
            )
        } else {
            let step_milli = code.width + 1000.0 * spacing / style.size;
            let step_x = step_milli / 1000.0 * style.size * style.horizontal_scale;
            // `glyph_box` already describes where the glyph paints relative to the
            // pen: the advance cell for fonts whose outlines we do not resolve, and
            // the /FontMatrix-transformed box for Type 3. Do not union it with the
            // advance cell — a Type 3 /FontMatrix may translate the glyph away from
            // the origin, and stretching the box back to the pen would swallow
            // neighbouring glyphs that carry no ink there.
            (
                step_x,
                0.0,
                code.glyph_box[0] / 1000.0 * style.size * style.horizontal_scale,
                code.glyph_box[2] / 1000.0 * style.size * style.horizontal_scale,
                code.glyph_box[1] / 1000.0 * style.size + style.rise,
                code.glyph_box[3] / 1000.0 * style.size + style.rise,
            )
        };
    Ok(GlyphCell {
        plain_milli: code
            .vertical
            .map_or(code.width, |vertical| vertical.displacement_y),
        step_x,
        step_y,
        local_box: [
            glyph_left.min(glyph_right),
            lower.min(upper),
            glyph_left.max(glyph_right),
            lower.max(upper),
        ],
        own_outline: code.own_outline,
    })
}

/// The line that shown text stands on, on the page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TextLine {
    /// The way the pen moves; one point long.
    pub(crate) along: (f64, f64),
    /// At a right angle to it, to where the letters are high (in vertical
    /// writing, to the right); one point long.
    pub(crate) up: (f64, f64),
    /// The font size, never zero.
    pub(crate) em: f64,
    /// From where to where letters usually reach, in font sizes from the
    /// baseline.
    pub(crate) low: f64,
    pub(crate) high: f64,
}

impl TextLine {
    const LOW: f64 = -0.2;
    const HIGH: f64 = 0.75;

    /// `transform` takes text space to the page.
    pub(crate) fn new(transform: Matrix, style: &TextStyle, metrics: &FontMetrics) -> Self {
        let width = style.size * style.horizontal_scale;
        let across_page = (transform.a * width, transform.b * width);
        let up_page = (transform.c * style.size, transform.d * style.size);
        let vertical = metrics.writing_mode() == WritingMode::Vertical;
        let (forward, upward) = if vertical {
            ((-up_page.0, -up_page.1), across_page)
        } else {
            (across_page, up_page)
        };
        let length = forward.0.hypot(forward.1);
        let along = if length > 1e-9 && length.is_finite() {
            (forward.0 / length, forward.1 / length)
        } else {
            (1.0, 0.0)
        };
        // A slanted letter is as high as it is above the line.
        let height = upward.1 * along.0 - upward.0 * along.1;
        let side = if height < 0.0 { -1.0 } else { 1.0 };
        let mut line = Self {
            along,
            up: (-along.1 * side, along.0 * side),
            em: height.abs(),
            low: if vertical { -0.5 } else { Self::LOW },
            high: if vertical { 0.5 } else { Self::HIGH },
        };
        // The size of a Type 3 font says nothing without its own matrix, which
        // the box of its letters includes.
        let box_height = (metrics.ascent - metrics.descent) / 1000.0;
        if metrics.is_type3() && box_height > 1e-9 {
            let share = box_height / (Self::HIGH - Self::LOW);
            line.em *= share;
            line.low = metrics.descent / 1000.0 / share;
            line.high = metrics.ascent / 1000.0 / share;
        }
        if !(0.01..=1e6).contains(&line.em) {
            line.em = if line.em > 1e6 { 1e6 } else { 0.01 };
        }
        line
    }

    /// The middle of the letters, from 0.1 to 0.45 font sizes above the
    /// baseline, as steps from it on the page.
    pub(crate) fn band(&self) -> [(f64, f64); 2] {
        let reach = self.high - self.low;
        [6.0 / 19.0, 13.0 / 19.0].map(|share| {
            let height = (self.low + reach * share) * self.em;
            (self.up.0 * height, self.up.1 * height)
        })
    }
}

/// The text-matrix translation of one `TJ` number in the given writing mode.
pub(crate) fn tj_translation(
    style: &TextStyle,
    writing_mode: WritingMode,
    adjustment: f64,
) -> Matrix {
    let displacement = -adjustment / 1000.0 * style.size;
    match writing_mode {
        WritingMode::Horizontal => Matrix::translation(displacement * style.horizontal_scale, 0.0),
        WritingMode::Vertical => Matrix::translation(0.0, displacement),
    }
}

pub(crate) fn analyze_path_construction(
    document: &Document,
    operation: &Operation,
    ctm: Matrix,
    path: &mut PathGeometry,
    page_index: u32,
) -> Result<Option<BoxPts>> {
    let points = match operation.operator.as_str() {
        "m" => {
            let [x, y] = two_numbers(document, operation, page_index)?;
            path.has_current_point = true;
            path.has_subpath_start = true;
            vec![(x, y)]
        }
        "l" => {
            require_path_current_point(path, page_index, "l")?;
            let [x, y] = two_numbers(document, operation, page_index)?;
            vec![(x, y)]
        }
        "c" => {
            require_path_current_point(path, page_index, "c")?;
            require_operands(operation, 6, page_index)?;
            let values = operation
                .operands
                .iter()
                .map(|operand| number(document, operand, page_index, "c"))
                .collect::<Result<Vec<_>>>()?;
            vec![
                (values[0], values[1]),
                (values[2], values[3]),
                (values[4], values[5]),
            ]
        }
        "v" | "y" => {
            require_path_current_point(path, page_index, &operation.operator)?;
            require_operands(operation, 4, page_index)?;
            let values = operation
                .operands
                .iter()
                .map(|operand| number(document, operand, page_index, &operation.operator))
                .collect::<Result<Vec<_>>>()?;
            vec![(values[0], values[1]), (values[2], values[3])]
        }
        "re" => {
            require_operands(operation, 4, page_index)?;
            let values = operation
                .operands
                .iter()
                .map(|operand| number(document, operand, page_index, "re"))
                .collect::<Result<Vec<_>>>()?;
            let x1 = values[0] + values[2];
            let y1 = values[1] + values[3];
            if ![x1, y1].iter().all(|value| value.is_finite()) {
                return Err(unsupported(page_index, "re bounds are non-finite"));
            }
            path.has_current_point = true;
            path.has_subpath_start = true;
            vec![
                (values[0], values[1]),
                (values[0], y1),
                (x1, values[1]),
                (x1, y1),
            ]
        }
        "h" => {
            require_operands(operation, 0, page_index)?;
            if !path.has_current_point || !path.has_subpath_start {
                return Err(unsupported(
                    page_index,
                    "h appears before a path subpath start",
                ));
            }
            return Ok(None);
        }
        _ => {
            return Err(unsupported(
                page_index,
                format!(
                    "unexpected path construction operator {}",
                    operation.operator
                ),
            ));
        }
    };
    transformed_points_box(ctm, &points, page_index).map(Some)
}

fn require_path_current_point(path: &PathGeometry, page_index: u32, operator: &str) -> Result<()> {
    if !path.has_current_point {
        return Err(unsupported(
            page_index,
            format!("{operator} appears before a path current point"),
        ));
    }
    Ok(())
}

fn transformed_points_box(
    matrix: Matrix,
    points: &[(f64, f64)],
    page_index: u32,
) -> Result<BoxPts> {
    if !matrix.is_finite()
        || points
            .iter()
            .flat_map(|(x, y)| [x, y])
            .any(|value| !value.is_finite())
    {
        return Err(unsupported(
            page_index,
            "path bounds contain non-finite values",
        ));
    }
    let transformed: Vec<_> = points.iter().map(|(x, y)| matrix.point(*x, *y)).collect();
    let bounds = BoxPts {
        left: (transformed
            .iter()
            .map(|point| point.0)
            .fold(f64::INFINITY, f64::min)
            - BBOX_MARGIN_PT) as f32,
        right: (transformed
            .iter()
            .map(|point| point.0)
            .fold(f64::NEG_INFINITY, f64::max)
            + BBOX_MARGIN_PT) as f32,
        bottom: (transformed
            .iter()
            .map(|point| point.1)
            .fold(f64::INFINITY, f64::min)
            - BBOX_MARGIN_PT) as f32,
        top: (transformed
            .iter()
            .map(|point| point.1)
            .fold(f64::NEG_INFINITY, f64::max)
            + BBOX_MARGIN_PT) as f32,
    };
    if ![bounds.left, bounds.right, bounds.bottom, bounds.top]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err(unsupported(
            page_index,
            "transformed path bounds exceed supported precision",
        ));
    }
    Ok(bounds)
}

/// The objects of an image: itself and its masks.
pub(crate) fn image_objects(
    document: &Document,
    image_id: ObjectId,
    page_index: u32,
) -> Result<BTreeSet<ObjectId>> {
    let stream = document
        .get_object(image_id)
        .and_then(Object::as_stream)
        .map_err(|_| unsupported(page_index, "image XObject is not a stream"))?;
    let mut ids = BTreeSet::from([image_id]);
    for key in [b"SMask".as_slice(), b"Mask"] {
        let Ok(mask) = stream.dict.get(key) else {
            continue;
        };
        if let Object::Reference(mask_id) = mask {
            deref(document, mask)?.as_stream().map_err(|_| {
                unsupported(
                    page_index,
                    format!(
                        "image /{} reference is not a stream",
                        String::from_utf8_lossy(key)
                    ),
                )
            })?;
            ids.insert(*mask_id);
        } else if key == b"SMask"
            && !matches!(deref(document, mask)?, Object::Name(value) if value == b"None")
        {
            return Err(unsupported(
                page_index,
                "image /SMask is neither an indirect stream nor /None",
            ));
        } else if key == b"Mask" && !matches!(deref(document, mask)?, Object::Array(_)) {
            return Err(unsupported(
                page_index,
                "image /Mask is neither an indirect stream nor a color-key array",
            ));
        }
    }
    Ok(ids)
}

pub(crate) fn validate_pattern_color_operation(
    document: &Document,
    operation: &Operation,
    page_index: u32,
) -> Result<()> {
    if operation.operands.is_empty() {
        return Err(unsupported(
            page_index,
            format!("{} has no color operands", operation.operator),
        ));
    }
    for operand in &operation.operands {
        match deref(document, operand)? {
            Object::Integer(_) | Object::Real(_) => {}
            Object::Name(_) => {
                return Err(unsupported(
                    page_index,
                    "tiling or shading pattern color operations are outside the safe redaction envelope",
                ));
            }
            _ => {
                return Err(unsupported(
                    page_index,
                    format!(
                        "{} contains a non-numeric color operand",
                        operation.operator
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn parse_font(
    document: &Document,
    object: &Object,
    page_index: u32,
) -> Result<FontMetrics> {
    let dict = deref(document, object)?
        .as_dict()
        .map_err(|_| unsupported(page_index, "font resource is not a dictionary"))?;
    let subtype = dict
        .get(b"Subtype")
        .map_err(|_| unsupported(page_index, "font has no /Subtype"))?;
    let subtype = deref(document, subtype)?
        .as_name()
        .map_err(|_| unsupported(page_index, "font /Subtype is not a name"))?;
    match subtype {
        b"Type3" => parse_type3_font(document, dict, page_index),
        b"Type0" => parse_cid_font(document, dict, page_index),
        b"Type1" | b"TrueType" | b"MMType1" => parse_simple_font(document, dict, page_index),
        other => Err(unsupported(
            page_index,
            format!(
                "font subtype /{} is unsupported",
                String::from_utf8_lossy(other)
            ),
        )),
    }
}

fn parse_type3_font(
    document: &Document,
    dict: &Dictionary,
    page_index: u32,
) -> Result<FontMetrics> {
    let matrix_values = dict
        .get(b"FontMatrix")
        .map_err(|_| unsupported(page_index, "Type3 font has no /FontMatrix"))?;
    let matrix_values = deref(document, matrix_values)?
        .as_array()
        .map_err(|_| unsupported(page_index, "Type3 /FontMatrix is not an array"))?;
    let values = number_array::<6>(document, matrix_values, page_index, "Type3 /FontMatrix")?;
    let matrix = Matrix {
        a: values[0],
        b: values[1],
        c: values[2],
        d: values[3],
        e: values[4],
        f: values[5],
    };
    if !matrix.is_finite() || matrix.a <= 0.0 || matrix.b.abs() > 1e-9 {
        return Err(unsupported(
            page_index,
            "Type3 /FontMatrix has unsupported vertical or non-positive text advance",
        ));
    }

    let font_bbox = dict
        .get(b"FontBBox")
        .map_err(|_| unsupported(page_index, "Type3 font has no /FontBBox"))?;
    let font_bbox = deref(document, font_bbox)?
        .as_array()
        .map_err(|_| unsupported(page_index, "Type3 /FontBBox is not an array"))?;
    let font_bbox = number_array::<4>(document, font_bbox, page_index, "Type3 /FontBBox")?;
    let mut extents = type3_metric_box(matrix, font_bbox, page_index)?;

    let first = dict
        .get(b"FirstChar")
        .map_err(|_| unsupported(page_index, "Type3 font has no /FirstChar"))?;
    let first = deref(document, first)?
        .as_i64()
        .map_err(|_| unsupported(page_index, "Type3 /FirstChar is not an integer"))?;
    let last = dict
        .get(b"LastChar")
        .map_err(|_| unsupported(page_index, "Type3 font has no /LastChar"))?;
    let last = deref(document, last)?
        .as_i64()
        .map_err(|_| unsupported(page_index, "Type3 /LastChar is not an integer"))?;
    if !(0..=255).contains(&first) || !(first..=255).contains(&last) {
        return Err(unsupported(page_index, "Type3 character range is invalid"));
    }
    let width_objects = dict
        .get(b"Widths")
        .map_err(|_| unsupported(page_index, "Type3 font has no /Widths"))?;
    let width_objects = deref(document, width_objects)?
        .as_array()
        .map_err(|_| unsupported(page_index, "Type3 /Widths is not an array"))?;
    let expected_widths = usize::try_from(last - first + 1)
        .map_err(|_| unsupported(page_index, "Type3 /Widths length overflowed"))?;
    if width_objects.len() != expected_widths {
        return Err(unsupported(
            page_index,
            "Type3 /Widths length does not match /FirstChar../LastChar",
        ));
    }
    let mut raw_widths = Box::new([None; 256]);
    let mut widths = Box::new([None; 256]);
    for (offset, object) in width_objects.iter().enumerate() {
        let code = usize::try_from(first)
            .ok()
            .and_then(|first| first.checked_add(offset))
            .ok_or_else(|| unsupported(page_index, "Type3 character code overflowed"))?;
        let raw = number(document, object, page_index, "Type3 width")?;
        raw_widths[code] = Some(raw);
        widths[code] = Some(raw * matrix.a * 1000.0);
    }

    // The code -> glyph-name map: a named base encoding (bare or via /BaseEncoding),
    // then any /Differences layered on top. A Differences-only /Encoding dictionary
    // stays valid, which is the shape most Type 3 producers emit.
    let encoding = dict
        .get(b"Encoding")
        .map_err(|_| unsupported(page_index, "Type3 font has no /Encoding"))?;
    let encoding = deref(document, encoding)?;
    let mut glyph_names: Vec<Option<Vec<u8>>> = vec![None; 256];
    let mut apply_base_encoding = |name: &[u8]| -> Result<()> {
        if !is_known_base_encoding(name) {
            return Err(unsupported(
                page_index,
                format!(
                    "Type3 /Encoding /{} is not a supported base encoding",
                    String::from_utf8_lossy(name)
                ),
            ));
        }
        for code in 0u16..256 {
            let code = code as u8;
            if let Some(glyph) = base_encoding_glyph_name(name, code) {
                glyph_names[usize::from(code)] = Some(glyph.as_bytes().to_vec());
            }
        }
        Ok(())
    };
    let differences = match encoding {
        Object::Name(name) => {
            apply_base_encoding(name)?;
            None
        }
        Object::Dictionary(encoding) => {
            if let Ok(base) = encoding.get(b"BaseEncoding") {
                let base = deref(document, base)?
                    .as_name()
                    .map_err(|_| unsupported(page_index, "Type3 /BaseEncoding is not a name"))?
                    .to_vec();
                apply_base_encoding(&base)?;
            }
            match encoding.get(b"Differences") {
                Ok(differences) => Some(
                    deref(document, differences)?
                        .as_array()
                        .map_err(|_| unsupported(page_index, "Type3 /Differences is not an array"))?
                        .clone(),
                ),
                Err(_) => None,
            }
        }
        _ => {
            return Err(unsupported(
                page_index,
                "Type3 /Encoding is neither a name nor a dictionary",
            ));
        }
    };
    if let Some(differences) = &differences {
        let mut next_code: Option<i64> = None;
        for item in differences {
            match deref(document, item)? {
                Object::Integer(code) => {
                    if !(0..=255).contains(code) {
                        return Err(unsupported(
                            page_index,
                            "Type3 /Differences code is invalid",
                        ));
                    }
                    next_code = Some(*code);
                }
                Object::Name(name) => {
                    let code = next_code.ok_or_else(|| {
                        unsupported(page_index, "Type3 /Differences starts with a glyph name")
                    })?;
                    if code > 255 {
                        return Err(unsupported(
                            page_index,
                            "Type3 /Differences exceeds code 255",
                        ));
                    }
                    glyph_names[code as usize] = Some(name.clone());
                    next_code = Some(code + 1);
                }
                _ => {
                    return Err(unsupported(
                        page_index,
                        "Type3 /Differences contains an invalid object",
                    ));
                }
            }
        }
    }
    if differences.is_none()
        && !matches!(encoding, Object::Name(_))
        && glyph_names.iter().all(Option::is_none)
    {
        return Err(unsupported(
            page_index,
            "Type3 /Encoding has neither a base encoding nor /Differences",
        ));
    }

    let charprocs = dict
        .get(b"CharProcs")
        .map_err(|_| unsupported(page_index, "Type3 font has no /CharProcs"))?;
    let charprocs = deref(document, charprocs)?
        .as_dict()
        .map_err(|_| unsupported(page_index, "Type3 /CharProcs is not a dictionary"))?;
    let resources = dict.get(b"Resources").ok();
    let resources = resources.and_then(|own| deref(document, own).ok()?.as_dict().ok());
    let mut valid_codes = Box::new([false; 256]);
    let mut glyph_boxes: Box<[Option<[f64; 4]>; 256]> = Box::new([None; 256]);
    let mut parsed_charprocs = BTreeMap::<Vec<u8>, (Option<[f64; 4]>, f64)>::new();
    for code in 0usize..256 {
        let Some(name) = glyph_names[code].clone() else {
            continue;
        };
        // A base encoding names every ASCII code, but a Type 3 font only draws the
        // subset it declares. Codes without a width or a CharProc simply stay invalid;
        // text that uses one still refuses typed at show time.
        let Some(raw_width) = raw_widths[code] else {
            continue;
        };
        if !charprocs.has(&name) {
            continue;
        }
        let (glyph_bbox, glyph_width) = if let Some(metrics) = parsed_charprocs.get(&name) {
            *metrics
        } else {
            let charproc = charprocs
                .get(&name)
                .map_err(|_| unsupported(page_index, "Type3 CharProc disappeared"))?;
            let charproc = deref(document, charproc)?
                .as_stream()
                .map_err(|_| unsupported(page_index, "Type3 CharProc is not a stream"))?;
            let bytes = strict_stream_content(
                charproc,
                page_index,
                "Type3 CharProc",
                MAX_DECODED_CONTENT_BYTES,
            )?;
            let metrics = parse_type3_glyph_prefix(&bytes, page_index)?;
            decode_content_strict(
                &bytes[metrics.body..],
                page_index,
                "Type3 CharProc content stream",
            )?;
            if metrics.vertical_displacement.abs() > 1e-9 {
                return Err(unsupported(
                    page_index,
                    "Type3 CharProc declares a vertical displacement",
                ));
            }
            let bounds = match metrics.bbox {
                Some(bounds) => Some(bounds),
                None => match redact_fonts::painted_box(document, &bytes, resources) {
                    Ok(Some(bounds)) => Some(bounds),
                    Ok(None) => Some([0.0; 4]),
                    Err(_) => None,
                },
            };
            let parsed = (bounds, metrics.width);
            parsed_charprocs.insert(name.clone(), parsed);
            parsed
        };
        // `/Widths` moves the pen. Ghostscript rounds it, which is far less than one
        // sees; Chrome gives every unused code the glyph `g0` and no width. Text that
        // uses such a code still refuses typed at show time.
        let difference = (glyph_width - raw_width).abs();
        if difference > 0.01 && difference * matrix.a.hypot(matrix.b) > 0.005 {
            continue;
        }
        // A blank glyph has an empty box; its pen cell stands for it.
        if glyph_bbox.is_some_and(|b| b[0] == b[2] || b[1] == b[3]) {
            valid_codes[code] = true;
            continue;
        }
        // `d0` does not say where the glyph is, so what it paints does. Where that
        // is not clear, the box of the font holds it.
        let metric_box = glyph_bbox.unwrap_or(font_bbox);
        let transformed = type3_metric_box(matrix, metric_box, page_index)?;
        // The /FontMatrix can translate and scale the glyph away from the pen origin,
        // so the advance cell alone does not describe where a Type 3 glyph is painted.
        // Record the transformed box per code and let intersection use it.
        glyph_boxes[code] = Some([
            f64::from(transformed.left),
            f64::from(transformed.bottom),
            f64::from(transformed.right),
            f64::from(transformed.top),
        ]);
        extents = union_box(extents, transformed);
        valid_codes[code] = true;
    }

    Ok(FontMetrics {
        widths: FontWidths::Simple {
            widths,
            missing: None,
            standard: None,
            valid_codes: Some(valid_codes),
        },
        ascent: f64::from(extents.top),
        descent: f64::from(extents.bottom),
        glyph_boxes: Some(glyph_boxes),
        letter_tops: BTreeMap::new(),
        cid_glyph_boxes: BTreeMap::new(),
        is_standard: false,
    })
}

/// Glyph names for codes 32..=126, shared by the standard Latin text encodings.
const ASCII_GLYPH_NAMES: [&str; 95] = [
    "space",
    "exclam",
    "quotedbl",
    "numbersign",
    "dollar",
    "percent",
    "ampersand",
    "quotesingle",
    "parenleft",
    "parenright",
    "asterisk",
    "plus",
    "comma",
    "hyphen",
    "period",
    "slash",
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "colon",
    "semicolon",
    "less",
    "equal",
    "greater",
    "question",
    "at",
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "bracketleft",
    "backslash",
    "bracketright",
    "asciicircum",
    "underscore",
    "grave",
    "a",
    "b",
    "c",
    "d",
    "e",
    "f",
    "g",
    "h",
    "i",
    "j",
    "k",
    "l",
    "m",
    "n",
    "o",
    "p",
    "q",
    "r",
    "s",
    "t",
    "u",
    "v",
    "w",
    "x",
    "y",
    "z",
    "braceleft",
    "bar",
    "braceright",
    "asciitilde",
];

/// The code -> glyph-name mapping of a named base encoding.
///
/// Only the printable ASCII range is modelled. A code outside it resolves to `None`,
/// which leaves the code invalid: text that actually uses it then refuses typed rather
/// than being redacted against a guessed glyph.
pub(crate) fn base_encoding_glyph_name(encoding: &[u8], code: u8) -> Option<&'static str> {
    if !(32..=126).contains(&code) {
        return None;
    }
    let name = ASCII_GLYPH_NAMES[usize::from(code) - 32];
    // StandardEncoding is the only one of the three that spells the two quote codes
    // as quoteright/quoteleft rather than quotesingle/grave.
    Some(match (encoding, code) {
        (b"StandardEncoding", 39) => "quoteright",
        (b"StandardEncoding", 96) => "quoteleft",
        _ => name,
    })
}

pub(crate) fn is_known_base_encoding(name: &[u8]) -> bool {
    matches!(
        name,
        b"StandardEncoding" | b"WinAnsiEncoding" | b"MacRomanEncoding"
    )
}

// ---------------------------------------------------------------------------
// Glyph text for the hidden-copy re-check
// ---------------------------------------------------------------------------
//
// Redaction removes glyphs by geometry; to search the rest of the file for a
// copy of what it removed, it also needs the text those glyphs stand for. That
// text comes from the font: an embedded or predefined CMap's Unicode mapping, a
// `/ToUnicode` CMap, or the simple-font encoding and glyph names. All of it is
// best effort and never refuses a file: a code with no known text just ends
// the redacted run it would have joined.

/// Windows-1252 code points 0x80..=0x9F with their glyph names.
const CP1252_HIGH: [Option<(char, &str)>; 32] = [
    Some(('\u{20AC}', "Euro")),
    None,
    Some(('\u{201A}', "quotesinglbase")),
    Some(('\u{0192}', "florin")),
    Some(('\u{201E}', "quotedblbase")),
    Some(('\u{2026}', "ellipsis")),
    Some(('\u{2020}', "dagger")),
    Some(('\u{2021}', "daggerdbl")),
    Some(('\u{02C6}', "circumflex")),
    Some(('\u{2030}', "perthousand")),
    Some(('\u{0160}', "Scaron")),
    Some(('\u{2039}', "guilsinglleft")),
    Some(('\u{0152}', "OE")),
    None,
    Some(('\u{017D}', "Zcaron")),
    None,
    None,
    Some(('\u{2018}', "quoteleft")),
    Some(('\u{2019}', "quoteright")),
    Some(('\u{201C}', "quotedblleft")),
    Some(('\u{201D}', "quotedblright")),
    Some(('\u{2022}', "bullet")),
    Some(('\u{2013}', "endash")),
    Some(('\u{2014}', "emdash")),
    Some(('\u{02DC}', "tilde")),
    Some(('\u{2122}', "trademark")),
    Some(('\u{0161}', "scaron")),
    Some(('\u{203A}', "guilsinglright")),
    Some(('\u{0153}', "oe")),
    None,
    Some(('\u{017E}', "zcaron")),
    Some(('\u{0178}', "Ydieresis")),
];

/// Glyph names of U+00A0..=U+00FF.
const LATIN1_GLYPH_NAMES: [&str; 96] = [
    "nbspace",
    "exclamdown",
    "cent",
    "sterling",
    "currency",
    "yen",
    "brokenbar",
    "section",
    "dieresis",
    "copyright",
    "ordfeminine",
    "guillemotleft",
    "logicalnot",
    "sfthyphen",
    "registered",
    "macron",
    "degree",
    "plusminus",
    "twosuperior",
    "threesuperior",
    "acute",
    "mu",
    "paragraph",
    "periodcentered",
    "cedilla",
    "onesuperior",
    "ordmasculine",
    "guillemotright",
    "onequarter",
    "onehalf",
    "threequarters",
    "questiondown",
    "Agrave",
    "Aacute",
    "Acircumflex",
    "Atilde",
    "Adieresis",
    "Aring",
    "AE",
    "Ccedilla",
    "Egrave",
    "Eacute",
    "Ecircumflex",
    "Edieresis",
    "Igrave",
    "Iacute",
    "Icircumflex",
    "Idieresis",
    "Eth",
    "Ntilde",
    "Ograve",
    "Oacute",
    "Ocircumflex",
    "Otilde",
    "Odieresis",
    "multiply",
    "Oslash",
    "Ugrave",
    "Uacute",
    "Ucircumflex",
    "Udieresis",
    "Yacute",
    "Thorn",
    "germandbls",
    "agrave",
    "aacute",
    "acircumflex",
    "atilde",
    "adieresis",
    "aring",
    "ae",
    "ccedilla",
    "egrave",
    "eacute",
    "ecircumflex",
    "edieresis",
    "igrave",
    "iacute",
    "icircumflex",
    "idieresis",
    "eth",
    "ntilde",
    "ograve",
    "oacute",
    "ocircumflex",
    "otilde",
    "odieresis",
    "divide",
    "oslash",
    "ugrave",
    "uacute",
    "ucircumflex",
    "udieresis",
    "yacute",
    "thorn",
    "ydieresis",
];

/// The code-to-text map of one font, for spelling out redacted glyphs.
pub(crate) fn glyph_text_map(
    document: &Document,
    font: &Object,
    metrics: &FontMetrics,
) -> BTreeMap<CodeKey, String> {
    if let FontWidths::Cid {
        encoding: CidCodeMap::Embedded(cmap),
        ..
    } = &metrics.widths
    {
        return cmap
            .unicode_map
            .iter()
            .filter_map(|(key, units)| Some((*key, String::from_utf16(units).ok()?)))
            .collect();
    }
    let Some(dict) = deref(document, font)
        .ok()
        .and_then(|object| object.as_dict().ok())
    else {
        return BTreeMap::new();
    };
    let mut map = match metrics.widths {
        FontWidths::Simple { .. } => simple_font_text(document, dict),
        FontWidths::Cid { .. } => BTreeMap::new(),
    };
    map.extend(lenient_to_unicode(document, dict));
    map
}

/// Text of a simple font's one-byte codes from its encoding and glyph names.
pub(crate) fn simple_font_text(
    document: &Document,
    dict: &Dictionary,
) -> BTreeMap<CodeKey, String> {
    fn name_value<'a>(document: &'a Document, object: &'a Object) -> Option<&'a [u8]> {
        deref(document, object).ok()?.as_name().ok()
    }
    let name_of = |object| name_value(document, object);
    let type3 = dict.get(b"Subtype").ok().and_then(name_of) == Some(b"Type3".as_slice());
    let encoding = dict
        .get(b"Encoding")
        .ok()
        .and_then(|object| deref(document, object).ok());
    let mut map = BTreeMap::new();
    let mut add = |code: u8, text: String| {
        let key = CodeKey {
            len: 1,
            value: u32::from(code),
        };
        map.insert(key, text);
    };
    let (mut base, differences) = match encoding {
        Some(Object::Name(name)) => (Some(name.as_slice()), None),
        Some(Object::Dictionary(encoding)) => (
            encoding.get(b"BaseEncoding").ok().and_then(name_of),
            encoding
                .get(b"Differences")
                .ok()
                .and_then(|object| deref(document, object).ok())
                .and_then(|object| object.as_array().ok()),
        ),
        _ => (None, None),
    };
    if let Some(names) = crate::redact_fonts::built_in_glyph_names(document, dict) {
        for (code, name) in names {
            if let Some(text) = glyph_name_text(&name) {
                add(code, text);
            }
        }
    } else if base.is_none() && !type3 {
        // Without an encoding a Latin text font uses StandardEncoding; the
        // symbol fonts' built-in encodings are not text.
        let symbolic = dict
            .get(b"BaseFont")
            .ok()
            .and_then(name_of)
            .is_some_and(|name| {
                name.windows(6).any(|window| window == b"Symbol")
                    || name.windows(8).any(|window| window == b"Dingbats")
            });
        if !symbolic {
            base = Some(b"StandardEncoding".as_slice());
        }
    }
    if let Some(base) = base {
        for code in 0..=255u8 {
            let named = || glyph_name_text(encoding_glyph_name(base, code)?.as_bytes());
            let text = base_encoding_char(base, code).map(String::from);
            if let Some(text) = text.or_else(named) {
                add(code, text);
            }
        }
    }
    if let Some(differences) = differences {
        let mut next: Option<u32> = None;
        for item in differences.iter().take(512) {
            match deref(document, item) {
                Ok(Object::Integer(code)) => {
                    next = u32::try_from(*code).ok().filter(|code| *code <= 255);
                }
                Ok(Object::Name(glyph)) => {
                    let Some(code) = next else {
                        continue;
                    };
                    let key = CodeKey {
                        len: 1,
                        value: code,
                    };
                    match glyph_name_text(glyph) {
                        Some(text) => {
                            map.insert(key, text);
                        }
                        None => {
                            map.remove(&key);
                        }
                    }
                    next = (code < 255).then_some(code + 1);
                }
                _ => next = None,
            }
        }
    }
    map
}

/// The character a base encoding assigns to `code`, where it is text.
pub(crate) fn base_encoding_char(encoding: &[u8], code: u8) -> Option<char> {
    match (encoding, code) {
        (b"StandardEncoding", 39) => Some('\u{2019}'),
        (b"StandardEncoding", 96) => Some('\u{2018}'),
        (b"StandardEncoding" | b"WinAnsiEncoding" | b"MacRomanEncoding", 32..=126) => {
            Some(char::from(code))
        }
        (b"WinAnsiEncoding", 0x80..=0x9F) => {
            CP1252_HIGH[usize::from(code - 0x80)].map(|(character, _)| character)
        }
        (b"WinAnsiEncoding", 0xA0) => Some(' '),
        (b"WinAnsiEncoding", 0xAD) => Some('-'),
        (b"WinAnsiEncoding", 0xA1..=0xFF) => Some(char::from(code)),
        _ => None,
    }
}

/// The text a glyph name stands for: the names of common Latin, Greek, Cyrillic
/// and mathematical fonts, ligatures, `uniXXXX` and `uXXXX` forms, with
/// `.suffix` variants and `a_b` ligature spellings resolved.
pub(crate) fn glyph_name_text(name: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(name).ok()?;
    let base = name.split('.').next().unwrap_or(name);
    if base.is_empty() {
        return None;
    }
    base.split('_').map(glyph_component_text).collect()
}

fn glyph_component_text(name: &str) -> Option<String> {
    if let Some(index) = ASCII_GLYPH_NAMES.iter().position(|glyph| *glyph == name) {
        return u8::try_from(index + 32)
            .ok()
            .map(|code| char::from(code).to_string());
    }
    let special = match name {
        "quoteright" => Some("\u{2019}"),
        "quoteleft" => Some("\u{2018}"),
        "fi" | "f_i" => Some("fi"),
        "fl" | "f_l" => Some("fl"),
        "ff" => Some("ff"),
        "ffi" => Some("ffi"),
        "ffl" => Some("ffl"),
        "minus" => Some("\u{2212}"),
        "nonbreakingspace" => Some(" "),
        "dotlessi" => Some("\u{0131}"),
        "Lslash" => Some("\u{0141}"),
        "lslash" => Some("\u{0142}"),
        "fraction" => Some("\u{2044}"),
        _ => None,
    };
    if let Some(special) = special {
        return Some(special.to_string());
    }
    if let Some(index) = LATIN1_GLYPH_NAMES.iter().position(|glyph| *glyph == name) {
        return u32::try_from(index)
            .ok()
            .and_then(|index| char::from_u32(0xA0 + index))
            .map(String::from);
    }
    if let Some((character, _)) = CP1252_HIGH
        .iter()
        .flatten()
        .find(|(_, glyph)| *glyph == name)
    {
        return Some(character.to_string());
    }
    let hex_value = |digits: &str| {
        (digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| u32::from_str_radix(digits, 16).ok())
            .flatten()
    };
    if let Some(digits) = name.strip_prefix("uni")
        && !digits.is_empty()
        && digits.len().is_multiple_of(4)
    {
        return (0..digits.len())
            .step_by(4)
            .map(|start| {
                hex_value(digits.get(start..start + 4)?)
                    .filter(|value| !(0xD800..=0xDFFF).contains(value))
                    .and_then(char::from_u32)
            })
            .collect();
    }
    if let Some(digits) = name.strip_prefix('u')
        && (4..=6).contains(&digits.len())
        && let Some(value) = hex_value(digits)
    {
        return char::from_u32(value).map(String::from);
    }
    listed_character(name).map(String::from)
}

/// A font's `/ToUnicode` CMap read leniently: entries that do not parse are
/// skipped, and a CMap that cannot be read gives an empty map.
pub(crate) fn lenient_to_unicode(
    document: &Document,
    dict: &Dictionary,
) -> BTreeMap<CodeKey, String> {
    let mut map = BTreeMap::new();
    let Some(stream) = dict
        .get(b"ToUnicode")
        .ok()
        .and_then(|object| deref(document, object).ok())
        .and_then(|object| object.as_stream().ok())
    else {
        return map;
    };
    let Ok(bytes) = crate::prune::decode_bounded(document, stream, crate::prune::Leftovers::Skip)
    else {
        return map;
    };
    let Ok(tokens) = tokenize_cmap(&lenient_cmap_bytes(&bytes), 0) else {
        return map;
    };
    let code = |token: &CMapToken| match token {
        CMapToken::Hex(bytes) if (1..=4).contains(&bytes.len()) => Some(CodeKey {
            len: bytes.len() as u8,
            value: code_value(bytes),
        }),
        _ => None,
    };
    let text = |token: &CMapToken| match token {
        CMapToken::Hex(bytes) => utf16_text(bytes),
        _ => None,
    };
    // The first code, how many follow it and where the text of the first is.
    let mut ranges: Vec<(CodeKey, u32, usize)> = Vec::new();
    let mut index = 0usize;
    while index < tokens.len() {
        match token_word(&tokens[index]) {
            Some(b"beginbfchar") => {
                index += 1;
                while index + 1 < tokens.len() && token_word(&tokens[index]) != Some(b"endbfchar") {
                    ranges.extend(code(&tokens[index]).map(|code| (code, 1, index + 1)));
                    index += 2;
                }
            }
            Some(b"beginbfrange") => {
                index += 1;
                while index + 2 < tokens.len() && token_word(&tokens[index]) != Some(b"endbfrange")
                {
                    let (Some(start), Some(end)) = (code(&tokens[index]), code(&tokens[index + 1]))
                    else {
                        index += 1;
                        continue;
                    };
                    index += 2;
                    if start.len == end.len && end.value >= start.value {
                        let count = (end.value - start.value).min(MAX_GLYPH_TEXT_ENTRIES as u32);
                        ranges.push((start, count + 1, index));
                    }
                    if matches!(tokens[index], CMapToken::ArrayStart) {
                        let rest = tokens[index..].iter();
                        index += rest
                            .take_while(|token| !matches!(token, CMapToken::ArrayEnd))
                            .count();
                    }
                    index += 1;
                }
            }
            _ => {}
        }
        index += 1;
    }
    // The last text of a code counts, as in viewers. Ghostscript lists some
    // codes in a range that is too long before it lists them right.
    for (start, count, place) in ranges.into_iter().rev() {
        let key = |offset| CodeKey {
            value: start.value + offset,
            ..start
        };
        match &tokens[place] {
            CMapToken::Hex(first) => {
                let listed = map.range(start..=key(count - 1));
                let listed: Vec<u32> = listed.map(|(code, _)| code.value).collect();
                let mut listed = listed.into_iter().peekable();
                for offset in 0..count {
                    if map.len() >= MAX_GLYPH_TEXT_ENTRIES {
                        return map;
                    }
                    if listed.next_if_eq(&key(offset).value).is_some() {
                        continue;
                    }
                    let text = match offset {
                        0 => utf16_text(first),
                        _ => increment_big_endian(first, offset as usize, 0)
                            .ok()
                            .and_then(|bytes| utf16_text(&bytes)),
                    };
                    if let Some(text) = text {
                        map.insert(key(offset), text);
                    }
                }
            }
            CMapToken::ArrayStart => {
                let texts = tokens[place + 1..].iter();
                let texts = texts.take_while(|token| !matches!(token, CMapToken::ArrayEnd));
                for (offset, token) in (0..count).zip(texts) {
                    if let Some(text) = text(token) {
                        map.entry(key(offset)).or_insert(text);
                    }
                }
            }
            _ => {}
        }
    }
    map
}

/// A copy of CMap bytes that the shared CMap tokenizer reads without
/// stumbling: dictionary brackets, literal strings and comments, which a
/// ToUnicode CMap uses only in its header, become spaces; hex strings are kept.
fn lenient_cmap_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        let next = bytes.get(index + 1).copied();
        match bytes[index] {
            b'<' if next == Some(b'<') => {
                out.extend_from_slice(b"  ");
                index += 2;
            }
            b'>' if next == Some(b'>') => {
                out.extend_from_slice(b"  ");
                index += 2;
            }
            b'<' => {
                let end = bytes[index..]
                    .iter()
                    .position(|byte| *byte == b'>')
                    .map_or(bytes.len(), |relative| index + relative + 1);
                out.extend_from_slice(&bytes[index..end]);
                index = end;
            }
            b'(' => {
                let mut depth = 0usize;
                while index < bytes.len() {
                    match bytes[index] {
                        b'\\' => index += 1,
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    index += 1;
                }
                out.push(b' ');
                index += 1;
            }
            b'%' => {
                while index < bytes.len() && !matches!(bytes[index], b'\r' | b'\n') {
                    index += 1;
                }
                out.push(b'\n');
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    out
}

/// UTF-16BE CMap destination bytes as text, if they are short valid UTF-16.
fn utf16_text(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(2) || bytes.len() > 128 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16(&units)
        .ok()
        .filter(|text| !text.is_empty())
}

/// The metrics a Type 3 CharProc declares in its mandatory leading operator.
///
/// `d1` declares the advance *and* a glyph bounding box; `d0` declares only the
/// advance and explicitly leaves the shape unbounded, so the caller must fall back to
/// the font's `/FontBBox` for a conservative extent.
pub(crate) struct Type3GlyphMetrics {
    pub(crate) width: f64,
    vertical_displacement: f64,
    pub(crate) bbox: Option<[f64; 4]>,
    /// Where the drawing starts, right after `d0` or `d1`.
    body: usize,
}

/// Where the drawing of a Type 3 CharProc starts, after its metrics.
pub(crate) fn type3_body(bytes: &[u8], page_index: u32) -> Result<usize> {
    parse_type3_glyph_prefix(bytes, page_index).map(|metrics| metrics.body)
}

pub(crate) fn parse_type3_glyph_prefix(bytes: &[u8], page_index: u32) -> Result<Type3GlyphMetrics> {
    let mut tokens: Vec<&[u8]> = Vec::with_capacity(7);
    let mut offset = 0usize;
    while tokens.len() < 7 {
        offset = skip_content_space_and_comments(bytes, offset);
        if offset >= bytes.len() {
            return Err(unsupported(
                page_index,
                "Type3 CharProc ends before its required leading d0/d1 operator",
            ));
        }
        let end = skip_regular(bytes, offset);
        if end == offset {
            return Err(unsupported(
                page_index,
                "Type3 CharProc glyph metrics contain a delimiter",
            ));
        }
        tokens.push(&bytes[offset..end]);
        offset = end;
        // `wx wy d0` is complete after three tokens; `d1` needs the four bbox numbers.
        if tokens.len() == 3 && tokens[2] == b"d0" {
            let width = parse_type3_number(tokens[0], page_index)?;
            let vertical_displacement = parse_type3_number(tokens[1], page_index)?;
            return Ok(Type3GlyphMetrics {
                width,
                vertical_displacement,
                bbox: None,
                body: offset,
            });
        }
    }
    if tokens[6] != b"d1" {
        return Err(unsupported(
            page_index,
            "Type3 CharProc does not begin with `wx wy d0` or six numbers and d1",
        ));
    }
    let mut values = [0.0; 6];
    for (index, token) in tokens[..6].iter().enumerate() {
        values[index] = parse_type3_number(token, page_index)?;
    }
    Ok(Type3GlyphMetrics {
        width: values[0],
        vertical_displacement: values[1],
        bbox: Some([values[2], values[3], values[4], values[5]]),
        body: offset,
    })
}

fn parse_type3_number(token: &[u8], page_index: u32) -> Result<f64> {
    let text = std::str::from_utf8(token)
        .map_err(|_| unsupported(page_index, "Type3 CharProc metric is not ASCII"))?;
    let value = text
        .parse::<f64>()
        .map_err(|_| unsupported(page_index, "Type3 CharProc has an invalid metric number"))?;
    if !value.is_finite() {
        return Err(unsupported(
            page_index,
            "Type3 CharProc has a non-finite metric number",
        ));
    }
    Ok(value)
}

fn type3_metric_box(matrix: Matrix, values: [f64; 4], page_index: u32) -> Result<BoxPts> {
    if !values.iter().all(|value| value.is_finite()) {
        return Err(unsupported(page_index, "Type3 metric box is non-finite"));
    }
    let points = [
        matrix.point(values[0], values[1]),
        matrix.point(values[0], values[3]),
        matrix.point(values[2], values[1]),
        matrix.point(values[2], values[3]),
    ];
    let bounds = BoxPts {
        left: (points
            .iter()
            .map(|point| point.0)
            .fold(f64::INFINITY, f64::min)
            * 1000.0) as f32,
        right: (points
            .iter()
            .map(|point| point.0)
            .fold(f64::NEG_INFINITY, f64::max)
            * 1000.0) as f32,
        bottom: (points
            .iter()
            .map(|point| point.1)
            .fold(f64::INFINITY, f64::min)
            * 1000.0) as f32,
        top: (points
            .iter()
            .map(|point| point.1)
            .fold(f64::NEG_INFINITY, f64::max)
            * 1000.0) as f32,
    };
    if !bounds.is_finite_and_nonempty() {
        return Err(unsupported(page_index, "Type3 metric box is degenerate"));
    }
    Ok(bounds)
}

fn parse_simple_font(
    document: &Document,
    dict: &Dictionary,
    page_index: u32,
) -> Result<FontMetrics> {
    let base_name = dict
        .get(b"BaseFont")
        .ok()
        .and_then(|object| deref(document, object).ok())
        .and_then(|object| object.as_name().ok());
    let subset_name = base_name.is_some_and(|name| {
        name.len() > 7 && name[6] == b'+' && name[..6].iter().all(|byte| byte.is_ascii_uppercase())
    });
    let standard_font = base_name.and_then(StandardFont::from_base_name);
    let standard = match (standard_font, dict.get(b"Encoding")) {
        (Some(font), Err(_)) if !subset_name => Some((font, StandardCodeEncoding::Builtin)),
        (Some(font), Ok(object)) if !subset_name => match deref(document, object)? {
            Object::Name(name) if name == b"WinAnsiEncoding" => {
                Some((font, StandardCodeEncoding::WinAnsi))
            }
            Object::Name(name) if name == b"StandardEncoding" => {
                Some((font, StandardCodeEncoding::Builtin))
            }
            _ => None,
        },
        (Some(_), _) | (None, _) => None,
    };
    let descriptor = dict
        .get(b"FontDescriptor")
        .ok()
        .map(|object| deref(document, object))
        .transpose()?
        .map(|object| {
            object
                .as_dict()
                .map_err(|_| unsupported(page_index, "font /FontDescriptor is not a dictionary"))
        })
        .transpose()?;
    let (ascent, descent, _x_min, _x_max) = font_extents(document, descriptor, page_index)?;
    let missing = descriptor
        .and_then(|descriptor| descriptor.get(b"MissingWidth").ok())
        .map(|object| number(document, object, page_index, "FontDescriptor /MissingWidth"))
        .transpose()?;

    let mut widths = Box::new([None; 256]);
    if let Ok(widths_object) = dict.get(b"Widths") {
        let first = dict
            .get(b"FirstChar")
            .map_err(|_| unsupported(page_index, "font with /Widths has no /FirstChar"))?;
        let first = deref(document, first)?
            .as_i64()
            .map_err(|_| unsupported(page_index, "font /FirstChar is not an integer"))?;
        let array = deref(document, widths_object)?
            .as_array()
            .map_err(|_| unsupported(page_index, "font /Widths is not an array"))?;
        for (offset, object) in array.iter().enumerate() {
            let code = first
                + i64::try_from(offset)
                    .map_err(|_| unsupported(page_index, "font /Widths array is too large"))?;
            if !(0..=255).contains(&code) {
                continue;
            }
            widths[code as usize] = Some(number(document, object, page_index, "font width")?);
        }
    } else if standard.is_none() {
        return Err(unsupported(
            page_index,
            "non-standard simple font has no /Widths array",
        ));
    }
    Ok(FontMetrics {
        widths: FontWidths::Simple {
            widths,
            missing,
            standard,
            valid_codes: None,
        },
        ascent,
        descent,
        glyph_boxes: None,
        letter_tops: redact_fonts::letter_tops(document, dict),
        cid_glyph_boxes: BTreeMap::new(),
        is_standard: descriptor.is_none()
            && standard.is_some_and(|(font, _)| {
                !matches!(font, StandardFont::Symbol | StandardFont::ZapfDingbats)
            }),
    })
}

/// The `/Ordering` of a Type0 font's descendant `/CIDSystemInfo`, e.g. `Japan1`.
pub(crate) fn cid_system_ordering(
    document: &Document,
    dict: &Dictionary,
    page_index: u32,
) -> Result<Option<Vec<u8>>> {
    let Ok(descendants) = dict.get(b"DescendantFonts") else {
        return Ok(None);
    };
    let descendants = deref(document, descendants)?
        .as_array()
        .map_err(|_| unsupported(page_index, "Type0 /DescendantFonts is not an array"))?;
    let Some(descendant) = descendants.first() else {
        return Ok(None);
    };
    let descendant = deref(document, descendant)?
        .as_dict()
        .map_err(|_| unsupported(page_index, "Type0 descendant font is not a dictionary"))?;
    let Ok(system_info) = descendant.get(b"CIDSystemInfo") else {
        return Ok(None);
    };
    let system_info = deref(document, system_info)?
        .as_dict()
        .map_err(|_| unsupported(page_index, "/CIDSystemInfo is not a dictionary"))?;
    let Ok(ordering) = system_info.get(b"Ordering") else {
        return Ok(None);
    };
    match deref(document, ordering)? {
        Object::String(bytes, _) => Ok(Some(bytes.clone())),
        _ => Err(unsupported(
            page_index,
            "/CIDSystemInfo /Ordering is not a string",
        )),
    }
}

fn parse_cid_font(document: &Document, dict: &Dictionary, page_index: u32) -> Result<FontMetrics> {
    let encoding = dict
        .get(b"Encoding")
        .map_err(|_| unsupported(page_index, "Type0 font has no /Encoding"))?;
    let mut encoding = match deref(document, encoding)? {
        Object::Name(name) if name == b"Identity-H" => CidCodeMap::IdentityH,
        Object::Name(name) if name == b"Identity-V" => CidCodeMap::IdentityV,
        Object::Name(name) => {
            // A predefined CMap only produces the right CIDs for the character
            // collection it was written against, so refuse rather than map a font's
            // codes through a foreign collection.
            let name = name.clone();
            if let Some((ordering, _)) = predefined_cmap(&name) {
                let declared = cid_system_ordering(document, dict, page_index)?;
                if declared.as_deref() != Some(ordering) {
                    return Err(unsupported(
                        page_index,
                        format!(
                            "predefined Type0 CMap /{} expects the {} character collection",
                            String::from_utf8_lossy(&name),
                            String::from_utf8_lossy(ordering)
                        ),
                    ));
                }
            }
            CidCodeMap::Embedded(load_predefined_cmap(&name, page_index, 0)?)
        }
        Object::Stream(stream) => CidCodeMap::Embedded(parse_encoding_cmap(stream, page_index)?),
        _ => {
            return Err(unsupported(
                page_index,
                "Type0 /Encoding is neither an Identity CMap nor an embedded CMap stream",
            ));
        }
    };
    if let CidCodeMap::Embedded(cmap) = &mut encoding {
        match dict.get(b"ToUnicode") {
            Ok(to_unicode) => {
                let to_unicode = deref(document, to_unicode)?.as_stream().map_err(|_| {
                    unsupported(page_index, "Type0 /ToUnicode is not a CMap stream")
                })?;
                cmap.unicode_map = parse_to_unicode_cmap(to_unicode, &cmap.codespaces, page_index)?;
            }
            // A predefined Unicode-keyed CMap already knows the text behind every code
            // (the code *is* the UTF-16 unit), so it needs no /ToUnicode stream. An
            // embedded CMap carries no such guarantee and still requires one.
            Err(_) if !cmap.unicode_map.is_empty() => {}
            Err(_) => {
                return Err(unsupported(
                    page_index,
                    "embedded Type0 CMap has no /ToUnicode",
                ));
            }
        }
    }
    let descendants = dict
        .get(b"DescendantFonts")
        .map_err(|_| unsupported(page_index, "Type0 font has no /DescendantFonts"))?;
    let descendants = deref(document, descendants)?
        .as_array()
        .map_err(|_| unsupported(page_index, "Type0 /DescendantFonts is not an array"))?;
    if descendants.len() != 1 {
        return Err(unsupported(
            page_index,
            "Type0 font must have exactly one descendant",
        ));
    }
    let descendant = deref(document, &descendants[0])?
        .as_dict()
        .map_err(|_| unsupported(page_index, "CID descendant is not a dictionary"))?;
    let descendant_subtype = descendant
        .get(b"Subtype")
        .map_err(|_| unsupported(page_index, "CID descendant has no /Subtype"))?;
    let descendant_subtype = deref(document, descendant_subtype)?
        .as_name()
        .map_err(|_| unsupported(page_index, "CID descendant /Subtype is not a name"))?;
    if !matches!(descendant_subtype, b"CIDFontType0" | b"CIDFontType2") {
        return Err(unsupported(
            page_index,
            format!(
                "CID descendant subtype /{} is unsupported",
                String::from_utf8_lossy(descendant_subtype)
            ),
        ));
    }
    let descriptor = descendant
        .get(b"FontDescriptor")
        .ok()
        .map(|object| deref(document, object))
        .transpose()?
        .map(|object| {
            object
                .as_dict()
                .map_err(|_| unsupported(page_index, "CID /FontDescriptor is not a dictionary"))
        })
        .transpose()?;
    let (ascent, descent, _x_min, _x_max) = font_extents(document, descriptor, page_index)?;
    let default_width = descendant
        .get(b"DW")
        .map(|object| number(document, object, page_index, "CID /DW"))
        .unwrap_or(Ok(1000.0))?;
    let mut widths = BTreeMap::new();
    if let Ok(object) = descendant.get(b"W") {
        let array = deref(document, object)?
            .as_array()
            .map_err(|_| unsupported(page_index, "CID /W is not an array"))?;
        parse_cid_widths(document, array, &mut widths, page_index)?;
    }
    let default_vertical = if let Ok(object) = descendant.get(b"DW2") {
        let array = deref(document, object)?
            .as_array()
            .map_err(|_| unsupported(page_index, "CID /DW2 is not an array"))?;
        // /DW2 is [v_y, w1y]; the position component is validated but not carried.
        let [_position_y, displacement_y] =
            number_array::<2>(document, array, page_index, "CID /DW2")?;
        VerticalMetric {
            displacement_y,
            position_x: None,
        }
    } else {
        VerticalMetric {
            displacement_y: -1000.0,
            position_x: None,
        }
    };
    let mut vertical_widths = BTreeMap::new();
    if let Ok(object) = descendant.get(b"W2") {
        let array = deref(document, object)?
            .as_array()
            .map_err(|_| unsupported(page_index, "CID /W2 is not an array"))?;
        parse_cid_vertical_widths(document, array, &mut vertical_widths, page_index)?;
    }
    let cid_glyph_boxes = match (descendant_subtype, &encoding) {
        // Vertical writing places letters in another way.
        (_, CidCodeMap::IdentityV) => None,
        (_, CidCodeMap::Embedded(map)) if map.writing_mode == WritingMode::Vertical => None,
        (b"CIDFontType0", _) => cid_cff_boxes(document, descendant),
        (_, _) => cid_true_type_boxes(document, descendant),
    };
    Ok(FontMetrics {
        widths: FontWidths::Cid {
            widths,
            default_width,
            vertical_widths,
            default_vertical,
            encoding,
        },
        ascent,
        descent,
        glyph_boxes: None,
        letter_tops: BTreeMap::new(),
        cid_glyph_boxes: cid_glyph_boxes.unwrap_or_default(),
        is_standard: false,
    })
}

// Tighten only a verified embedded TrueType outline with an identity CID
// mapping. PDF widths still drive advances; unsupported programs keep the
// conservative metrics used by the existing fail-closed redactor.
fn cid_true_type_boxes(
    document: &Document,
    descendant: &Dictionary,
) -> Option<BTreeMap<u16, [f64; 4]>> {
    // Without an entry it is the identity.
    if let Ok(map) = descendant.get(b"CIDToGIDMap")
        && deref(document, map).ok()?.as_name().ok()? != b"Identity"
    {
        return None;
    }
    let descriptor = deref(document, descendant.get(b"FontDescriptor").ok()?)
        .ok()?
        .as_dict()
        .ok()?;
    let stream = deref(document, descriptor.get(b"FontFile2").ok()?)
        .ok()?
        .as_stream()
        .ok()?;
    let bytes = if stream.dict.get(b"Filter").is_ok() {
        stream.decompressed_content().ok()?
    } else {
        stream.content.clone()
    };
    let face = ttf_parser::Face::parse(&bytes, 0).ok()?;
    if face.is_variable()
        || face.tables().glyf.is_none()
        || !crate::redact_truetype::takes_little_work(&bytes)
    {
        return None;
    }
    let scale = 1000.0 / f64::from(face.units_per_em());
    let mut boxes = BTreeMap::new();
    for gid in 0..face.number_of_glyphs() {
        if let Some(rect) = face.glyph_bounding_box(ttf_parser::GlyphId(gid)) {
            boxes.insert(
                gid,
                [
                    f64::from(rect.x_min) * scale,
                    f64::from(rect.y_min) * scale,
                    f64::from(rect.x_max) * scale,
                    f64::from(rect.y_max) * scale,
                ],
            );
        }
    }
    Some(boxes)
}

/// Most steps to read the outlines of a CFF font, for every byte of it. Glyphs
/// call shared parts, so the size alone does not limit the work; the fonts in
/// use take about two steps.
pub(crate) const CFF_STEPS_PER_BYTE: usize = 8;

/// The same for an embedded CFF font. A program inside an OpenType font keeps
/// the conservative metrics, because viewers do not agree on its numbers.
fn cid_cff_boxes(document: &Document, descendant: &Dictionary) -> Option<BTreeMap<u16, [f64; 4]>> {
    let descriptor = deref(document, descendant.get(b"FontDescriptor").ok()?)
        .ok()?
        .as_dict()
        .ok()?;
    let program = deref(document, descriptor.get(b"FontFile3").ok()?)
        .ok()?
        .as_stream()
        .ok()?;
    let program =
        crate::prune::decode_bounded(document, program, crate::prune::Leftovers::Skip).ok()?;
    let mut work = Work::of(program.len().saturating_mul(CFF_STEPS_PER_BYTE));
    CffFont::read(&program).ok()?.boxes(&mut work)
}

#[derive(Debug, Clone)]
enum CMapToken {
    Hex(Vec<u8>),
    Integer(i64),
    Word(Vec<u8>),
    ArrayStart,
    ArrayEnd,
}

/// The predefined Adobe CMaps we carry, with the character collection each belongs to.
///
/// Only the Unicode-keyed families are vendored. Their character *codes* are UCS-2 or
/// UTF-16 code units, so the code-to-Unicode mapping a redaction needs is the identity
/// and no separate ToUnicode table has to be shipped or trusted. The legacy
/// byte-encoded CMaps (RKSJ, EUC, Big5, UHC ...) carry no such property and remain a
/// typed refusal rather than a guess.
const PREDEFINED_CMAPS: &[(&[u8], &[u8], &[u8])] = &[
    (
        b"UniJIS-UCS2-H",
        b"Japan1",
        include_bytes!("../assets/cmaps/UniJIS-UCS2-H"),
    ),
    (
        b"UniJIS-UCS2-V",
        b"Japan1",
        include_bytes!("../assets/cmaps/UniJIS-UCS2-V"),
    ),
    (
        b"UniJIS-UTF16-H",
        b"Japan1",
        include_bytes!("../assets/cmaps/UniJIS-UTF16-H"),
    ),
    (
        b"UniJIS-UTF16-V",
        b"Japan1",
        include_bytes!("../assets/cmaps/UniJIS-UTF16-V"),
    ),
    (
        b"UniGB-UCS2-H",
        b"GB1",
        include_bytes!("../assets/cmaps/UniGB-UCS2-H"),
    ),
    (
        b"UniGB-UCS2-V",
        b"GB1",
        include_bytes!("../assets/cmaps/UniGB-UCS2-V"),
    ),
    (
        b"UniGB-UTF16-H",
        b"GB1",
        include_bytes!("../assets/cmaps/UniGB-UTF16-H"),
    ),
    (
        b"UniGB-UTF16-V",
        b"GB1",
        include_bytes!("../assets/cmaps/UniGB-UTF16-V"),
    ),
    (
        b"UniCNS-UCS2-H",
        b"CNS1",
        include_bytes!("../assets/cmaps/UniCNS-UCS2-H"),
    ),
    (
        b"UniCNS-UCS2-V",
        b"CNS1",
        include_bytes!("../assets/cmaps/UniCNS-UCS2-V"),
    ),
    (
        b"UniCNS-UTF16-H",
        b"CNS1",
        include_bytes!("../assets/cmaps/UniCNS-UTF16-H"),
    ),
    (
        b"UniCNS-UTF16-V",
        b"CNS1",
        include_bytes!("../assets/cmaps/UniCNS-UTF16-V"),
    ),
    (
        b"UniKS-UCS2-H",
        b"Korea1",
        include_bytes!("../assets/cmaps/UniKS-UCS2-H"),
    ),
    (
        b"UniKS-UCS2-V",
        b"Korea1",
        include_bytes!("../assets/cmaps/UniKS-UCS2-V"),
    ),
    (
        b"UniKS-UTF16-H",
        b"Korea1",
        include_bytes!("../assets/cmaps/UniKS-UTF16-H"),
    ),
    (
        b"UniKS-UTF16-V",
        b"Korea1",
        include_bytes!("../assets/cmaps/UniKS-UTF16-V"),
    ),
];

/// `usecmap` chains are one level deep in the shipped resources; the bound keeps a
/// hand-built chain from recursing without limit.
const MAX_USECMAP_DEPTH: usize = 4;

fn predefined_cmap(name: &[u8]) -> Option<(&'static [u8], &'static [u8])> {
    PREDEFINED_CMAPS
        .iter()
        .find(|(cmap, _, _)| *cmap == name)
        .map(|(_, ordering, bytes)| (*ordering, *bytes))
}

/// Builds a CMap from a vendored predefined resource, following its `usecmap` base.
fn load_predefined_cmap(name: &[u8], page_index: u32, depth: usize) -> Result<EmbeddedCMap> {
    if depth > MAX_USECMAP_DEPTH {
        return Err(unsupported(
            page_index,
            "predefined CMap usecmap chain is too deep",
        ));
    }
    let Some((_, bytes)) = predefined_cmap(name) else {
        return Err(unsupported(
            page_index,
            format!(
                "predefined Type0 CMap /{} is not supported",
                String::from_utf8_lossy(name)
            ),
        ));
    };
    let tokens = tokenize_cmap(bytes, page_index)?;

    // A vertical CMap inherits its codespaces and CID mappings from the horizontal one
    // it names, then overrides the entries whose glyphs differ when set vertically.
    let mut base = match find_usecmap_reference(&tokens) {
        Some(base_name) => Some(load_predefined_cmap(&base_name, page_index, depth + 1)?),
        None => None,
    };

    let program_wmode = parse_cmap_wmode(&tokens, page_index)?.unwrap_or(0);
    let writing_mode = match program_wmode {
        0 => WritingMode::Horizontal,
        1 => WritingMode::Vertical,
        _ => {
            return Err(unsupported(
                page_index,
                "predefined CMap /WMode is not 0 or 1",
            ));
        }
    };

    let mut codespaces = parse_cmap_codespaces(&tokens, page_index).unwrap_or_default();
    if codespaces.is_empty() {
        codespaces = base
            .as_ref()
            .map(|base| base.codespaces.clone())
            .unwrap_or_default();
    }
    if codespaces.is_empty() {
        return Err(unsupported(
            page_index,
            "predefined CMap declares no codespace ranges",
        ));
    }

    let mut cid_map = base
        .take()
        .map(|base| base.cid_map)
        .unwrap_or_else(BTreeMap::new);
    // Parse this CMap's own blocks separately, so duplicate detection still applies
    // within one program while a vertical CMap may legitimately *override* the
    // horizontal entries it inherited through `usecmap`.
    let mut overlay = BTreeMap::new();
    parse_cmap_cid_mappings(&tokens, &codespaces, &mut overlay, page_index)?;
    cid_map.extend(overlay);
    if cid_map.is_empty() {
        return Err(unsupported(
            page_index,
            "predefined CMap has no CID mappings",
        ));
    }

    // Codes in these CMaps *are* UTF-16 code units, so the code-to-Unicode mapping is
    // exact without a ToUnicode stream.
    let mut unicode_map = BTreeMap::new();
    for key in cid_map.keys() {
        let units = match key.len {
            4 => vec![(key.value >> 16) as u16, (key.value & 0xFFFF) as u16],
            _ => vec![key.value as u16],
        };
        unicode_map.insert(*key, units);
    }

    Ok(EmbeddedCMap {
        codespaces,
        cid_map,
        unicode_map,
        writing_mode,
    })
}

/// Finds the `/Name usecmap` reference a CMap program declares, if any.
fn find_usecmap_reference(tokens: &[CMapToken]) -> Option<Vec<u8>> {
    tokens.iter().enumerate().find_map(|(index, token)| {
        if token_word(token) != Some(b"usecmap") || index == 0 {
            return None;
        }
        let previous = token_word(&tokens[index - 1])?;
        previous
            .strip_prefix(b"/")
            .map(<[u8]>::to_vec)
            .or_else(|| Some(previous.to_vec()))
    })
}

/// Reads every `begincidchar` / `begincidrange` block into `cid_map`, overriding any
/// entry inherited from a `usecmap` base.
fn parse_cmap_cid_mappings(
    tokens: &[CMapToken],
    codespaces: &[CodeSpace],
    cid_map: &mut BTreeMap<CodeKey, u16>,
    page_index: u32,
) -> Result<()> {
    let mut index = 0usize;
    while index < tokens.len() {
        if token_word(&tokens[index]) == Some(b"begincidchar") {
            let count = cmap_block_count(tokens, index, page_index, "cidchar")?;
            index += 1;
            for _ in 0..count {
                let code = cmap_code_token(tokens.get(index), page_index, "cidchar code")?;
                let cid = cmap_integer(tokens.get(index + 1), page_index, "cidchar CID")?;
                let cid = u16::try_from(cid)
                    .map_err(|_| unsupported(page_index, "cidchar CID exceeds 65535"))?;
                insert_cid_mapping(cid_map, code, cid, codespaces, page_index)?;
                index += 2;
            }
            continue;
        }
        if token_word(&tokens[index]) == Some(b"begincidrange") {
            let count = cmap_block_count(tokens, index, page_index, "cidrange")?;
            index += 1;
            for _ in 0..count {
                let start = cmap_code_token(tokens.get(index), page_index, "cidrange start")?;
                let end = cmap_code_token(tokens.get(index + 1), page_index, "cidrange end")?;
                let first_cid = cmap_integer(tokens.get(index + 2), page_index, "cidrange CID")?;
                let range = cmap_code_range(start, end, page_index, "cidrange")?;
                for (offset, code) in range.into_iter().enumerate() {
                    let cid =
                        first_cid
                            .checked_add(i64::try_from(offset).map_err(|_| {
                                unsupported(page_index, "cidrange offset overflowed")
                            })?)
                            .ok_or_else(|| unsupported(page_index, "cidrange CID overflowed"))?;
                    let cid = u16::try_from(cid)
                        .map_err(|_| unsupported(page_index, "cidrange CID exceeds 65535"))?;
                    insert_cid_mapping(cid_map, code, cid, codespaces, page_index)?;
                }
                index += 3;
            }
            continue;
        }
        index += 1;
    }
    Ok(())
}

fn parse_encoding_cmap(stream: &Stream, page_index: u32) -> Result<EmbeddedCMap> {
    let bytes = strict_stream_content(
        stream,
        page_index,
        "Type0 Encoding CMap",
        MAX_DECODED_CONTENT_BYTES,
    )?;
    let tokens = tokenize_cmap(&bytes, page_index)?;
    reject_usecmap(&tokens, page_index)?;
    let program_wmode = parse_cmap_wmode(&tokens, page_index)?;
    let dictionary_wmode = match stream.dict.get(b"WMode") {
        Ok(Object::Integer(value)) => Some(*value),
        Ok(_) => {
            return Err(unsupported(
                page_index,
                "Encoding CMap dictionary /WMode is not an integer",
            ));
        }
        Err(_) => None,
    };
    let wmode = match (dictionary_wmode, program_wmode) {
        (Some(left), Some(right)) if left != right => {
            return Err(unsupported(
                page_index,
                "Encoding CMap dictionary and program /WMode values contradict",
            ));
        }
        (Some(value), _) | (_, Some(value)) => value,
        (None, None) => 0,
    };
    let writing_mode = match wmode {
        0 => WritingMode::Horizontal,
        1 => WritingMode::Vertical,
        _ => {
            return Err(unsupported(
                page_index,
                "Encoding CMap /WMode is not 0 or 1",
            ));
        }
    };
    let codespaces = parse_cmap_codespaces(&tokens, page_index)?;
    let mut cid_map = BTreeMap::new();
    let mut index = 0usize;
    while index < tokens.len() {
        if token_word(&tokens[index]) == Some(b"begincidchar") {
            let count = cmap_block_count(&tokens, index, page_index, "cidchar")?;
            index += 1;
            for _ in 0..count {
                let code = cmap_code_token(tokens.get(index), page_index, "cidchar code")?;
                let cid = cmap_integer(tokens.get(index + 1), page_index, "cidchar CID")?;
                let cid = u16::try_from(cid)
                    .map_err(|_| unsupported(page_index, "cidchar CID exceeds 65535"))?;
                insert_cid_mapping(&mut cid_map, code, cid, &codespaces, page_index)?;
                index += 2;
            }
            continue;
        }
        if token_word(&tokens[index]) == Some(b"begincidrange") {
            let count = cmap_block_count(&tokens, index, page_index, "cidrange")?;
            index += 1;
            for _ in 0..count {
                let start = cmap_code_token(tokens.get(index), page_index, "cidrange start")?;
                let end = cmap_code_token(tokens.get(index + 1), page_index, "cidrange end")?;
                let first_cid = cmap_integer(tokens.get(index + 2), page_index, "cidrange CID")?;
                let range = cmap_code_range(start, end, page_index, "cidrange")?;
                for (offset, code) in range.into_iter().enumerate() {
                    let cid =
                        first_cid
                            .checked_add(i64::try_from(offset).map_err(|_| {
                                unsupported(page_index, "cidrange offset overflowed")
                            })?)
                            .ok_or_else(|| unsupported(page_index, "cidrange CID overflowed"))?;
                    let cid = u16::try_from(cid)
                        .map_err(|_| unsupported(page_index, "cidrange CID exceeds 65535"))?;
                    insert_cid_mapping(&mut cid_map, code, cid, &codespaces, page_index)?;
                }
                index += 3;
            }
            continue;
        }
        index += 1;
    }
    if cid_map.is_empty() {
        return Err(unsupported(
            page_index,
            "embedded Encoding CMap has no CID mappings",
        ));
    }
    Ok(EmbeddedCMap {
        codespaces,
        cid_map,
        unicode_map: BTreeMap::new(),
        writing_mode,
    })
}

fn parse_cmap_wmode(tokens: &[CMapToken], page_index: u32) -> Result<Option<i64>> {
    let mut value = None;
    for window in tokens.windows(3) {
        if token_word(&window[0]) != Some(b"WMode") || token_word(&window[2]) != Some(b"def") {
            continue;
        }
        let current = cmap_integer(Some(&window[1]), page_index, "CMap WMode")?;
        if value
            .replace(current)
            .is_some_and(|previous| previous != current)
        {
            return Err(unsupported(
                page_index,
                "Encoding CMap defines contradictory WMode values",
            ));
        }
    }
    Ok(value)
}

fn parse_to_unicode_cmap(
    stream: &Stream,
    encoding_spaces: &[CodeSpace],
    page_index: u32,
) -> Result<BTreeMap<CodeKey, Vec<u16>>> {
    let bytes = strict_stream_content(
        stream,
        page_index,
        "Type0 ToUnicode CMap",
        MAX_DECODED_CONTENT_BYTES,
    )?;
    let tokens = tokenize_cmap(&bytes, page_index)?;
    reject_usecmap(&tokens, page_index)?;
    let unicode_spaces = parse_cmap_codespaces(&tokens, page_index)?;
    if !same_codespaces(encoding_spaces, &unicode_spaces) {
        return Err(unsupported(
            page_index,
            "Encoding and ToUnicode CMap codespaces differ",
        ));
    }
    let mut mappings = BTreeMap::new();
    let mut index = 0usize;
    while index < tokens.len() {
        if token_word(&tokens[index]) == Some(b"beginbfchar") {
            let count = cmap_block_count(&tokens, index, page_index, "bfchar")?;
            index += 1;
            for _ in 0..count {
                let code = cmap_code_token(tokens.get(index), page_index, "bfchar code")?;
                let unicode = cmap_unicode_token(tokens.get(index + 1), page_index)?;
                insert_unicode_mapping(&mut mappings, code, unicode, encoding_spaces, page_index)?;
                index += 2;
            }
            continue;
        }
        if token_word(&tokens[index]) == Some(b"beginbfrange") {
            let count = cmap_block_count(&tokens, index, page_index, "bfrange")?;
            index += 1;
            for _ in 0..count {
                let start = cmap_code_token(tokens.get(index), page_index, "bfrange start")?;
                let end = cmap_code_token(tokens.get(index + 1), page_index, "bfrange end")?;
                let codes = cmap_code_range(start, end, page_index, "bfrange")?;
                index += 2;
                match tokens.get(index) {
                    Some(CMapToken::Hex(first)) => {
                        for (offset, code) in codes.into_iter().enumerate() {
                            let destination = increment_big_endian(first, offset, page_index)?;
                            let unicode = decode_utf16be(&destination, page_index)?;
                            insert_unicode_mapping(
                                &mut mappings,
                                code,
                                unicode,
                                encoding_spaces,
                                page_index,
                            )?;
                        }
                        index += 1;
                    }
                    Some(CMapToken::ArrayStart) => {
                        index += 1;
                        for code in codes {
                            let unicode = cmap_unicode_token(tokens.get(index), page_index)?;
                            insert_unicode_mapping(
                                &mut mappings,
                                code,
                                unicode,
                                encoding_spaces,
                                page_index,
                            )?;
                            index += 1;
                        }
                        if !matches!(tokens.get(index), Some(CMapToken::ArrayEnd)) {
                            return Err(unsupported(
                                page_index,
                                "array-form bfrange has the wrong number of destinations",
                            ));
                        }
                        index += 1;
                    }
                    _ => {
                        return Err(unsupported(
                            page_index,
                            "bfrange destination is neither a hex string nor an array",
                        ));
                    }
                }
            }
            continue;
        }
        index += 1;
    }
    if mappings.is_empty() {
        return Err(unsupported(page_index, "ToUnicode CMap has no mappings"));
    }
    Ok(mappings)
}

fn tokenize_cmap(bytes: &[u8], page_index: u32) -> Result<Vec<CMapToken>> {
    let mut tokens = Vec::new();
    let mut offset = 0usize;
    while offset < bytes.len() {
        offset = skip_content_space_and_comments(bytes, offset);
        if offset >= bytes.len() {
            break;
        }
        match bytes[offset] {
            b'[' => {
                tokens.push(CMapToken::ArrayStart);
                offset += 1;
            }
            b']' => {
                tokens.push(CMapToken::ArrayEnd);
                offset += 1;
            }
            // The ends of a dictionary, as in /CIDSystemInfo.
            byte @ (b'<' | b'>') if bytes.get(offset + 1) == Some(&byte) => offset += 2,
            b'<' => {
                let end = bytes[offset + 1..]
                    .iter()
                    .position(|byte| *byte == b'>')
                    .map(|relative| offset + 1 + relative)
                    .ok_or_else(|| unsupported(page_index, "CMap hex string is unterminated"))?;
                let hex: Vec<u8> = bytes[offset + 1..end]
                    .iter()
                    .copied()
                    .filter(|byte| !byte.is_ascii_whitespace())
                    .collect();
                if hex.is_empty() || !hex.len().is_multiple_of(2) {
                    return Err(unsupported(
                        page_index,
                        "CMap hex string has invalid length",
                    ));
                }
                let mut decoded = Vec::with_capacity(hex.len() / 2);
                for pair in hex.chunks_exact(2) {
                    decoded.push(
                        (hex_nibble(pair[0], page_index)? << 4) | hex_nibble(pair[1], page_index)?,
                    );
                }
                tokens.push(CMapToken::Hex(decoded));
                offset = end + 1;
            }
            _ => {
                let end = skip_regular(bytes, offset);
                if end == offset {
                    offset += 1;
                    continue;
                }
                let word = &bytes[offset..end];
                if let Ok(word) = std::str::from_utf8(word) {
                    if let Ok(value) = word.parse::<i64>() {
                        tokens.push(CMapToken::Integer(value));
                    } else {
                        tokens.push(CMapToken::Word(word.as_bytes().to_vec()));
                    }
                } else {
                    return Err(unsupported(page_index, "CMap token is not ASCII"));
                }
                offset = end;
            }
        }
        if tokens.len() > MAX_CONTENT_TOKENS {
            return Err(unsupported(page_index, "CMap exceeds safe token limits"));
        }
    }
    Ok(tokens)
}

fn hex_nibble(byte: u8, page_index: u32) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(unsupported(
            page_index,
            "CMap hex string contains a non-hex digit",
        )),
    }
}

fn token_word(token: &CMapToken) -> Option<&[u8]> {
    match token {
        CMapToken::Word(word) => Some(word),
        _ => None,
    }
}

fn reject_usecmap(tokens: &[CMapToken], page_index: u32) -> Result<()> {
    if tokens
        .iter()
        .any(|token| token_word(token) == Some(b"usecmap"))
    {
        return Err(unsupported(
            page_index,
            "CMap usecmap inheritance is outside the safe embedded envelope",
        ));
    }
    Ok(())
}

fn cmap_block_count(
    tokens: &[CMapToken],
    begin: usize,
    page_index: u32,
    label: &str,
) -> Result<usize> {
    let count = begin
        .checked_sub(1)
        .and_then(|index| tokens.get(index))
        .and_then(|token| match token {
            CMapToken::Integer(value) => Some(*value),
            _ => None,
        })
        .ok_or_else(|| unsupported(page_index, format!("{label} has no entry count")))?;
    let count = usize::try_from(count)
        .map_err(|_| unsupported(page_index, format!("{label} count is negative")))?;
    if count > 100_000 {
        return Err(unsupported(
            page_index,
            format!("{label} exceeds safe mapping limits"),
        ));
    }
    Ok(count)
}

fn parse_cmap_codespaces(tokens: &[CMapToken], page_index: u32) -> Result<Vec<CodeSpace>> {
    let mut spaces = Vec::new();
    let mut index = 0usize;
    while index < tokens.len() {
        if token_word(&tokens[index]) != Some(b"begincodespacerange") {
            index += 1;
            continue;
        }
        let count = cmap_block_count(tokens, index, page_index, "codespacerange")?;
        index += 1;
        for _ in 0..count {
            let start = cmap_code_token(tokens.get(index), page_index, "codespace start")?;
            let end = cmap_code_token(tokens.get(index + 1), page_index, "codespace end")?;
            if start.len != end.len || start.value > end.value {
                return Err(unsupported(page_index, "CMap codespace range is invalid"));
            }
            spaces.push(CodeSpace {
                len: start.len,
                start: start.value,
                end: end.value,
            });
            index += 2;
        }
    }
    if spaces.is_empty() || spaces.len() > 256 {
        return Err(unsupported(
            page_index,
            "CMap must contain 1..=256 codespace ranges",
        ));
    }
    Ok(spaces)
}

fn cmap_code_token(token: Option<&CMapToken>, page_index: u32, label: &str) -> Result<CodeKey> {
    let bytes = match token {
        Some(CMapToken::Hex(bytes)) if (1..=4).contains(&bytes.len()) => bytes,
        _ => {
            return Err(unsupported(
                page_index,
                format!("{label} is not a 1..=4-byte hex code"),
            ));
        }
    };
    Ok(CodeKey {
        len: bytes.len() as u8,
        value: code_value(bytes),
    })
}

fn cmap_integer(token: Option<&CMapToken>, page_index: u32, label: &str) -> Result<i64> {
    match token {
        Some(CMapToken::Integer(value)) => Ok(*value),
        _ => Err(unsupported(
            page_index,
            format!("{label} is not an integer"),
        )),
    }
}

fn cmap_code_range(
    start: CodeKey,
    end: CodeKey,
    page_index: u32,
    label: &str,
) -> Result<Vec<CodeKey>> {
    if start.len != end.len || start.value > end.value {
        return Err(unsupported(
            page_index,
            format!("{label} source range is invalid"),
        ));
    }
    let count = u64::from(end.value) - u64::from(start.value) + 1;
    if count > 100_000 {
        return Err(unsupported(
            page_index,
            format!("{label} range exceeds safe limits"),
        ));
    }
    Ok((start.value..=end.value)
        .map(|value| CodeKey {
            len: start.len,
            value,
        })
        .collect())
}

fn code_in_spaces(code: CodeKey, spaces: &[CodeSpace]) -> bool {
    spaces
        .iter()
        .any(|space| space.len == code.len && code.value >= space.start && code.value <= space.end)
}

fn insert_cid_mapping(
    mappings: &mut BTreeMap<CodeKey, u16>,
    code: CodeKey,
    cid: u16,
    spaces: &[CodeSpace],
    page_index: u32,
) -> Result<()> {
    if !code_in_spaces(code, spaces) {
        return Err(unsupported(
            page_index,
            "CID mapping is outside all codespaces",
        ));
    }
    if mappings.insert(code, cid).is_some() {
        return Err(unsupported(
            page_index,
            "CMap contains a duplicate CID mapping",
        ));
    }
    Ok(())
}

fn cmap_unicode_token(token: Option<&CMapToken>, page_index: u32) -> Result<Vec<u16>> {
    match token {
        Some(CMapToken::Hex(bytes)) => decode_utf16be(bytes, page_index),
        _ => Err(unsupported(
            page_index,
            "ToUnicode destination is not a hex string",
        )),
    }
}

fn decode_utf16be(bytes: &[u8], page_index: u32) -> Result<Vec<u16>> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(2) {
        return Err(unsupported(
            page_index,
            "ToUnicode destination is not valid UTF-16BE",
        ));
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect();
    if std::char::decode_utf16(units.iter().copied()).any(|value| value.is_err()) {
        return Err(unsupported(
            page_index,
            "ToUnicode destination has invalid surrogates",
        ));
    }
    Ok(units)
}

fn insert_unicode_mapping(
    mappings: &mut BTreeMap<CodeKey, Vec<u16>>,
    code: CodeKey,
    unicode: Vec<u16>,
    spaces: &[CodeSpace],
    page_index: u32,
) -> Result<()> {
    if !code_in_spaces(code, spaces) {
        return Err(unsupported(
            page_index,
            "ToUnicode mapping is outside all codespaces",
        ));
    }
    if mappings.insert(code, unicode).is_some() {
        return Err(unsupported(
            page_index,
            "ToUnicode contains a duplicate mapping",
        ));
    }
    Ok(())
}

fn increment_big_endian(bytes: &[u8], offset: usize, page_index: u32) -> Result<Vec<u8>> {
    if bytes.is_empty() || bytes.len() > 8 {
        return Err(unsupported(
            page_index,
            "bfrange destination width is unsupported",
        ));
    }
    let mut output = bytes.to_vec();
    let mut carry = offset as u64;
    for byte in output.iter_mut().rev() {
        let value = u64::from(*byte) + (carry & 0xFF);
        *byte = value as u8;
        carry = (carry >> 8) + (value >> 8);
    }
    if carry != 0 {
        return Err(unsupported(page_index, "bfrange destination overflowed"));
    }
    Ok(output)
}

fn same_codespaces(left: &[CodeSpace], right: &[CodeSpace]) -> bool {
    let mut left: Vec<_> = left
        .iter()
        .map(|space| (space.len, space.start, space.end))
        .collect();
    let mut right: Vec<_> = right
        .iter()
        .map(|space| (space.len, space.start, space.end))
        .collect();
    left.sort_unstable();
    right.sort_unstable();
    left == right
}

fn parse_cid_widths(
    document: &Document,
    array: &[Object],
    widths: &mut BTreeMap<u16, f64>,
    page_index: u32,
) -> Result<()> {
    let mut index = 0usize;
    while index < array.len() {
        let start = cid_number(document, &array[index], page_index)?;
        index += 1;
        let next = array
            .get(index)
            .ok_or_else(|| unsupported(page_index, "CID /W ends after a start CID"))?;
        match deref(document, next)? {
            Object::Array(values) => {
                for (offset, value) in values.iter().enumerate() {
                    let cid = usize::from(start) + offset;
                    let cid = u16::try_from(cid)
                        .map_err(|_| unsupported(page_index, "CID /W range exceeds 65535"))?;
                    widths.insert(cid, number(document, value, page_index, "CID width")?);
                }
                index += 1;
            }
            Object::Integer(_) => {
                let end = cid_number(document, next, page_index)?;
                let width_object = array
                    .get(index + 1)
                    .ok_or_else(|| unsupported(page_index, "CID /W range has no width"))?;
                let width = number(document, width_object, page_index, "CID range width")?;
                if end < start {
                    return Err(unsupported(page_index, "CID /W range is inverted"));
                }
                for cid in start..=end {
                    widths.insert(cid, width);
                }
                index += 2;
            }
            _ => return Err(unsupported(page_index, "CID /W contains an invalid range")),
        }
    }
    Ok(())
}

fn parse_cid_vertical_widths(
    document: &Document,
    array: &[Object],
    widths: &mut BTreeMap<u16, VerticalMetric>,
    page_index: u32,
) -> Result<()> {
    let mut index = 0usize;
    while index < array.len() {
        let start = cid_number(document, &array[index], page_index)?;
        index += 1;
        let next = array
            .get(index)
            .ok_or_else(|| unsupported(page_index, "CID /W2 ends after a start CID"))?;
        match deref(document, next)? {
            Object::Array(values) => {
                if values.is_empty() || !values.len().is_multiple_of(3) {
                    return Err(unsupported(
                        page_index,
                        "CID /W2 array-form metrics are not complete triples",
                    ));
                }
                for (offset, triple) in values.chunks_exact(3).enumerate() {
                    let cid = u16::try_from(usize::from(start) + offset)
                        .map_err(|_| unsupported(page_index, "CID /W2 range exceeds 65535"))?;
                    widths.insert(cid, vertical_metric(document, triple, page_index)?);
                }
                index += 1;
            }
            Object::Integer(_) => {
                let end = cid_number(document, next, page_index)?;
                if end < start {
                    return Err(unsupported(page_index, "CID /W2 range is inverted"));
                }
                let triple = array.get(index + 1..index + 4).ok_or_else(|| {
                    unsupported(page_index, "CID /W2 range has incomplete vertical metrics")
                })?;
                let metric = vertical_metric(document, triple, page_index)?;
                for cid in start..=end {
                    widths.insert(cid, metric);
                }
                index += 4;
            }
            _ => return Err(unsupported(page_index, "CID /W2 contains an invalid range")),
        }
    }
    Ok(())
}

fn vertical_metric(
    document: &Document,
    values: &[Object],
    page_index: u32,
) -> Result<VerticalMetric> {
    if values.len() != 3 {
        return Err(unsupported(
            page_index,
            "CID vertical metric is not a triple",
        ));
    }
    // A /W2 entry is the triple (w1y, v_x, v_y); v_y is validated but not carried.
    number(document, &values[2], page_index, "CID vertical position y")?;
    Ok(VerticalMetric {
        displacement_y: number(
            document,
            &values[0],
            page_index,
            "CID vertical displacement",
        )?,
        position_x: Some(number(
            document,
            &values[1],
            page_index,
            "CID vertical position x",
        )?),
    })
}

/// A font that says its letters reach over less than this, in thousandths of
/// the font size, is not believed.
const MIN_FONT_HEIGHT: f64 = 500.0;

fn font_extents(
    document: &Document,
    descriptor: Option<&Dictionary>,
    page_index: u32,
) -> Result<(f64, f64, f64, f64)> {
    let Some(descriptor) = descriptor else {
        return Ok((1000.0, -350.0, -500.0, 1500.0));
    };
    let ascent = descriptor
        .get(b"Ascent")
        .ok()
        .map(|object| number(document, object, page_index, "FontDescriptor /Ascent"))
        .transpose()?;
    let descent = descriptor
        .get(b"Descent")
        .ok()
        .map(|object| number(document, object, page_index, "FontDescriptor /Descent"))
        .transpose()?;
    let ((x_min, x_max), height) = match descriptor.get(b"FontBBox") {
        Ok(object) => {
            let array = deref(document, object)?
                .as_array()
                .map_err(|_| unsupported(page_index, "FontDescriptor /FontBBox is not an array"))?;
            let values =
                number_array::<4>(document, array, page_index, "FontDescriptor /FontBBox")?;
            (
                if values[0] < values[2] {
                    (values[0], values[2])
                } else {
                    (-500.0, 1500.0)
                },
                (values[1], values[3]),
            )
        }
        Err(_) => ((-500.0, 1500.0), (0.0, 0.0)),
    };
    let (ascent, descent) = match (ascent, descent) {
        (Some(ascent), Some(descent)) if ascent - descent >= MIN_FONT_HEIGHT => (ascent, descent),
        // Letters are higher than that: take what surely holds them.
        _ => (f64::max(1000.0, height.1), f64::min(-350.0, height.0)),
    };
    Ok((ascent, descent, x_min, x_max))
}

fn remove_annotations(document: &mut Document, plan: &PagePlan) -> Result<AnnotationRemoval> {
    let entries = annotation_entries(document, plan.page_id, plan.page_index)?;
    let Some(entries) = entries else {
        return Ok(AnnotationRemoval {
            removed: Vec::new(),
            object_ids: BTreeSet::new(),
            text: RemovedText::default(),
            drawings: Vec::new(),
        });
    };

    struct AnnotationInfo {
        entry: Object,
        id: Option<ObjectId>,
        bounds: BoxPts,
        in_area: bool,
        widget: bool,
        links: Vec<ObjectId>,
    }

    let areas = Areas::new(&plan.boxes, 0.0);

    let mut annotations = Vec::with_capacity(entries.len());
    for entry in entries {
        let (id, object) = document.dereference(&entry).map_err(|error| {
            unsupported(
                plan.page_index,
                format!("page annotation reference cannot be resolved: {error}"),
            )
        })?;
        let dict = object
            .as_dict()
            .map_err(|_| unsupported(plan.page_index, "page /Annots entry is not a dictionary"))?;
        let bounds = annotation_rect(document, dict, plan.page_index)?;
        let widget = dict
            .get(b"Subtype")
            .ok()
            .and_then(|object| deref(document, object).ok())
            .and_then(|object| object.as_name().ok())
            == Some(b"Widget");
        let links = [b"Popup".as_slice(), b"Parent".as_slice(), b"IRT".as_slice()]
            .iter()
            .filter_map(|key| dict.get(key).ok())
            .filter_map(|object| document.dereference(object).ok()?.0)
            .collect();
        annotations.push(AnnotationInfo {
            in_area: is_annotation_in(document, dict, bounds, &areas),
            entry,
            id,
            bounds,
            widget,
            links,
        });
    }

    let mut doomed: BTreeSet<usize> = annotations
        .iter()
        .enumerate()
        .filter(|(_, annotation)| annotation.in_area)
        .map(|(index, _)| index)
        .collect();
    loop {
        let doomed_ids: BTreeSet<ObjectId> = doomed
            .iter()
            .filter_map(|index| annotations[*index].id)
            .collect();
        let linked: Vec<usize> = annotations
            .iter()
            .enumerate()
            .filter(|(index, annotation)| {
                !doomed.contains(index)
                    && (annotation.links.iter().any(|id| doomed_ids.contains(id))
                        || annotation.id.is_some_and(|id| {
                            doomed
                                .iter()
                                .any(|doomed_index| annotations[*doomed_index].links.contains(&id))
                        }))
            })
            .map(|(index, _)| index)
            .collect();
        if linked.is_empty() {
            break;
        }
        doomed.extend(linked);
    }

    let doomed_widget_ids = doomed
        .iter()
        .filter(|index| annotations[**index].widget)
        .map(|index| {
            annotations[*index].id.ok_or_else(|| {
                unsupported(
                    plan.page_index,
                    "intersecting Widget annotation is direct and cannot be pruned safely",
                )
            })
        })
        .collect::<Result<BTreeSet<_>>>()?;
    let mut text = RemovedText::default();
    for index in &doomed {
        if let Ok(dict) = deref(document, &annotations[*index].entry).and_then(|object| {
            object
                .as_dict()
                .map_err(|_| unsupported(plan.page_index, "annotation is not a dictionary"))
        }) && let Ok(contents) = dict.get(b"Contents")
        {
            collect_text_values(document, contents, &mut text);
        }
    }
    let drawings = {
        let comments: Vec<(&Dictionary, BoxPts)> = doomed
            .iter()
            .filter_map(|index| {
                let annotation = &annotations[*index];
                let dict = deref(document, &annotation.entry).ok()?.as_dict().ok()?;
                Some((dict, annotation.bounds))
            })
            .collect();
        annotation_drawings(document, plan, &comments)?
    };
    let (removed_field_ids, field_text) =
        unlink_widget_fields(document, &doomed_widget_ids, plan.page_index)?;
    text.add(field_text)?;
    if doomed.len() > MAX_REMOVED_OBJECTS_PER_PAGE {
        return Err(unsupported(
            plan.page_index,
            "redaction intersects too many annotations for safe rewriting",
        ));
    }
    let mut kept = Vec::new();
    let mut removed = Vec::new();
    let mut removed_ids = BTreeSet::new();
    for (index, annotation) in annotations.into_iter().enumerate() {
        if doomed.contains(&index) {
            removed.push((
                annotation.bounds,
                if annotation.widget {
                    RedactionObjectKind::Widget
                } else {
                    RedactionObjectKind::Annotation
                },
            ));
            if let Some(id) = annotation.id {
                removed_ids.insert(id);
            }
        } else {
            kept.push(annotation.entry);
        }
    }
    removed_ids.extend(removed_field_ids);
    let page = document.get_dictionary_mut(plan.page_id).map_err(|error| {
        unsupported(
            plan.page_index,
            format!("page dictionary cannot be updated: {error}"),
        )
    })?;
    if kept.is_empty() {
        page.remove(b"Annots");
    } else {
        page.set("Annots", Object::Array(kept));
    }
    Ok(AnnotationRemoval {
        removed,
        object_ids: removed_ids,
        text,
        drawings,
    })
}

/// How the comments that go were drawn, as far as they can hide what is on the
/// page.
fn annotation_drawings(
    document: &Document,
    plan: &PagePlan,
    comments: &[(&Dictionary, BoxPts)],
) -> Result<Vec<Drawing>> {
    let entry = |dict: &Dictionary, key: &[u8]| {
        dict.get(key)
            .ok()
            .and_then(|object| deref(document, object).ok())
            .cloned()
    };
    let mut streams = Vec::new();
    let mut unknown = Vec::new();
    for (dict, bounds) in comments {
        let flags = entry(dict, b"F").and_then(|flags| flags.as_i64().ok());
        // Hidden, or not shown in a viewer.
        if flags.unwrap_or(0) & (2 | 32) != 0 {
            continue;
        }
        let subtype = entry(dict, b"Subtype");
        // These let the page show.
        if subtype
            .as_ref()
            .and_then(|subtype| subtype.as_name().ok())
            .is_some_and(|subtype| {
                matches!(
                    subtype,
                    b"Highlight" | b"Underline" | b"StrikeOut" | b"Squiggly" | b"Link" | b"Popup"
                )
            })
        {
            continue;
        }
        match appearance_of(document, dict) {
            Appearance::Nothing => {}
            Appearance::Missing => {
                // Viewers draw a comment with a colour for its inside.
                if dict.has(b"IC") {
                    unknown.push(*bounds);
                }
            }
            Appearance::Drawing(id, stream) => {
                match appearance_place(document, stream, area_of(*bounds), plan.page_index) {
                    Ok(Some(place)) => streams.push((id, place, *bounds)),
                    Ok(None) => {}
                    Err(_) => unknown.push(*bounds),
                }
            }
        }
    }
    let form = document
        .catalog()
        .ok()
        .and_then(|catalog| entry(catalog, b"AcroForm"));
    let shared = form
        .as_ref()
        .and_then(|form| entry(form.as_dict().ok()?, b"DR"));
    let places: Vec<(ObjectId, Matrix)> = streams.iter().map(|(id, at, _)| (*id, *at)).collect();
    let read = redact_ir::read_drawings(
        document,
        plan.page_id,
        plan.page_index,
        &places,
        shared.as_ref().and_then(|shared| shared.as_dict().ok()),
    )?;
    let unknown = unknown.into_iter().map(|bounds| Drawing {
        content: None,
        bounds,
    });
    Ok(streams
        .iter()
        .zip(read)
        .map(|((_, _, bounds), content)| Drawing {
            content,
            bounds: *bounds,
        })
        .chain(unknown)
        .collect())
}

/// Adds the text strings and names in `object`, one or an array of them, for
/// the search for copies. A name is the choice made in a field.
fn collect_text_values(document: &Document, object: &Object, out: &mut RemovedText) {
    let mut add = |object: &Object| match object {
        Object::String(bytes, _) => out.shown.push(crate::meta::decode_pdf_text(bytes)),
        Object::Name(name) if name != b"Off" => {
            out.other.push(String::from_utf8_lossy(name).into_owned());
        }
        _ => {}
    };
    match deref(document, object) {
        Ok(Object::Array(items)) => {
            for item in items.iter().take(1024) {
                if let Ok(item) = deref(document, item) {
                    add(item);
                }
            }
        }
        Ok(object) => add(object),
        Err(_) => {}
    }
}

#[derive(Debug, Default)]
struct FieldSubtree {
    object_ids: BTreeSet<ObjectId>,
    widget_ids: BTreeSet<ObjectId>,
    sensitive_ids: BTreeSet<ObjectId>,
}

#[derive(Debug, Clone, Copy)]
enum AcroFormLocation {
    Indirect(ObjectId),
    Direct,
}

#[derive(Debug, Clone, Copy)]
enum FieldsLocation {
    Indirect(ObjectId),
    Direct,
}

/// Unlinks the fields whose widgets are all being removed. Returns the removed
/// field objects and the field values they held, for the hidden-copy re-check.
fn unlink_widget_fields(
    document: &mut Document,
    doomed_widget_ids: &BTreeSet<ObjectId>,
    page_index: u32,
) -> Result<(BTreeSet<ObjectId>, RemovedText)> {
    if doomed_widget_ids.is_empty() {
        return Ok((BTreeSet::new(), RemovedText::default()));
    }
    let acroform_object = document
        .catalog()
        .map_err(|error| unsupported(page_index, format!("PDF catalog cannot be read: {error}")))?
        .get(b"AcroForm")
        .map_err(|_| unsupported(page_index, "intersecting Widget has no catalog /AcroForm"))?
        .clone();
    let (acroform_location, mut acroform) = match acroform_object {
        Object::Reference(acroform_id) => (
            AcroFormLocation::Indirect(acroform_id),
            document
                .get_dictionary(acroform_id)
                .map_err(|_| unsupported(page_index, "catalog /AcroForm is not a dictionary"))?
                .clone(),
        ),
        Object::Dictionary(acroform) => (AcroFormLocation::Direct, acroform),
        _ => {
            return Err(unsupported(
                page_index,
                "catalog /AcroForm is not a dictionary",
            ));
        }
    };
    let fields_object = acroform
        .get(b"Fields")
        .map_err(|_| unsupported(page_index, "catalog /AcroForm has no /Fields"))?
        .clone();
    let (fields_location, field_entries) = match fields_object {
        Object::Array(fields) => (FieldsLocation::Direct, fields),
        Object::Reference(fields_id) => (
            FieldsLocation::Indirect(fields_id),
            document
                .get_object(fields_id)
                .map_err(|_| unsupported(page_index, "/AcroForm /Fields cannot be resolved"))?
                .as_array()
                .map_err(|_| unsupported(page_index, "/AcroForm /Fields is not an array"))?
                .clone(),
        ),
        _ => {
            return Err(unsupported(page_index, "/AcroForm /Fields is not an array"));
        }
    };

    let mut roots = Vec::with_capacity(field_entries.len());
    let mut globally_seen = BTreeSet::new();
    for entry in &field_entries {
        let root_id = entry.as_reference().map_err(|_| {
            unsupported(
                page_index,
                "/AcroForm /Fields contains a direct field that cannot be pruned safely",
            )
        })?;
        let mut subtree = FieldSubtree::default();
        collect_field_subtree(document, root_id, None, &mut subtree, page_index)?;
        if subtree
            .object_ids
            .iter()
            .any(|object_id| !globally_seen.insert(*object_id))
        {
            return Err(unsupported(
                page_index,
                "AcroForm field objects are shared across root fields",
            ));
        }
        roots.push((root_id, subtree));
    }

    let mut matched_widgets = BTreeSet::new();
    let mut removed_roots = BTreeSet::new();
    let mut removed_ids = BTreeSet::new();
    for (root_id, subtree) in &roots {
        if subtree.widget_ids.is_disjoint(doomed_widget_ids) {
            continue;
        }
        if !subtree.widget_ids.is_subset(doomed_widget_ids) {
            return Err(unsupported(
                page_index,
                "redacted AcroForm field also has a widget outside the requested area or page",
            ));
        }
        matched_widgets.extend(subtree.widget_ids.iter().copied());
        removed_roots.insert(*root_id);
        removed_ids.extend(subtree.object_ids.iter().copied());
        removed_ids.extend(subtree.sensitive_ids.iter().copied());
    }
    if matched_widgets != *doomed_widget_ids {
        return Err(unsupported(
            page_index,
            "intersecting Widget is not uniquely reachable from /AcroForm /Fields",
        ));
    }

    let mut values = RemovedText::default();
    for object_id in &removed_ids {
        let Ok(dictionary) = document.get_dictionary(*object_id) else {
            continue;
        };
        for key in [b"V".as_slice(), b"DV"] {
            if let Ok(value) = dictionary.get(key) {
                collect_text_values(document, value, &mut values);
            }
        }
    }
    for object_id in &removed_ids {
        let Ok(dictionary) = document.get_dictionary_mut(*object_id) else {
            continue;
        };
        dictionary.remove(b"V");
        dictionary.remove(b"DV");
        dictionary.remove(b"AP");
    }
    let kept_fields: Vec<_> = field_entries
        .into_iter()
        .filter(|entry| {
            entry
                .as_reference()
                .is_ok_and(|field_id| !removed_roots.contains(&field_id))
        })
        .collect();
    match fields_location {
        FieldsLocation::Indirect(fields_id) => {
            document
                .objects
                .insert(fields_id, Object::Array(kept_fields));
        }
        FieldsLocation::Direct => acroform.set("Fields", Object::Array(kept_fields)),
    }
    match acroform_location {
        AcroFormLocation::Indirect(acroform_id) => {
            document
                .objects
                .insert(acroform_id, Object::Dictionary(acroform));
        }
        AcroFormLocation::Direct => {
            document
                .catalog_mut()
                .map_err(|_| unsupported(page_index, "catalog /AcroForm cannot be updated"))?
                .set("AcroForm", Object::Dictionary(acroform));
        }
    }
    Ok((removed_ids, values))
}

fn collect_field_subtree(
    document: &Document,
    field_id: ObjectId,
    expected_parent: Option<ObjectId>,
    subtree: &mut FieldSubtree,
    page_index: u32,
) -> Result<()> {
    if !subtree.object_ids.insert(field_id) {
        return Err(unsupported(
            page_index,
            "AcroForm field tree contains a cycle or shared child",
        ));
    }
    if subtree.object_ids.len() > 100_000 {
        return Err(unsupported(
            page_index,
            "AcroForm field tree exceeds safe inspection complexity limits",
        ));
    }
    let dictionary = document
        .get_dictionary(field_id)
        .map_err(|_| unsupported(page_index, "AcroForm field reference is not a dictionary"))?;
    match (expected_parent, dictionary.get(b"Parent")) {
        (Some(expected), Ok(parent)) if parent.as_reference().ok() == Some(expected) => {}
        (Some(_), _) => {
            return Err(unsupported(
                page_index,
                "AcroForm child field has an inconsistent /Parent",
            ));
        }
        (None, Ok(_)) => {
            return Err(unsupported(
                page_index,
                "AcroForm root field unexpectedly has a /Parent",
            ));
        }
        (None, Err(_)) => {}
    }

    if dictionary
        .get(b"Subtype")
        .ok()
        .and_then(|object| deref(document, object).ok())
        .and_then(|object| object.as_name().ok())
        == Some(b"Widget")
    {
        subtree.widget_ids.insert(field_id);
    }
    for key in [b"V".as_slice(), b"DV"] {
        if let Ok(Object::Reference(value_id)) = dictionary.get(key) {
            subtree.sensitive_ids.insert(*value_id);
        }
    }
    if let Ok(appearance) = dictionary.get(b"AP") {
        collect_appearance_ids(
            document,
            appearance,
            &mut subtree.sensitive_ids,
            page_index,
            0,
        )?;
    }
    let Ok(kids) = dictionary.get(b"Kids") else {
        return Ok(());
    };
    let kids = deref(document, kids)?
        .as_array()
        .map_err(|_| unsupported(page_index, "AcroForm field /Kids is not an array"))?;
    for kid in kids {
        let kid_id = kid
            .as_reference()
            .map_err(|_| unsupported(page_index, "AcroForm field /Kids contains a direct child"))?;
        collect_field_subtree(document, kid_id, Some(field_id), subtree, page_index)?;
    }
    Ok(())
}

fn collect_appearance_ids(
    document: &Document,
    object: &Object,
    ids: &mut BTreeSet<ObjectId>,
    page_index: u32,
    depth: usize,
) -> Result<()> {
    if depth > 64 {
        return Err(unsupported(
            page_index,
            "Widget appearance dictionary exceeds safe nesting limits",
        ));
    }
    match object {
        Object::Reference(id) => {
            if !ids.insert(*id) {
                return Ok(());
            }
            let resolved = document.objects.get(id).ok_or_else(|| {
                unsupported(
                    page_index,
                    format!(
                        "Widget appearance reference {} {} cannot be resolved",
                        id.0, id.1
                    ),
                )
            })?;
            if !matches!(resolved, Object::Stream(_)) {
                collect_appearance_ids(document, resolved, ids, page_index, depth + 1)?;
            }
        }
        Object::Array(values) => {
            for value in values {
                collect_appearance_ids(document, value, ids, page_index, depth + 1)?;
            }
        }
        Object::Dictionary(dictionary) => {
            for (_, value) in dictionary.iter() {
                collect_appearance_ids(document, value, ids, page_index, depth + 1)?;
            }
        }
        Object::Stream(_) => {}
        _ => {}
    }
    Ok(())
}

fn verify_annotations(document: &Document, plan: &PagePlan) -> Result<()> {
    let Some(entries) = annotation_entries(document, plan.page_id, plan.page_index)? else {
        return Ok(());
    };
    let areas = Areas::new(&plan.boxes, 0.0);
    for entry in entries {
        let dict = deref(document, &entry)?
            .as_dict()
            .map_err(|_| unsupported(plan.page_index, "page /Annots entry is not a dictionary"))?;
        let bounds = annotation_rect(document, dict, plan.page_index)?;
        if is_annotation_in(document, dict, bounds, &areas) {
            return Err(unsupported(
                plan.page_index,
                "output verification found an intersecting annotation",
            ));
        }
    }
    Ok(())
}

fn verify_acroform_fields(document: &Document, plan: &PagePlan) -> Result<()> {
    let catalog = document.catalog().map_err(|error| {
        unsupported(
            plan.page_index,
            format!("PDF catalog cannot be inspected for AcroForm fields: {error}"),
        )
    })?;
    let Ok(acroform) = catalog.get(b"AcroForm") else {
        return Ok(());
    };
    let acroform = deref(document, acroform)?
        .as_dict()
        .map_err(|_| unsupported(plan.page_index, "catalog /AcroForm is not a dictionary"))?;
    let Ok(fields) = acroform.get(b"Fields") else {
        return Ok(());
    };
    let fields = deref(document, fields)?
        .as_array()
        .map_err(|_| unsupported(plan.page_index, "/AcroForm /Fields is not an array"))?;
    let mut pending = fields.clone();
    let mut visited = BTreeSet::new();
    let mut inspected = 0usize;
    while let Some(field) = pending.pop() {
        inspected += 1;
        if inspected > 100_000 {
            return Err(unsupported(
                plan.page_index,
                "AcroForm field tree exceeds safe verification complexity limits",
            ));
        }
        if let Object::Reference(id) = field {
            if !visited.insert(id) {
                continue;
            }
            let resolved = document.objects.get(&id).ok_or_else(|| {
                unsupported(
                    plan.page_index,
                    format!(
                        "AcroForm field reference {} {} cannot be resolved",
                        id.0, id.1
                    ),
                )
            })?;
            pending.push(resolved.clone());
            continue;
        }
        let dictionary = field
            .as_dict()
            .map_err(|_| unsupported(plan.page_index, "AcroForm field is not a dictionary"))?;
        if dictionary
            .get(b"Subtype")
            .ok()
            .and_then(|object| deref(document, object).ok())
            .and_then(|object| object.as_name().ok())
            == Some(b"Widget")
        {
            let belongs_to_page = dictionary
                .get(b"P")
                .ok()
                .and_then(|object| object.as_reference().ok())
                .is_none_or(|page_id| page_id == plan.page_id);
            if belongs_to_page
                && intersects_any(
                    annotation_rect(document, dictionary, plan.page_index)?,
                    &plan.boxes,
                )
            {
                return Err(unsupported(
                    plan.page_index,
                    "output verification found an intersecting Widget or form-field value",
                ));
            }
        }
        if let Ok(kids) = dictionary.get(b"Kids") {
            pending.extend(
                deref(document, kids)?
                    .as_array()
                    .map_err(|_| {
                        unsupported(plan.page_index, "AcroForm field /Kids is not an array")
                    })?
                    .iter()
                    .cloned(),
            );
        }
    }
    Ok(())
}

fn annotation_entries(
    document: &Document,
    page_id: ObjectId,
    page_index: u32,
) -> Result<Option<Vec<Object>>> {
    let page = document.get_dictionary(page_id).map_err(|error| {
        unsupported(
            page_index,
            format!("page dictionary cannot be read: {error}"),
        )
    })?;
    let Ok(object) = page.get(b"Annots") else {
        return Ok(None);
    };
    let array = deref(document, object)?
        .as_array()
        .map_err(|_| unsupported(page_index, "page /Annots is not an array"))?;
    Ok(Some(array.clone()))
}

/// Whether an annotation with the rectangle `bounds`, or a piece of text that it
/// marks, is in one of the areas.
fn is_annotation_in(document: &Document, dict: &Dictionary, bounds: BoxPts, areas: &Areas) -> bool {
    if areas.meet(bounds) {
        return true;
    }
    let Some(corners) = dict
        .get(b"QuadPoints")
        .ok()
        .and_then(|corners| deref(document, corners).ok()?.as_array().ok())
    else {
        return false;
    };
    // Four corners for each piece, in an order that differs between programs.
    corners.chunks(8).any(|piece| {
        let values: Vec<f64> = piece
            .iter()
            .filter_map(|value| deref(document, value).ok()?.as_float().ok())
            .map(f64::from)
            .collect();
        let corners = values.chunks_exact(2).map(|corner| (corner[0], corner[1]));
        areas.meet(box_of(around(corners)))
    })
}

fn annotation_rect(document: &Document, dict: &Dictionary, page_index: u32) -> Result<BoxPts> {
    let object = dict
        .get(b"Rect")
        .map_err(|_| unsupported(page_index, "annotation has no /Rect"))?;
    let array = deref(document, object)?
        .as_array()
        .map_err(|_| unsupported(page_index, "annotation /Rect is not an array"))?;
    let values = number_array::<4>(document, array, page_index, "annotation /Rect")?;
    normalized_box(values, page_index, "annotation /Rect")
}

pub(crate) fn merge_resources(
    document: &Document,
    inherited: Option<&Dictionary>,
    local: Option<&Dictionary>,
    page_index: u32,
) -> Result<Dictionary> {
    let mut merged = inherited.cloned().unwrap_or_default();
    let Some(local) = local else {
        return Ok(merged);
    };
    for (key, local_value) in local.iter() {
        let category = merged
            .get(key)
            .ok()
            .map(|inherited_value| {
                let inherited_dict = deref(document, inherited_value)?.as_dict().ok();
                let local_dict = deref(document, local_value)?.as_dict().ok();
                Ok::<_, PdfCoreError>(match (inherited_dict, local_dict) {
                    (Some(inherited_dict), Some(local_dict)) => {
                        let mut category = inherited_dict.clone();
                        for (name, value) in local_dict.iter() {
                            category.set(name.clone(), value.clone());
                        }
                        Some(Object::Dictionary(category))
                    }
                    _ => None,
                })
            })
            .transpose()?;
        merged.set(
            key.clone(),
            category.flatten().unwrap_or_else(|| local_value.clone()),
        );
    }
    if merged.len() > 100_000 {
        return Err(unsupported(
            page_index,
            "merged Form XObject resources exceed safe complexity limits",
        ));
    }
    Ok(merged)
}

/// Most pictures that are looked for in other places.
const MAX_SHOWN_PICTURES: usize = 64;

/// The removed pictures of which pages still show all that the areas covered.
fn pictures_shown_elsewhere<'p>(
    document: &Document,
    removed: &'p [RemovedPicture],
) -> Vec<&'p RemovedPicture> {
    let mut left: Vec<&RemovedPicture> = removed
        .iter()
        .filter(|picture| document.objects.contains_key(&picture.id))
        .collect();
    let mut shown = Vec::new();
    if left.len() > MAX_SHOWN_PICTURES {
        return shown;
    }
    let mut search = redact_select::Search::new();
    for (page_index, page_id) in (0u32..).zip(document.get_pages().into_values()) {
        if left.is_empty() {
            break;
        }
        let (Ok(content), Some(comments)) = (
            redact_ir::read_page(document, page_id, page_index),
            places_of_comments(document, page_id, page_index),
        ) else {
            continue;
        };
        left.retain(|picture| {
            let is_shown = search.shows(document, &content, &comments, picture);
            if is_shown {
                shown.push(*picture);
            }
            !is_shown
        });
    }
    // The same picture may have been removed in several places.
    shown.retain(|picture| !left.iter().any(|other| other.id == picture.id));
    shown
}

/// Where a page has annotations other than links. `None` if that is not clear.
fn places_of_comments(
    document: &Document,
    page_id: ObjectId,
    page_index: u32,
) -> Option<Vec<BoxPts>> {
    let mut places = Vec::new();
    let entries = annotation_entries(document, page_id, page_index).ok()?;
    for entry in entries.into_iter().flatten() {
        let dict = deref(document, &entry).ok()?.as_dict().ok()?;
        if dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Link") {
            places.push(annotation_rect(document, dict, page_index).ok()?);
        }
    }
    Some(places)
}

fn ensure_removed_objects_are_unreachable(
    document: &Document,
    removed_ids: &BTreeSet<ObjectId>,
    kind: &str,
) -> Result<()> {
    if let Some(id) = removed_ids
        .iter()
        .find(|id| document.objects.contains_key(id))
    {
        return Err(PdfCoreError::Unsupported(format!(
            "removed {kind} {} {} remains reachable elsewhere in the PDF",
            id.0, id.1
        )));
    }
    Ok(())
}

pub(crate) fn encode_operations(operations: &[Operation], page_index: u32) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    for (index, operation) in operations.iter().enumerate() {
        if index > 0 {
            output.push(b'\n');
        }
        if operation.operator != "BI" {
            output.extend(
                Content {
                    operations: std::slice::from_ref(operation),
                }
                .encode()
                .map_err(|error| {
                    unsupported(
                        page_index,
                        format!("content operation could not be encoded: {error}"),
                    )
                })?,
            );
            continue;
        }
        let stream = inline_image_stream(operation, page_index)?;
        output.extend_from_slice(b"BI\n");
        let mut operands = Vec::with_capacity(stream.dict.len() * 2);
        for (key, value) in stream.dict.iter() {
            if key.as_slice() == b"Length" {
                continue;
            }
            operands.push(Object::Name(key.clone()));
            operands.push(value.clone());
        }
        output.extend(
            Content {
                operations: [Operation::new("ID", operands)],
            }
            .encode()
            .map_err(|error| {
                unsupported(
                    page_index,
                    format!("inline image header could not be encoded: {error}"),
                )
            })?,
        );
        output.push(b'\n');
        output.extend_from_slice(&stream.content);
        output.extend_from_slice(b"\nEI");
    }
    Ok(output)
}

pub(crate) fn inline_image_stream(operation: &Operation, page_index: u32) -> Result<&Stream> {
    if operation.operands.len() != 1 {
        return Err(unsupported(
            page_index,
            "inline image data could not be parsed safely",
        ));
    }
    operation.operands[0]
        .as_stream()
        .map_err(|_| unsupported(page_index, "inline image operand is not a parsed stream"))
}

pub(crate) fn transform_box(matrix: Matrix, values: [f64; 4], page_index: u32) -> Result<BoxPts> {
    transform_box_with_margin(matrix, values, BBOX_MARGIN_PT, page_index)
}

pub(crate) fn transform_glyph_box(
    matrix: Matrix,
    values: [f64; 4],
    page_index: u32,
) -> Result<BoxPts> {
    transform_box_with_margin(matrix, values, 0.01, page_index)
}

pub(crate) fn transform_box_with_margin(
    matrix: Matrix,
    values: [f64; 4],
    margin: f64,
    page_index: u32,
) -> Result<BoxPts> {
    if !matrix.is_finite() || !values.iter().all(|value| value.is_finite()) {
        return Err(unsupported(
            page_index,
            "object bounds contain non-finite values",
        ));
    }
    let left = values[0].min(values[2]);
    let right = values[0].max(values[2]);
    let bottom = values[1].min(values[3]);
    let top = values[1].max(values[3]);
    let points = [
        matrix.point(left, bottom),
        matrix.point(left, top),
        matrix.point(right, bottom),
        matrix.point(right, top),
    ];
    let min_x = points
        .iter()
        .map(|point| point.0)
        .fold(f64::INFINITY, f64::min)
        - margin;
    let max_x = points
        .iter()
        .map(|point| point.0)
        .fold(f64::NEG_INFINITY, f64::max)
        + margin;
    let min_y = points
        .iter()
        .map(|point| point.1)
        .fold(f64::INFINITY, f64::min)
        - margin;
    let max_y = points
        .iter()
        .map(|point| point.1)
        .fold(f64::NEG_INFINITY, f64::max)
        + margin;
    if ![min_x, max_x, min_y, max_y]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err(unsupported(
            page_index,
            "transformed object bounds are non-finite",
        ));
    }
    let bounds = BoxPts {
        left: min_x as f32,
        right: max_x as f32,
        bottom: min_y as f32,
        top: max_y as f32,
    };
    if ![bounds.left, bounds.right, bounds.bottom, bounds.top]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err(unsupported(
            page_index,
            "transformed object bounds exceed supported precision",
        ));
    }
    Ok(bounds)
}

pub(crate) fn inflate_stroked_text_bounds(
    bounds: BoxPts,
    graphics: &GraphicsState,
    page_index: u32,
) -> Result<BoxPts> {
    let radius = graphics.line_width / 2.0;
    let x_margin = radius * (graphics.ctm.a.abs() + graphics.ctm.c.abs());
    let y_margin = radius * (graphics.ctm.b.abs() + graphics.ctm.d.abs());
    inflate_bounds_by_margins(bounds, x_margin, y_margin, page_index)
}

pub(crate) fn inflate_stroked_path_bounds(
    bounds: BoxPts,
    graphics: &GraphicsState,
    path: &PathGeometry,
    page_index: u32,
) -> Result<BoxPts> {
    let radius = graphics.line_width * graphics.miter_limit / 2.0;
    let x_scale = path
        .stroke_scale_x
        .max(graphics.ctm.a.abs() + graphics.ctm.c.abs());
    let y_scale = path
        .stroke_scale_y
        .max(graphics.ctm.b.abs() + graphics.ctm.d.abs());
    inflate_bounds_by_margins(bounds, radius * x_scale, radius * y_scale, page_index)
}

fn inflate_bounds_by_margins(
    bounds: BoxPts,
    x_margin: f64,
    y_margin: f64,
    page_index: u32,
) -> Result<BoxPts> {
    if ![x_margin, y_margin].iter().all(|value| value.is_finite()) {
        return Err(unsupported(page_index, "stroked bounds are non-finite"));
    }
    let bounds = BoxPts {
        left: (f64::from(bounds.left) - x_margin) as f32,
        right: (f64::from(bounds.right) + x_margin) as f32,
        bottom: (f64::from(bounds.bottom) - y_margin) as f32,
        top: (f64::from(bounds.top) + y_margin) as f32,
    };
    if ![bounds.left, bounds.right, bounds.bottom, bounds.top]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err(unsupported(
            page_index,
            "stroked bounds exceed supported precision",
        ));
    }
    Ok(bounds)
}

fn normalized_box(values: [f64; 4], page_index: u32, label: &str) -> Result<BoxPts> {
    if !values.iter().all(|value| value.is_finite()) {
        return Err(unsupported(
            page_index,
            format!("{label} contains non-finite values"),
        ));
    }
    let bounds = BoxPts {
        left: values[0].min(values[2]) as f32,
        right: values[0].max(values[2]) as f32,
        bottom: values[1].min(values[3]) as f32,
        top: values[1].max(values[3]) as f32,
    };
    if !bounds.is_finite_and_nonempty() {
        return Err(unsupported(
            page_index,
            format!("{label} is degenerate or exceeds supported precision"),
        ));
    }
    Ok(bounds)
}

pub(crate) fn union_box(a: BoxPts, b: BoxPts) -> BoxPts {
    BoxPts {
        left: a.left.min(b.left),
        right: a.right.max(b.right),
        bottom: a.bottom.min(b.bottom),
        top: a.top.max(b.top),
    }
}

pub(crate) fn intersect_box(a: BoxPts, b: BoxPts) -> Option<BoxPts> {
    let bounds = BoxPts {
        left: a.left.max(b.left),
        right: a.right.min(b.right),
        bottom: a.bottom.max(b.bottom),
        top: a.top.min(b.top),
    };
    bounds.is_finite_and_nonempty().then_some(bounds)
}

pub(crate) fn visible_graphics_bounds(
    bounds: BoxPts,
    clip: ActiveClip,
    page_bounds: BoxPts,
) -> Option<BoxPts> {
    clip.conservative_bounds(page_bounds)
        .and_then(|clip_bounds| intersect_box(bounds, clip_bounds))
}

/// The part of a letter that a clip and the page box leave. The bounds of a clip
/// are a little larger than the clip; a letter in that margin is hidden.
pub(crate) fn visible_letter_bounds(
    bounds: BoxPts,
    clip: ActiveClip,
    page_bounds: BoxPts,
) -> Option<BoxPts> {
    let margin = BBOX_MARGIN_PT as f32 - 0.01;
    let clip = match clip {
        ActiveClip::ConservativeBounds { bounds, last_rule } => ActiveClip::ConservativeBounds {
            bounds: BoxPts {
                left: bounds.left + margin,
                right: bounds.right - margin,
                bottom: bounds.bottom + margin,
                top: bounds.top - margin,
            },
            last_rule,
        },
        clip => clip,
    };
    visible_graphics_bounds(bounds, clip, page_bounds)
}

fn intersects_any(bounds: BoxPts, boxes: &[BoxPts]) -> bool {
    boxes
        .iter()
        .any(|area| area.intersects(bounds.left, bounds.right, bounds.bottom, bounds.top))
}

pub(crate) fn operation_matrix(
    document: &Document,
    operation: &Operation,
    page_index: u32,
) -> Result<Matrix> {
    require_operands(operation, 6, page_index)?;
    let values = operation
        .operands
        .iter()
        .map(|object| number(document, object, page_index, "matrix operand"))
        .collect::<Result<Vec<_>>>()?;
    let matrix = Matrix {
        a: values[0],
        b: values[1],
        c: values[2],
        d: values[3],
        e: values[4],
        f: values[5],
    };
    if !matrix.is_finite() {
        return Err(unsupported(page_index, "matrix contains non-finite values"));
    }
    Ok(matrix)
}

pub(crate) fn single_number(
    document: &Document,
    operation: &Operation,
    page_index: u32,
) -> Result<f64> {
    require_operands(operation, 1, page_index)?;
    number(
        document,
        &operation.operands[0],
        page_index,
        &operation.operator,
    )
}

pub(crate) fn two_numbers(
    document: &Document,
    operation: &Operation,
    page_index: u32,
) -> Result<[f64; 2]> {
    require_operands(operation, 2, page_index)?;
    Ok([
        number(
            document,
            &operation.operands[0],
            page_index,
            &operation.operator,
        )?,
        number(
            document,
            &operation.operands[1],
            page_index,
            &operation.operator,
        )?,
    ])
}

pub(crate) fn number_array<const N: usize>(
    document: &Document,
    array: &[Object],
    page_index: u32,
    label: &str,
) -> Result<[f64; N]> {
    if array.len() != N {
        return Err(unsupported(
            page_index,
            format!("{label} must contain {N} numbers, found {}", array.len()),
        ));
    }
    let mut values = [0.0; N];
    for (index, object) in array.iter().enumerate() {
        values[index] = number(document, object, page_index, label)?;
    }
    Ok(values)
}

fn cid_number(document: &Document, object: &Object, page_index: u32) -> Result<u16> {
    let value = deref(document, object)?
        .as_i64()
        .map_err(|_| unsupported(page_index, "CID value is not an integer"))?;
    u16::try_from(value)
        .map_err(|_| unsupported(page_index, format!("CID {value} is outside 0..=65535")))
}

pub(crate) fn number(
    document: &Document,
    object: &Object,
    page_index: u32,
    label: &str,
) -> Result<f64> {
    let value = f64::from(
        deref(document, object)?
            .as_float()
            .map_err(|_| unsupported(page_index, format!("{label} is not numeric")))?,
    );
    if !value.is_finite() {
        return Err(unsupported(page_index, format!("{label} is non-finite")));
    }
    Ok(value)
}

pub(crate) fn require_operands(
    operation: &Operation,
    expected: usize,
    page_index: u32,
) -> Result<()> {
    if operation.operands.len() != expected {
        return Err(unsupported(
            page_index,
            format!(
                "operator {} expects {expected} operand(s), found {}",
                operation.operator,
                operation.operands.len()
            ),
        ));
    }
    Ok(())
}

pub(crate) fn validate_marked_tag(
    document: &Document,
    operation: &Operation,
    page_index: u32,
    operands: usize,
) -> Result<()> {
    require_operands(operation, operands, page_index)?;
    deref(document, &operation.operands[0])?
        .as_name()
        .map_err(|_| unsupported(page_index, "marked-content tag is not a name"))?;
    Ok(())
}

pub(crate) fn resource_entry<'a>(
    document: &'a Document,
    resources: Option<&'a Dictionary>,
    category: &[u8],
    name: &[u8],
    page_index: u32,
) -> Result<&'a Object> {
    let resources = resources.ok_or_else(|| {
        unsupported(
            page_index,
            format!(
                "page has no /Resources for /{}",
                String::from_utf8_lossy(name)
            ),
        )
    })?;
    let category_object = resources.get(category).map_err(|_| {
        unsupported(
            page_index,
            format!(
                "page resources have no /{} dictionary",
                String::from_utf8_lossy(category)
            ),
        )
    })?;
    let category_dict = deref(document, category_object)?
        .as_dict()
        .map_err(|_| unsupported(page_index, "resource category is not a dictionary"))?;
    category_dict.get(name).map_err(|_| {
        unsupported(
            page_index,
            format!(
                "resource /{} cannot be resolved",
                String::from_utf8_lossy(name)
            ),
        )
    })
}

pub(crate) fn find_inherited<'a>(
    document: &'a Document,
    page_id: ObjectId,
    key: &[u8],
) -> Result<Option<&'a Object>> {
    let mut dict = document.get_dictionary(page_id).map_err(|error| {
        PdfCoreError::Unsupported(format!("page dictionary cannot be read: {error}"))
    })?;
    for _ in 0..64 {
        if let Ok(object) = dict.get(key) {
            return Ok(Some(object));
        }
        match dict.get(b"Parent") {
            Ok(parent) => {
                dict = deref(document, parent)?.as_dict().map_err(|_| {
                    PdfCoreError::Unsupported("page /Parent is not a dictionary".to_string())
                })?;
            }
            Err(_) => return Ok(None),
        }
    }
    Err(PdfCoreError::Unsupported(
        "page inheritance chain exceeds 64 levels".to_string(),
    ))
}

pub(crate) fn deref<'a>(document: &'a Document, object: &'a Object) -> Result<&'a Object> {
    document
        .dereference(object)
        .map(|(_, object)| object)
        .map_err(|error| {
            PdfCoreError::Unsupported(format!(
                "PDF object reference cannot be resolved during redaction: {error}"
            ))
        })
}

pub(crate) fn unsupported(page_index: u32, message: impl Into<String>) -> PdfCoreError {
    PdfCoreError::Unsupported(format!("page {page_index}: {}", message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    #[test]
    fn embedded_cid_true_type_uses_outline_bounds_without_changing_advance() {
        let bytes =
            include_bytes!("../../packages/doc-yantra-fonts/fonts/LiberationSans-Regular.ttf");
        let face = ttf_parser::Face::parse(bytes, 0).unwrap();
        let glyph = face.glyph_index('i').unwrap();
        let rect = face.glyph_bounding_box(glyph).unwrap();
        let mut document = Document::with_version("1.7");
        let program = document.add_object(Stream::new(Dictionary::new(), bytes.to_vec()));
        let descriptor = document.add_object(lopdf::dictionary! {
            "FontFile2" => program, "Ascent" => 1000, "Descent" => -300,
            "FontBBox" => vec![0.into(), (-300).into(), 1200.into(), 1000.into()],
        });
        let descendant = document.add_object(lopdf::dictionary! {
            "Subtype" => "CIDFontType2", "FontDescriptor" => descriptor,
            "CIDToGIDMap" => "Identity", "DW" => 1000,
        });
        let font = lopdf::dictionary! {
            "Subtype" => "Type0", "Encoding" => "Identity-H",
            "DescendantFonts" => vec![descendant.into()],
        };
        let metrics = parse_cid_font(&document, &font, 0).unwrap();
        metrics
            .for_each_code(&glyph.0.to_be_bytes(), 0, |code| {
                let scale = 1000.0 / f64::from(face.units_per_em());
                assert_eq!(code.width, 1000.0, "PDF advance must remain unchanged");
                assert_eq!(
                    code.glyph_box,
                    [
                        f64::from(rect.x_min) * scale,
                        f64::from(rect.y_min) * scale,
                        f64::from(rect.x_max) * scale,
                        f64::from(rect.y_max) * scale
                    ]
                );
                Ok(())
            })
            .unwrap();
        // Vertical mapping has not been validated for the tighter envelope.
        let mut vertical = font.clone();
        vertical.set("Encoding", "Identity-V");
        parse_cid_font(&document, &vertical, 0)
            .unwrap()
            .for_each_code(&glyph.0.to_be_bytes(), 0, |code| {
                assert_eq!(code.glyph_box, [0.0, -300.0, 1000.0, 1000.0]);
                Ok(())
            })
            .unwrap();
        // Missing/invalid font programs never justify shrinking conservative bounds.
        let mut invalid_document = document.clone();
        invalid_document.objects.insert(
            program,
            Object::Stream(Stream::new(Dictionary::new(), b"invalid font".to_vec())),
        );
        parse_cid_font(&invalid_document, &font, 0)
            .unwrap()
            .for_each_code(&glyph.0.to_be_bytes(), 0, |code| {
                assert_eq!(code.glyph_box, [0.0, -300.0, 1000.0, 1000.0]);
                Ok(())
            })
            .unwrap();
        // The neighbor's advance box overlaps the selection; its ink does not.
        // Both glyphs deliberately share the embedded font resource.
        let secret = face.glyph_index('m').unwrap().0.to_be_bytes();
        let retained = glyph.0.to_be_bytes();
        let font_id = document.add_object(font);
        let pages_id = document.new_object_id();
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 20.into()]),
                Operation::new(
                    "Tm",
                    vec![
                        1.into(),
                        0.into(),
                        0.into(),
                        1.into(),
                        50.into(),
                        100.into(),
                    ],
                ),
                Operation::new("Tj", vec![Object::string_literal(retained.to_vec())]),
                Operation::new(
                    "Tm",
                    vec![
                        1.into(),
                        0.into(),
                        0.into(),
                        1.into(),
                        60.into(),
                        100.into(),
                    ],
                ),
                Operation::new("Tj", vec![Object::string_literal(secret.to_vec())]),
                Operation::new("ET", vec![]),
            ],
        }
        .encode()
        .unwrap();
        let stream = document.add_object(Stream::new(Dictionary::new(), content));
        let page = document.add_object(dictionary! { "Type"=>"Page", "Parent"=>pages_id,
            "MediaBox"=>vec![0.into(),0.into(),200.into(),200.into()], "Contents"=>stream,
            "Resources"=>dictionary! {"Font"=>dictionary! {"F1"=>font_id}},
        });
        document.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! {"Type"=>"Pages", "Count"=>1, "Kids"=>vec![page.into()]},
            ),
        );
        let catalog = document.add_object(dictionary! {"Type"=>"Catalog", "Pages"=>pages_id});
        document.trailer.set("Root", catalog);
        let mut input = Vec::new();
        document.save_to(&mut input).unwrap();
        let result = redact_pure(
            &input,
            &[RedactArea {
                page_index: 0,
                left: 30.5,
                top: 43.0,
                width: 2.0,
                height: 8.0,
            }],
        )
        .unwrap();
        let saved = Document::load_mem(&result.pdf).unwrap();
        let page = *saved.get_pages().get(&1).unwrap();
        let operations = Content::decode(&saved.get_page_content(page).unwrap())
            .unwrap()
            .operations;
        let mut strings = Vec::new();
        for op in &operations {
            for operand in &op.operands {
                if let Object::String(bytes, _) = operand {
                    strings.push(bytes.clone());
                }
                if let Object::Array(parts) = operand {
                    for p in parts {
                        if let Object::String(bytes, _) = p {
                            strings.push(bytes.clone());
                        }
                    }
                }
            }
        }
        assert!(
            strings == [vec![0, 1]],
            "the neighbor is the only glyph left, and the first of its font"
        );
        assert!(
            operations.iter().any(|op| op.operator == "Tm"
                && op.operands
                    == vec![
                        1.into(),
                        0.into(),
                        0.into(),
                        1.into(),
                        50.into(),
                        100.into()
                    ]),
            "neighbor transform changed"
        );
    }

    #[test]
    fn matrix_concat_applies_rhs_before_lhs() {
        let translate = Matrix::translation(10.0, 20.0);
        let scale = Matrix {
            a: 2.0,
            d: 3.0,
            ..Matrix::IDENTITY
        };
        assert_eq!(translate.concat(scale).point(1.0, 1.0), (12.0, 23.0));
    }

    #[test]
    fn transformed_box_accounts_for_rotation() {
        let rotate = Matrix {
            a: 0.0,
            b: 1.0,
            c: -1.0,
            d: 0.0,
            e: 0.0,
            f: 0.0,
        };
        let bounds = transform_box(rotate, [0.0, 0.0, 10.0, 20.0], 0).unwrap();
        assert!(bounds.left <= -21.0 && bounds.right >= 1.0);
        assert!(bounds.bottom <= -1.0 && bounds.top >= 11.0);
    }

    #[test]
    fn glyph_names_spell_their_text() {
        let text = |name: &str| glyph_name_text(name.as_bytes());
        assert_eq!(text("A").as_deref(), Some("A"));
        assert_eq!(text("zero").as_deref(), Some("0"));
        assert_eq!(text("A.sc").as_deref(), Some("A"));
        assert_eq!(text("f_f_i").as_deref(), Some("ffi"));
        assert_eq!(text("fi").as_deref(), Some("fi"));
        assert_eq!(text("udieresis").as_deref(), Some("\u{fc}"));
        assert_eq!(text("Euro").as_deref(), Some("\u{20ac}"));
        assert_eq!(text("uni00410042").as_deref(), Some("AB"));
        assert_eq!(text("u1F600").as_deref(), Some("\u{1f600}"));
        assert_eq!(text("uniD800"), None);
        assert_eq!(text("g123"), None);
        assert_eq!(text(".notdef"), None);
    }

    #[test]
    fn base_encodings_give_text_only_where_they_define_it() {
        assert_eq!(base_encoding_char(b"WinAnsiEncoding", b'A'), Some('A'));
        assert_eq!(
            base_encoding_char(b"WinAnsiEncoding", 0x80),
            Some('\u{20ac}')
        );
        assert_eq!(base_encoding_char(b"WinAnsiEncoding", 0x81), None);
        assert_eq!(base_encoding_char(b"WinAnsiEncoding", 0xFC), Some('\u{fc}'));
        assert_eq!(
            base_encoding_char(b"StandardEncoding", 39),
            Some('\u{2019}')
        );
        assert_eq!(base_encoding_char(b"StandardEncoding", 0xFC), None);
        assert_eq!(base_encoding_char(b"SymbolEncoding", b'A'), None);
    }

    #[test]
    fn lenient_to_unicode_reads_cmaps_with_header_dictionaries() {
        let mut document = Document::with_version("1.7");
        let cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
            /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS (x)) /Supplement 0 >> def\n\
            % a comment with ( and <\n\
            1 begincodespacerange <00> <FF> endcodespacerange\n\
            2 beginbfchar <41> <0058> <42> <D83DDE00> endbfchar\n\
            1 beginbfrange <61> <63> <0061> endbfrange\n\
            1 beginbfrange <70> <71> [<0050> <0051>] endbfrange\n\
            endcmap CMapName currentdict /CMap defineresource pop end end";
        let to_unicode = document.add_object(Stream::new(dictionary! {}, cmap.to_vec()));
        let font = dictionary! { "ToUnicode" => to_unicode };
        let map = lenient_to_unicode(&document, &font);
        let text = |code: u32| {
            map.get(&CodeKey {
                len: 1,
                value: code,
            })
            .map(String::as_str)
        };
        assert_eq!(text(0x41), Some("X"));
        assert_eq!(text(0x42), Some("\u{1f600}"));
        assert_eq!(text(0x62), Some("b"));
        assert_eq!(text(0x63), Some("c"));
        assert_eq!(text(0x71), Some("Q"));
        assert_eq!(text(0x64), None);
        assert_eq!(map.len(), 7);
    }

    #[test]
    fn the_last_text_of_a_code_counts() {
        let mut document = Document::with_version("1.7");
        // The second code of the last range has half a character only.
        let cmap = b"3 beginbfrange <0010> <0015> <0041> <0011> <0014> <0061> \
            <0010> <0012> <D7FF> endbfrange 1 beginbfchar <0014> <00780079007A00780079> endbfchar";
        let to_unicode = document.add_object(Stream::new(dictionary! {}, cmap.to_vec()));
        let map = lenient_to_unicode(&document, &dictionary! { "ToUnicode" => to_unicode });
        let texts: Vec<&str> = map.values().map(String::as_str).collect();
        assert_eq!(texts, ["\u{d7ff}", "a", "b", "c", "xyzxy", "F"]);
    }
}
